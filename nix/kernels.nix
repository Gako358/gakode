_: {
  perSystem =
    {
      pkgs,
      lib,
      system,
      ...
    }:
    lib.optionalAttrs (system == "x86_64-linux") {
      packages.kernels-report = pkgs.rustPlatform.buildRustPackage {
        pname = "gakode-kernels-report";
        version = "0.0.0";
        src = ../crates/gakode-kernels;
        cargoRoot = "experiment";
        buildAndTestSubdir = "experiment";
        cargoLock.lockFile = ../crates/gakode-kernels/experiment/Cargo.lock;
        postInstall = ''
          $out/bin/kernels-report > $out/report.json
        '';
        meta.description = "Throwaway AVX2 kernel benchmark that decides D4 (keep or drop native code)";
      };
    };
}
