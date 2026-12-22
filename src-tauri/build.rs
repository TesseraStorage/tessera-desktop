fn main() {
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown".into());
    println!("cargo:rustc-env=TESSERA_TARGET={target}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=windows-app-manifest.xml");
        let manifest = std::fs::read_to_string("windows-app-manifest.xml")
            .expect("windows application manifest");
        let mut windows = tauri_build::WindowsAttributes::new();
        windows = windows.app_manifest(manifest);
        let attrs = tauri_build::Attributes::new().windows_attributes(windows);
        tauri_build::try_build(attrs).expect("failed to run tauri-build");
        return;
    }
    tauri_build::build();
}
