//! Application version information and the GitHub Releases update check.
//!
//! The check makes one anonymous HTTPS request to the GitHub REST API
//! (`/repos/{owner}/{repo}/releases/latest`). No identifying data is sent besides a generic
//! `User-Agent` of the form `dmap/<version>`. Drafts and pre-releases are never offered,
//! because GitHub's "latest" endpoint skips them.
//!
//! [`download_installer`] fetches the Windows setup asset of a release and verifies its SHA-256
//! (from the asset's GitHub digest, or the release's `SHA256SUMS.txt`) before handing it back.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Version of the running build (the `[workspace.package]` version, synced with the git tag
/// by the release workflow).
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Repository URL from `Cargo.toml`, e.g. `https://github.com/owner/dmap`.
pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Information about a newer published release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// Version without the leading `v` (e.g. `0.2.0`).
    pub version: String,
    /// Original tag name (e.g. `v0.2.0`).
    pub tag: String,
    /// Release page URL on GitHub.
    pub html_url: String,
    /// Release title, if set.
    pub name: Option<String>,
    /// Windows installer (`*-x64-setup.exe`) attached to the release, if any.
    pub installer: Option<ReleaseAsset>,
    /// Download URL of the release's `SHA256SUMS.txt`, if attached.
    pub checksums_url: Option<String>,
}

/// A downloadable file attached to a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    /// File name, e.g. `dmap-0.2.0-x64-setup.exe`.
    pub name: String,
    /// Direct download URL.
    pub url: String,
    /// Size in bytes as reported by GitHub.
    pub size: u64,
    /// Lower-case hex SHA-256 from GitHub's asset digest, when GitHub provides one.
    pub sha256: Option<String>,
}

/// Suffix of the Windows installer asset produced by the release workflow.
const INSTALLER_SUFFIX: &str = "-x64-setup.exe";
/// Name of the checksum list produced by the release workflow.
const CHECKSUMS_NAME: &str = "SHA256SUMS.txt";
/// Upper bound for an installer download (guards against a bogus `size`).
const MAX_INSTALLER_BYTES: u64 = 512 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Result of a successful update check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    /// The running build is the latest (or newer than the latest published release).
    UpToDate { latest: String },
    /// A newer release is available.
    Available(ReleaseInfo),
}

/// Errors returned by [`check_for_update`].
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("network error: {0}")]
    Network(String),
    #[error("no published release found")]
    NoRelease,
    #[error("unexpected response from GitHub: {0}")]
    InvalidResponse(String),
    #[error("could not parse version '{0}'")]
    InvalidVersion(String),
    #[error("could not write the download: {0}")]
    Io(String),
    #[error("no checksum published for '{0}'")]
    MissingChecksum(String),
    #[error("downloaded file failed verification: {0}")]
    Verification(String),
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    /// e.g. `sha256:3a7b…` (present on assets uploaded since mid-2025).
    #[serde(default)]
    digest: Option<String>,
}

impl GithubAsset {
    fn sha256(&self) -> Option<String> {
        let hex = self.digest.as_deref()?.strip_prefix("sha256:")?;
        is_sha256_hex(hex).then(|| hex.to_ascii_lowercase())
    }
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// URL of the GitHub releases page for this repository.
pub fn releases_page_url() -> String {
    format!("{}/releases", REPOSITORY_URL.trim_end_matches('/'))
}

/// Returns `(owner, repo)` parsed from [`REPOSITORY_URL`].
fn repo_slug() -> Option<(&'static str, &'static str)> {
    let rest = REPOSITORY_URL
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .strip_prefix("https://github.com/")?;
    let (owner, repo) = rest.split_once('/')?;
    (!owner.is_empty() && !repo.is_empty() && !repo.contains('/')).then_some((owner, repo))
}

/// Parses a tag or version string such as `v1.2.3`, `1.2.3` or `v1.2.3-beta.1`.
pub fn parse_version(raw: &str) -> Result<Version, UpdateError> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    Version::parse(stripped).map_err(|_| UpdateError::InvalidVersion(raw.to_string()))
}

