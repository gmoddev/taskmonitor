fn main() {
    println!("cargo:rerun-if-changed=resources/TaskLensMonitor.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let Manifest = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap())
            .join("resources/TaskLensMonitor.manifest");
        println!("cargo:rustc-link-arg-bin=tasklens-monitor=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=tasklens-monitor=/MANIFESTINPUT:{}",
            Manifest.display()
        );
    }
}
