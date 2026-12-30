_: {
  perSystem =
    {
      config,
      pkgs,
      testPrograms,
      ...
    }:
    {
      devShells.default = pkgs.mkShell {
        inherit (config.checks.pre-commit) shellHook;
        packages =
          with pkgs;
          [
            cargo
            rustc
            clippy
            rustfmt
            rust-analyzer
            pkg-config
            jq
            nixfmt
            statix
            deadnix
            actionlint
          ]
          ++ testPrograms;
      };
    };
}
