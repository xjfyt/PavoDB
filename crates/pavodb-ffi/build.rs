fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Do not embed the absolute Cargo target directory in linked hosts.
        println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libpavodb_ffi.dylib");
    }
}
