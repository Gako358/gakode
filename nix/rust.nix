_: {
  perSystem =
    { lib, pkgs, ... }:
    let
      rustSource = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions [
          ../Cargo.toml
          ../Cargo.lock
          ../rustfmt.toml
          ../crates
          ../assets
        ];
      };

      # Programs the workspace's own tests spawn (e.g. setsid from
      # util-linux in gakode-exec, pgrep from procps in gakode); shared
      # between checks.tests and the dev shell so they cannot drift apart.
      testPrograms = with pkgs; [
        bash
        coreutils
        git
        procps
        ripgrep
        util-linux
      ];

      cargoCheck =
        {
          name,
          command,
          extraInputs ? [ ],
        }:
        pkgs.stdenv.mkDerivation {
          inherit name;
          src = rustSource;
          cargoDeps = pkgs.rustPlatform.importCargoLock { lockFile = ../Cargo.lock; };
          nativeBuildInputs =
            with pkgs;
            [
              rustPlatform.cargoSetupHook
              cargo
              rustc
              clippy
              rustfmt
              pkg-config
            ]
            ++ extraInputs;
          buildPhase = ''
            export HOME=$TMPDIR
            ${command}
          '';
          installPhase = "touch $out";
        };
    in
    {
      _module.args = {
        inherit rustSource cargoCheck testPrograms;
      };
    };
}