/// Returns `true` when `latest` is strictly newer than `current`.
pub fn is_newer(current: &str, latest: &str) -> Result<bool, UpdateError> {
    Ok(parse_version(latest)? > parse_version(current)?)
}

/// Queries GitHub for the latest published release and compares it with [`CURRENT_VERSION`].
///
/// This call blocks for up to ~10 seconds; run it on a background thread in GUIs.
pub fn check_for_update() -> Result<UpdateStatus, UpdateError> {
    evaluate_release(CURRENT_VERSION, fetch_latest_release()?)
}

fn fetch_latest_release() -> Result<GithubRelease, UpdateError> {
    let (owner, repo) = repo_slug().ok_or_else(|| {
        UpdateError::InvalidResponse(format!("unsupported repository URL '{REPOSITORY_URL}'"))
    })?;
    let url = format!("https://api.github.com/repos/{owner}/{repo}/releases/latest");

    let mut response = agent(REQUEST_TIMEOUT)
        .get(&url)
        .header("User-Agent", &user_agent())
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| UpdateError::Network(e.to_string()))?;

    let status = response.status().as_u16();
    if status == 404 {
        return Err(UpdateError::NoRelease);
    }
    if !(200..300).contains(&status) {
        return Err(UpdateError::InvalidResponse(format!("HTTP {status}")));
    }

    let body = response
        .body_mut()
        .with_config()
        .limit(2 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| UpdateError::Network(e.to_string()))?;
    serde_json::from_str(&body).map_err(|e| UpdateError::InvalidResponse(e.to_string()))
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

fn user_agent() -> String {
    format!("dmap/{CURRENT_VERSION}")
}

/// Only release assets served by GitHub are ever downloaded.
fn is_github_download_url(url: &str) -> bool {
    url.starts_with("https://github.com/")
}

/// Downloads the release's Windows installer into `dest_dir` and verifies its SHA-256.
///
/// `progress` is called with `(downloaded_bytes, total_bytes)` as data arrives. Returns the
/// path of the verified installer. Blocks for the whole download: run it on a worker thread.
pub fn download_installer(
    release: &ReleaseInfo,
    dest_dir: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf, UpdateError> {
    let asset = release
        .installer
        .as_ref()
        .ok_or_else(|| UpdateError::InvalidResponse("release has no installer asset".into()))?;
    if !is_github_download_url(&asset.url) || !is_safe_file_name(&asset.name) {
        return Err(UpdateError::InvalidResponse(format!(
            "unexpected installer asset '{}'",
            asset.name
        )));
    }
    if asset.size > MAX_INSTALLER_BYTES {
        return Err(UpdateError::InvalidResponse(format!(
            "installer is too large ({} bytes)",
            asset.size
        )));
    }

    let expected = match &asset.sha256 {
        Some(hash) => hash.clone(),
        None => fetch_checksum(release, &asset.name)?,
    };

    std::fs::create_dir_all(dest_dir).map_err(|e| UpdateError::Io(e.to_string()))?;
    let final_path = dest_dir.join(&asset.name);
    let part_path = dest_dir.join(format!("{}.part", asset.name));

    let result = download_to(asset, &part_path, &expected, progress);
    if let Err(err) = result {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }
    let _ = std::fs::remove_file(&final_path);
    std::fs::rename(&part_path, &final_path).map_err(|e| UpdateError::Io(e.to_string()))?;
    Ok(final_path)
}

fn download_to(
    asset: &ReleaseAsset,
    part_path: &Path,
    expected_sha256: &str,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), UpdateError> {
    let mut response = agent(DOWNLOAD_TIMEOUT)
        .get(&asset.url)
        .header("User-Agent", &user_agent())
        .header("Accept", "application/octet-stream")
        .call()
        .map_err(|e| UpdateError::Network(e.to_string()))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(UpdateError::InvalidResponse(format!("HTTP {status}")));
    }

    let total = asset.size;
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(MAX_INSTALLER_BYTES)
        .reader();
    let mut file = File::create(part_path).map_err(|e| UpdateError::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut downloaded = 0u64;
    progress(0, total);
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| UpdateError::Io(e.to_string()))?;
        hasher.update(&buf[..n]);
        downloaded += n as u64;
        progress(downloaded, total.max(downloaded));
    }
    file.sync_all().map_err(|e| UpdateError::Io(e.to_string()))?;
    drop(file);

    if total != 0 && downloaded != total {
        return Err(UpdateError::Verification(format!(
            "expected {total} bytes, got {downloaded}"
        )));
    }
    let actual = to_hex(&hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        return Err(UpdateError::Verification("SHA-256 mismatch".into()));
    }
    Ok(())
}

