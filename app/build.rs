fn main() {
    println!("cargo:rerun-if-changed=assets/strela.ico");
    println!("cargo:rerun-if-env-changed=STRELA_VERSION");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let version =
            std::env::var("STRELA_VERSION").unwrap_or_else(|_| std::env::var("CARGO_PKG_VERSION").unwrap_or_default());
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/strela.ico")
            .set("ProductName", "Стрела")
            .set("FileDescription", "Стрела — файловый менеджер")
            .set("LegalCopyright", "MIT")
            .set("FileVersion", &version)
            .set("ProductVersion", &version);
        if let Err(e) = res.compile() {
            println!("cargo:warning=не удалось встроить иконку: {e}");
        }
    }
}
