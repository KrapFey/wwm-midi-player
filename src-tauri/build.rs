fn main() {
    let mut attributes = tauri_build::Attributes::new();
    // Release builds run as administrator (app.manifest); debug builds and tests
    // don't, so `cargo run`/`cargo test` work from a normal terminal.
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo:rerun-if-changed=app.manifest");
        attributes = attributes.windows_attributes(
            tauri_build::WindowsAttributes::new().app_manifest(include_str!("app.manifest")),
        );
    }
    tauri_build::try_build(attributes).expect("failed to run the Tauri build script");
}