/// Reads the expected hash of `file_name` from the release's `SHA256SUMS.txt`.
fn fetch_checksum(release: &ReleaseInfo, file_name: &str) -> Result<String, UpdateError> {
    let url = release
        .checksums_url
        .as_deref()
        .filter(|u| is_github_download_url(u))
        .ok_or_else(|| UpdateError::MissingChecksum(file_name.to_string()))?;
    let mut response = agent(REQUEST_TIMEOUT)
        .get(url)
        .header("User-Agent", &user_agent())
        .call()
        .map_err(|e| UpdateError::Network(e.to_string()))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(UpdateError::InvalidResponse(format!("HTTP {status}")));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .map_err(|e| UpdateError::Network(e.to_string()))?;
    parse_checksum(&body, file_name).ok_or_else(|| UpdateError::MissingChecksum(file_name.into()))
}

/// Finds `file_name` in `sha256sum`-style text (`<hex>  <name>`, optional `*` before the name).
fn parse_checksum(text: &str, file_name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim().trim_start_matches('*');
        (name == file_name && is_sha256_hex(hash)).then(|| hash.to_ascii_lowercase())
    })
}

fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn evaluate_release(current: &str, release: GithubRelease) -> Result<UpdateStatus, UpdateError> {
    if release.draft || release.prerelease {
        return Err(UpdateError::NoRelease);
    }
    let latest = parse_version(&release.tag_name)?;
    if latest > parse_version(current)? {
        let installer = release
            .assets
            .iter()
            .find(|a| a.name.ends_with(INSTALLER_SUFFIX))
            .map(|a| ReleaseAsset {
                name: a.name.clone(),
                url: a.browser_download_url.clone(),
                size: a.size,
                sha256: a.sha256(),
            });
        let checksums_url = release
            .assets
            .iter()
            .find(|a| a.name == CHECKSUMS_NAME)
            .map(|a| a.browser_download_url.clone());
        Ok(UpdateStatus::Available(ReleaseInfo {
            version: latest.to_string(),
            tag: release.tag_name,
            html_url: release.html_url,
            name: release.name.filter(|n| !n.trim().is_empty()),
            installer,
            checksums_url,
        }))
    } else {
        Ok(UpdateStatus::UpToDate {
            latest: latest.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str) -> GithubRelease {
        GithubRelease {
            tag_name: tag.into(),
            html_url: format!("https://github.com/o/r/releases/tag/{tag}"),
            name: None,
            draft: false,
            prerelease: false,
            assets: Vec::new(),
        }
    }

    #[test]
    fn picks_installer_and_checksum_assets() {
        let hash = "ab".repeat(32);
        let mut rel = release("v0.2.0");
        rel.assets = vec![
            GithubAsset {
                name: "dmap-0.2.0-x86_64-pc-windows-msvc-portable.zip".into(),
                browser_download_url: "https://github.com/o/r/releases/download/v0.2.0/p.zip"
                    .into(),
                size: 10,
                digest: None,
            },
            GithubAsset {
                name: "dmap-0.2.0-x64-setup.exe".into(),
                browser_download_url: "https://github.com/o/r/releases/download/v0.2.0/s.exe"
                    .into(),
                size: 20,
                digest: Some(format!("sha256:{}", hash.to_uppercase())),
            },
            GithubAsset {
                name: "SHA256SUMS.txt".into(),
                browser_download_url: "https://github.com/o/r/releases/download/v0.2.0/sums"
                    .into(),
                size: 1,
                digest: None,
            },
        ];
        let UpdateStatus::Available(info) = evaluate_release("0.1.0", rel).unwrap() else {
            panic!("expected an available update");
        };
        let installer = info.installer.unwrap();
        assert_eq!(installer.name, "dmap-0.2.0-x64-setup.exe");
        assert_eq!(installer.size, 20);
        assert_eq!(installer.sha256.as_deref(), Some(hash.as_str()));
        assert!(info.checksums_url.unwrap().ends_with("/sums"));
    }

    #[test]
    fn parses_sha256sums_lines() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let text = format!("{a}  dmap-0.2.0-portable.zip\r\n{b} *dmap-0.2.0-x64-setup.exe\r\n");
        assert_eq!(
            parse_checksum(&text, "dmap-0.2.0-x64-setup.exe"),
            Some("b".repeat(64))
        );
        assert_eq!(parse_checksum(&text, "missing.exe"), None);
        assert_eq!(parse_checksum("xyz  file.exe", "file.exe"), None);
    }

    #[test]
    fn rejects_unsafe_asset_names_and_hosts() {
        assert!(is_safe_file_name("dmap-0.2.0-x64-setup.exe"));
        assert!(!is_safe_file_name("..\\evil.exe"));
        assert!(!is_safe_file_name("a/b.exe"));
        assert!(is_github_download_url("https://github.com/o/r/releases/download/x"));
        assert!(!is_github_download_url("http://github.com/o/r"));
        assert!(!is_github_download_url("https://evil.example/github.com/"));
    }

    /// Downloads and verifies the real installer of the latest release.
    /// Run with `cargo test -p dmap-core --features update-check -- --ignored`.
    #[test]
    #[ignore = "network: downloads the latest release installer from GitHub"]
    fn downloads_and_verifies_latest_installer() {
        let release = fetch_latest_release().expect("fetch latest release");
        let UpdateStatus::Available(info) = evaluate_release("0.0.1", release).unwrap() else {
            panic!("latest release should be newer than 0.0.1");
        };
        let dir = std::env::temp_dir().join(format!("dmap-update-test-{}", std::process::id()));
        let mut last = (0, 0);
        let path = download_installer(&info, &dir, &mut |done, total| last = (done, total))
            .expect("download and verify installer");
        let size = std::fs::metadata(&path).unwrap().len();
        assert_eq!(size, info.installer.as_ref().unwrap().size);
        assert_eq!(last, (size, size));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hex_encodes_digest() {
        assert_eq!(to_hex(&[0x00, 0xab, 0x10]), "00ab10");
        assert_eq!(
            to_hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn parses_tags_with_and_without_prefix() {
        assert_eq!(parse_version("v1.2.3").unwrap(), Version::new(1, 2, 3));
        assert_eq!(parse_version("1.2.3").unwrap(), Version::new(1, 2, 3));
        assert!(parse_version("v1.2").is_err());
        assert!(parse_version("latest").is_err());
    }

    #[test]
    fn compares_versions_semantically() {
        assert!(is_newer("0.1.0", "v0.2.0").unwrap());
        assert!(is_newer("0.9.0", "v0.10.0").unwrap());
        assert!(is_newer("1.0.0-beta.1", "v1.0.0").unwrap());
        assert!(!is_newer("1.0.0", "v1.0.0").unwrap());
        assert!(!is_newer("1.1.0", "v1.0.9").unwrap());
        assert!(!is_newer("1.0.0", "v1.0.0-rc.1").unwrap());
    }

    #[test]
    fn evaluates_release_payload() {
        assert!(matches!(
            evaluate_release("0.1.0", release("v0.2.0")).unwrap(),
            UpdateStatus::Available(ReleaseInfo { ref version, .. }) if version == "0.2.0"
        ));
        assert_eq!(
            evaluate_release("0.2.0", release("v0.2.0")).unwrap(),
            UpdateStatus::UpToDate {
                latest: "0.2.0".into()
            }
        );
        let mut pre = release("v9.0.0-beta.1");
        pre.prerelease = true;
        assert!(matches!(
            evaluate_release("0.1.0", pre),
            Err(UpdateError::NoRelease)
        ));
    }

    #[test]
    fn repository_url_is_a_github_repo() {
        assert!(repo_slug().is_some(), "Cargo.toml repository must be a GitHub URL");
        assert!(releases_page_url().ends_with("/releases"));
    }
}
