//! Windows : intègre l'icône (assets/oxyterm.ico) et les informations de
//! version (nom, description, version de Cargo.toml) à l'exécutable.

fn main() {
    println!("cargo:rerun-if-changed=assets/oxyterm.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/oxyterm.ico");
        res.set("ProductName", "Oxyterm");
        res.compile().expect("ressources Windows (icône)");
    }
}
