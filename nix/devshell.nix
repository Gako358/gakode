_: {
  perSystem =
    {
      config,
      pkgs,
      testPrograms,
      imageHelperPath,
      wlPastePath,
      lazygitPath,
      ...
    }:
    {
      devShells.default = pkgs.mkShell {
        GAKODE_IMAGE_HELPER = imageHelperPath;
        GAKODE_WL_PASTE = wlPastePath;
        GAKODE_LAZYGIT = lazygitPath;
        shellHook = ''
          ${config.checks.pre-commit.shellHook}
          if [ -t 2 ] || [ -n "''${DIRENV_IN_ENVRC:-}" ]; then
            cat >&2 <<'EOF'
          Test gakode apart from your daily one:
            nix run .#dev -- login copilot   log in once (separate from your daily gakode)
            nix run .#dev                    build and open the UI
            nix run .#dev -- stop --force    stop the dev daemon
          In the UI: open a project, wait for Ready, then SPC e S then i should show nix and
          gh as ok (gh needs a github.com remote or configured owners).
          All checks: nix flake check
          EOF
          fi
        '';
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
