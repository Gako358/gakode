_: {
  perSystem =
    { config, pkgs, ... }:
    {
      devShells.default = pkgs.mkShell {
        inherit (config.checks.pre-commit) shellHook;
        packages = with pkgs; [
          cargo
          rustc
          clippy
          rustfmt
          rust-analyzer
          pkg-config
          git
          jq
          ripgrep
          nixfmt
          statix
          deadnix
          actionlint
        ];
      };
    };
}
