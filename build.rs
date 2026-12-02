// Bakes the mic-hook DLL into MoneyBoard.exe when build.cmd points MB_APO_DLL at it,
// so the exe can be shared as a single file.
fn main() {
    println!("cargo::rustc-check-cfg=cfg(embedded_apo)");
    println!("cargo::rerun-if-env-changed=MB_APO_DLL");
    if let Ok(p) = std::env::var("MB_APO_DLL") {
        if std::path::Path::new(&p).exists() {
            println!("cargo::rerun-if-changed={p}");
            println!("cargo::rustc-cfg=embedded_apo");
        }
    }
}
