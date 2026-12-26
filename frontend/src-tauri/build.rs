fn main() {
    println!("cargo:rerun-if-env-changed=SPEECH_BUILD_MODE");
    let schemas = std::path::Path::new("../shared/contracts/schemas");
    println!("cargo:rerun-if-changed={}", schemas.display());
    let mut source = String::from("fn schema(name:&str)->Option<&'static str>{match name{");
    for entry in std::fs::read_dir(schemas).unwrap() {
        let path = entry.unwrap().path();
        let key = path.file_stem().unwrap().to_str().unwrap();
        if key == "operationReceipt"
            || key == "resourceCommand"
            || key.starts_with("resourceResult_")
        {
            source += &format!(
                "{key:?}=>Some(include_str!({:?})),",
                path.canonicalize().unwrap()
            );
        }
    }
    source += "_=>None}}";
    std::fs::write(
        std::path::Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("contracts.rs"),
        source,
    )
    .unwrap();
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "desktop_invoke",
            "desktop_platform",
            "desktop_save",
        ]),
    ))
    .expect("Failed to build Tauri resources")
}
