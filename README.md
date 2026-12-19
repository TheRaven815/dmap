<div align="center">

<img src="docs/images/banner.svg" alt="dmap — ultra-fast native disk space analyzer" width="100%">

**English** · [Türkçe](README.tr.md)

[![Rust](https://img.shields.io/badge/Rust-2024_edition-orange?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-Windows_%7C_cross--platform-0078D6?logo=windows&logoColor=white)](#-installation)
[![GUI](https://img.shields.io/badge/GUI-egui-4f46e5)](https://github.com/emilk/egui)
[![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-blue)](#-license)

**Find out what is eating your disk — in seconds, not minutes.**

dmap reads the NTFS Master File Table directly for raw scan speed, then shows the result
as an interactive cushion treemap, a directory tree and a file-type breakdown.

</div>

---

## ✨ Highlights

<table>
<tr>
<td width="50%" valign="top">

### ⚡ Very fast scanning
Reads the NTFS **`$MFT`** directly instead of walking folders one by one.
**2.5 million files on `C:\` in ~5.5 s** — up to **36× faster** than a regular directory walk.

</td>
<td width="50%" valign="top">

### 🗺️ Cushion treemap
Every file is a shaded rectangle sized by how much space it takes.
Big files jump out at you. Click to locate it, double-click to zoom in.

</td>
</tr>
<tr>
<td valign="top">

### 🪶 Small memory footprint
About **84 bytes per file**. 1 million files ≈ 80 MiB of RAM,
5 million ≈ 400 MiB.

</td>
<td valign="top">

### 🧹 Safe cleanup
Send to Recycle Bin or delete permanently, with guards that block
deleting critical system paths.

</td>
</tr>
<tr>
<td valign="top">

### 🔍 Powerful search
Substring, glob (`*.log`) or regex search, plus filters by size,
extension, file/folder type and date.

</td>
<td valign="top">

### 📸 Snapshots & diff
Save a scan as a compressed `.dmap` file, compare two snapshots and see
what grew (`+GB`) and what shrank (`-GB`).

</td>
</tr>
</table>

## 💽 Supported file systems & platforms

| File system | Windows | Linux | Engine |
|---|---|---|---|
| NTFS | ✅ | ✅ (`ntfs3`, `ntfs-3g`) | `$MFT` on Windows as Administrator, otherwise parallel walker |
| exFAT · FAT32 · FAT12/16 | ✅ | ✅ (`exfat`, `vfat`) | Parallel walker (hard-link checks skipped — FAT has none) |
| ReFS · UDF · CDFS | ✅ | ✅ (`udf`, `iso9660`) | Parallel walker |
| ext2/3/4 · Btrfs · XFS · F2FS · ZFS | — | ✅ | Parallel walker |
| SMB/CIFS · NFS shares | ✅ | ✅ | Parallel walker (fewer threads) |

On Linux, mounts are read from `/proc/self/mountinfo`; labels and the real type of `fuseblk`
volumes (ntfs-3g, exfat-fuse) come from udev, and USB/SD media are shown as *Removable*.
Like Windows (where mounted folders are never followed), a scan stays on one file system:
other mounts below the target and kernel pseudo file systems (`/proc`, `/sys`, `/dev`) are
skipped. Use `--cross-mounts` to descend into other mounted file systems.

## 🖼️ Screenshot

<div align="center">
<img src="docs/images/screenshot.png" alt="dmap main window: directory tree, extension list and cushion treemap" width="100%">
<sub>Directory tree (left) · extensions by size (right) · cushion treemap (bottom)</sub>
</div>

## 📦 Installation

### Download

Grab the latest build from the [Releases page](https://github.com/TheRaven815/dmap/releases/latest):

| Asset | What it is |
|---|---|
| `dmap-<version>-x64-setup.exe` | Installer (Start menu entry, optional Explorer context menu and PATH) |
| `dmap-<version>-x86_64-pc-windows-msvc-portable.zip` | Portable ZIP, no installation needed |
| `SHA256SUMS.txt` | Checksums of the files above |

The desktop app checks GitHub for a newer release at startup and shows a banner when one is
available. In an installed copy, **Download** fetches the installer in the background and checks
its SHA-256; **Update and restart** then installs it silently and reopens dmap. The portable ZIP
opens the release page instead. You can turn the check off, or run it by hand, under
**Settings → System**. From the command line: `dmap-cli update`.

### Build from source

You need [Rust](https://rustup.rs/) **1.95 or newer**.

```powershell
git clone https://github.com/TheRaven815/dmap.git
cd dmap
cargo build --release
```

The binaries end up in `target\release\`:

| File | What it is |
|---|---|
| `dmap-gui.exe` | Desktop application |
| `dmap-cli.exe` | Command-line tool for scripts and automation |

### Portable ZIP / installer

```powershell
# Portable ZIP + SHA-256 checksums in dist\ (version defaults to Cargo.toml)
.\packaging\build-portable.ps1
```

An [Inno Setup](https://jrsoftware.org/isinfo.php) script (`packaging/dmap.iss`) and a
winget manifest (`packaging/winget/`) are also included.

## 🚀 Quick start

### Desktop app

```powershell
cargo run --release -p dmap-gui
```

1. Pick a drive from the dropdown, or click **Klasör Seç** (Choose folder).
2. Press **Tara** (Scan) or **F5**.
3. Browse the tree, click rectangles in the treemap, or check the extension list on the right.

> [!TIP]
> Run dmap **as Administrator** to use the fast NTFS `$MFT` engine. As a standard user
> it falls back to the parallel folder walker, and the yellow banner offers a
> one-click restart with admin rights.

Launch options:

```powershell
dmap-gui.exe --scan D:\               # start scanning right away
dmap-gui.exe --open backup.dmap       # open a saved snapshot
dmap-gui.exe --engine fallback        # force an engine: auto | mft | fallback
```

### Command line

```powershell
# List drives and whether the fast $MFT engine can be used
dmap-cli volumes

# Scan a folder and show the biggest items
dmap-cli scan C:\Projects --exclude node_modules --exclude target

# Save a snapshot and export JSON
dmap-cli scan C:\ --save-snapshot before.dmap --format json --output report.json

# Compare two snapshots; exit code 10 if growth is 5 GB or more
dmap-cli diff before.dmap after.dmap --warn-growth 5GB
```

<details>
<summary><b>All CLI commands and options</b></summary>

| Command | Description |
|---|---|
| `volumes` | List mounted drives, file systems and `$MFT` eligibility |
| `scan <PATH>` | Scan a drive or folder |
| `inspect <FILE.dmap>` | Show or export a saved snapshot |
| `diff <BEFORE.dmap> <AFTER.dmap>` | Compare two snapshots |

| Option | Description |
|---|---|
| `--engine <auto\|mft\|fallback>` | Scan engine (default: `auto`) |
| `--format <table\|csv\|json>` | Output format (default: `table`) |
| `--output <FILE>` | Write to a file instead of the terminal |
| `--exclude <PATTERN>` | Skip a folder, file, glob or path (repeatable) |
| `--files` | Show the largest files instead of top-level folders |
| `--top <N>` | Number of rows (default: 20) |
| `--depth <N>` | Max folder depth for CSV/JSON export |
| `--logical` | Use logical size instead of size on disk |
| `--unit <iec\|si\|win>` | Size units: IEC 1024 (default), SI 1000, Windows 1024 |
| `--save-snapshot <FILE.dmap>` | Save a compressed snapshot after the scan |
| `--space-nodes` | Include `[Free Space]` and `[Unknown / Reserved]` |
| `--cross-mounts` | Linux: also descend into other file systems mounted below the target |
| `--threads <N>` | Number of worker threads |
| `--no-hardlink-dedup` | Count hard links more than once (fallback engine) |
| `--include-files` | `diff`: also list file-level changes |
| `--min-delta <SIZE>` | `diff`: ignore changes smaller than this |
| `--max-depth <N>` | `diff`: limit folder depth |
| `--warn-size` / `--crit-size <SIZE>` | Alert when the scanned total reaches a size |
| `--warn-used-pct` / `--crit-used-pct <PCT>` | Alert when the drive is this % full |
| `--warn-growth` / `--crit-growth <SIZE>` | `diff`: alert when net growth reaches a size |
| `--quiet` | No summary header (good for scripts) |
| `--no-color` | No ANSI colors |

**Exit codes:** `0` OK · `1` error · `2` usage error · `10` WARN · `11` CRIT
— handy for monitoring and scheduled tasks.

</details>

## ⌨️ Keyboard shortcuts

| Key | Action |
|---|---|
| <kbd>F5</kbd> | Scan / refresh |
| <kbd>Ctrl</kbd> + <kbd>F</kbd> | Focus search |
| <kbd>Ctrl</kbd> + <kbd>,</kbd> | Settings |
| <kbd>↑</kbd> <kbd>↓</kbd> <kbd>PgUp</kbd> <kbd>PgDn</kbd> <kbd>Home</kbd> <kbd>End</kbd> | Move in the tree |
| <kbd>←</kbd> <kbd>→</kbd> / <kbd>Enter</kbd> | Collapse / expand folder |
| <kbd>Shift</kbd> + <kbd>Enter</kbd> · double-click | Zoom into folder |
| <kbd>Backspace</kbd> | Go up one folder |
| <kbd>Delete</kbd> | Move to Recycle Bin |
| <kbd>Shift</kbd> + <kbd>Delete</kbd> | Delete permanently |
| <kbd>Ctrl</kbd> + <kbd>C</kbd> | Copy path |
| <kbd>Ctrl</kbd> + <kbd>R</kbd> | Rescan selected folder only |
| <kbd>Alt</kbd> + <kbd>Enter</kbd> | File properties (Windows Explorer / Linux file manager) |
| <kbd>Esc</kbd> | Close dialog |

## 📊 Performance

Measured on Windows with a release build. Full details: [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

| Drive | Files + folders | NTFS `$MFT` | Regular walk | Speedup |
|---|---:|---:|---:|---:|
| `C:\` (476 GiB) | 2,550,833 | **5.52 s** | 64.85 s | **11.7×** |
| `D:\` (932 GiB) | 137,123 | **1.29 s** | 46.92 s | **36.5×** |

| Benchmark | Result |
|---|---:|
| `$MFT` record parsing | **~5 GiB/s** |
| Treemap layout + shading, 100k items at 1280×720 | **17 ms** (~58 fps) |
| Memory per file | **84 bytes** |

## 🏗️ Architecture

```mermaid
flowchart LR
    subgraph scan["dmap-scanner"]
        MFT["NTFS $MFT reader"]
        FB["Parallel folder walker"]
    end
    CORE["dmap-core<br/>tree arena · search · snapshots · export"]
    TM["dmap-treemap<br/>squarified layout · cushion shading"]
    GUI["dmap-gui<br/>egui desktop app"]
    CLI["dmap-cli<br/>command line"]

    MFT --> CORE
    FB --> CORE
    CORE --> TM
    CORE --> CLI
    TM --> GUI
    CORE --> GUI
```

| Crate | Role |
|---|---|
| [`dmap-core`](crates/dmap-core) | Compact in-memory tree, size totals, search, `.dmap` snapshots, CSV/JSON export, diff |
| [`dmap-scanner`](crates/dmap-scanner) | NTFS `$MFT` reader and cross-platform parallel walker, with hard-link dedup |
| [`dmap-treemap`](crates/dmap-treemap) | Squarified treemap layout, cushion shading, color palettes (incl. colorblind-safe Okabe-Ito) |
| [`dmap-gui`](crates/dmap-gui) | Desktop app: tree, treemap, extension panel, search, file actions, settings |
| [`dmap-cli`](crates/dmap-cli) | Command-line tool for scans, exports, snapshots and monitoring |

## 🛠️ Development

```powershell
cargo test --workspace                                  # all tests
cargo clippy --workspace --all-targets -- -D warnings   # strict lints
cargo bench --workspace                                 # Criterion benchmarks
cargo run --release -p dmap-core --example mem_profile  # memory profile
```

### Releasing

Releases are built by GitHub Actions ([`.github/workflows/release.yml`](.github/workflows/release.yml)).
Bump `version` in the root `Cargo.toml`, commit, then push a tag:

```powershell
git tag v0.2.0
git push origin v0.2.0
```

The workflow runs the tests, builds the portable ZIP and the installer on Windows, and
publishes them with `SHA256SUMS.txt` as a GitHub Release. Tags with a suffix such as
`v0.2.0-beta.1` become pre-releases, which the in-app update check ignores. If the tag and
`Cargo.toml` disagree, the build uses the tag's version and prints a warning.

## 📄 License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

---

<p align="center">Developed by <a href="https://github.com/TheRaven815"><b>RavenCorp</b></a></p>
