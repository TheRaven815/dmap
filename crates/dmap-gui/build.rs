fn main() {
    println!("cargo:rerun-if-changed=../../assets/dmap.ico");
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "dmap — Disk Space Analyzer")
            .set("FileDescription", "Ultra-fast native NTFS $MFT & Cushion Treemap disk space analyzer")
            .set("CompanyName", "RavenCorp")
            .set("LegalCopyright", "Copyright (c) 2026 RavenCorp. MIT OR Apache-2.0")
            .set("OriginalFilename", "dmap-gui.exe")
            .set("InternalName", "dmap-gui");

        let icon_path = std::path::Path::new("../../assets/dmap.ico");
        if icon_path.exists() {
            res.set_icon("../../assets/dmap.ico");
        }

        if let Err(err) = res.compile() {
            println!("cargo:warning=winresource failed for dmap-gui: {err}");
        }
    }
}
