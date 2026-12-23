//! L'icona di Piuma dentro l'eseguibile di Windows.

fn main() {
    println!("cargo:rerun-if-changed=icona/piuma.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new().set_icon("icona/piuma.ico").compile().expect("icona di Windows");
    }
}
