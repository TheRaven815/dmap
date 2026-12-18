//! Application version information and the GitHub Releases update check.
//!
//! The check makes one anonymous HTTPS request to the GitHub REST API
//! (`/repos/{owner}/{repo}/releases/latest`). No identifying data is sent besides a generic
//! `User-Agent` of the form `dmap/<version>`. Drafts and pre-releases are never offered,
//! because GitHub's "latest" endpoint skips them.

use std::time::Duration;

use semver::Version;
use serde::Deserialize;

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
}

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
    let (owner, repo) = repo_slug().ok_or_else(|| {
        UpdateError::InvalidResponse(format!("unsupported repository URL '{REPOSITORY_URL}'"))
    })?;
    let url = format!("https://api.github.com/repos/{owner}/{repo}/releases/latest");

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into();

    let mut response = agent
        .get(&url)
        .header("User-Agent", &format!("dmap/{CURRENT_VERSION}"))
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
    let release: GithubRelease =
        serde_json::from_str(&body).map_err(|e| UpdateError::InvalidResponse(e.to_string()))?;

    evaluate_release(CURRENT_VERSION, release)
}

fn evaluate_release(current: &str, release: GithubRelease) -> Result<UpdateStatus, UpdateError> {
    if release.draft || release.prerelease {
        return Err(UpdateError::NoRelease);
    }
    let latest = parse_version(&release.tag_name)?;
    if latest > parse_version(current)? {
        Ok(UpdateStatus::Available(ReleaseInfo {
            version: latest.to_string(),
            tag: release.tag_name,
            html_url: release.html_url,
            name: release.name.filter(|n| !n.trim().is_empty()),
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
        }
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
