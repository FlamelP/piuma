//! L'icona di Piuma dentro l'eseguibile di Windows, e sul Mac le parti che non ci sono in tutte le versioni.

fn main() {
    println!("cargo:rerun-if-changed=icona/piuma.ico");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => winresource::WindowsResource::new().set_icon("icona/piuma.ico").compile().expect("icona di Windows"),
        // Arrivata con macOS 12.3: così Piuma si apre anche prima, senza la condivisione dello schermo.
        Ok("macos") => println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit"),
        _ => {}
    }
}
