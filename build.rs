fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/app.ico", "1");
        res.set("ProductName", "NAPH-AIOshow");
        res.set(
            "FileDescription",
            "NAPH-AIOshow — Jonsbo Digital Display Service, Tray & Widget",
        );
        res.set("CompanyName", "NAPH (naphnamworks)");
        res.set("LegalCopyright", "Copyright (c) 2026 NAPH (naphnamworks)");
        if let Err(e) = res.compile() {
            panic!("Failed to compile Windows icon resource: {}", e);
        }
    }
}
