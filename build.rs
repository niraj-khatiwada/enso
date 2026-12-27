fn main() {
    // Embed the app icon and application manifest in enso.exe (see
    // assets/enso.rc and assets/enso.manifest.xml).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/enso.rc");
        println!("cargo:rerun-if-changed=assets/enso.ico");
        println!("cargo:rerun-if-changed=assets/enso.manifest.xml");
        embed_resource::compile("assets/enso.rc", embed_resource::NONE)
            .manifest_required()
            .expect("embedding the Windows resources");
    }
}
