fn main() {
    println!("cargo::rustc-check-cfg=cfg(have_c_avx2)");

    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if arch == "x86_64" {
        cc::Build::new()
            .file("src/avx2.c")
            .flag_if_supported("-mavx2")
            .compile("gakode_kernels_experiment_avx2");
        println!("cargo::rustc-cfg=have_c_avx2");
    }
}
