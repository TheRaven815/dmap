fn main() {
    println!("cargo:rerun-if-changed=../../assets/dmap.ico");
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "dmap — Disk Space Analyzer CLI")
            .set("FileDescription", "Ultra-fast command-line disk analyzer, exporter & snapshot diff tool")
            .set("CompanyName", "RavenCorp")
            .set("LegalCopyright", "Copyright (c) 2026 RavenCorp. MIT OR Apache-2.0")
            .set("OriginalFilename", "dmap-cli.exe")
            .set("InternalName", "dmap-cli");

        let icon_path = std::path::Path::new("../../assets/dmap.ico");
        if icon_path.exists() {
            res.set_icon("../../assets/dmap.ico");
        }

        if let Err(err) = res.compile() {
            println!("cargo:warning=winresource failed for dmap-cli: {err}");
        }
    }
}
