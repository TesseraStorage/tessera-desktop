fn main() {
    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown".into());
    println!("cargo:rustc-env=TESSERA_TARGET={target}");
    tauri_build::build();
}
