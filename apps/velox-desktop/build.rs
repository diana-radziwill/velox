//! Включает экспериментальный API только в изолированной сборке с патчем GPUI.

fn main() {
    println!("cargo:rustc-check-cfg=cfg(velox_mutable_atlas)");
    println!("cargo:rerun-if-env-changed=VELOX_BUILD_MUTABLE_ATLAS");
    if std::env::var("VELOX_BUILD_MUTABLE_ATLAS").as_deref() == Ok("1") {
        println!("cargo:rustc-cfg=velox_mutable_atlas");
    }
}
