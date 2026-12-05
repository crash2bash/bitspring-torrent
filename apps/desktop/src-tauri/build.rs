fn main() {
    // Windows has its own app, WinUI over the engine's DLL (apps/windows): this one is not
    // built there.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        panic!("the Tauri app is not built for Windows; the Windows app is apps/windows (build.ps1)");
    }
    tauri_build::build()
}
