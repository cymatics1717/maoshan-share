fn main() {
    let ui = concat!(env!("CARGO_MANIFEST_DIR"), "/../desktop/ui/main.slint");
    slint_build::compile(ui).unwrap();
    // Skia objects reference std::__ndk1::__hash_memory, removed from
    // modern libc++; provide it ourselves (see cpp/hash_memory_shim.cpp).
    cc::Build::new()
        .file("cpp/hash_memory_shim.cpp")
        .compile("hash_memory_shim");
    // Ensure DT_NEEDED on the bundled libc++_shared.so.
    println!("cargo:rustc-link-lib=dylib=c++_shared");
}
