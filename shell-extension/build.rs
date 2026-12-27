fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // Rust's cdylib export table emits non-PRIVATE directives for #[no_mangle] COM
        // entrypoints (DllCanUnloadNow, DllGetClassObject, DllRegisterServer,
        // DllUnregisterServer), triggering harmless MSVC warning LNK4104.
        println!("cargo:rustc-cdylib-link-arg=/IGNORE:4104");
    }
}
