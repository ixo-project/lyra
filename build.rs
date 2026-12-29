fn main() {
    slint_build::compile("ui/app.slint").expect("failed to compile ui/app.slint");

    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=packaging/windows/lyra.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("packaging/windows/lyra.ico");
        res.set("ProductName", "Lyra");
        res.set("FileDescription", "Lyra — Lightweight YouTube Music Client");
        res.compile().expect("failed to compile Windows icon resource");
    }
}
