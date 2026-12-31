fn main() {
    // Embed icon + version info into the .exe when targeting Windows.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("icon.ico");
        res.set("ProductName", "Rustream");
        res.set("FileDescription", "Rustream — floating radio player widget");
        res.set("CompanyName", "oktosoma");
        if let Err(e) = res.compile() {
            // Icon is cosmetic; never fail the build over it.
            println!("cargo:warning=winresource failed: {e}");
        }
    }
    println!("cargo:rerun-if-changed=icon.ico");
}
