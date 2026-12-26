fn main() {
    println!("cargo:rerun-if-changed=csrc");
    let mut build = cc::Build::new();
    build
        .include("csrc")
        .file("csrc/sqlite-vec.c")
        .file("csrc/fx_kernel.c")
        .define("SQLITE_CORE", None)
        // Distances over a million vectors are unusable without optimisation, also in debug builds.
        .opt_level(3)
        // sqlite-vec.c is vendored; its warnings are upstream's.
        .warnings(false);
    build.compile("swiftvec");
}
