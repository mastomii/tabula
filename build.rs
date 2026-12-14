// Embeds the application icon and version info in the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico").set("ProductName", "Tabula").set("FileDescription", "Tabula");
        if let Err(e) = res.compile() {
            // A missing resource compiler should not break the build: the exe just has no icon.
            println!("cargo:warning=could not embed the Windows icon: {}", e);
        }
    }
}
