_: {
  perSystem =
    {
      pkgs,
      lib,
      rustSource,
      imageHelperPath,
      wlPastePath,
      lazygitPath,
      ...
    }:
    let
      mkGakode =
        claudeExe:
        let
          resolvedClaudeExe =
            if claudeExe == null then
              null
            else if claudeExe != "" && lib.hasPrefix "/" claudeExe then
              claudeExe
            else
              throw "mkGakode claudeExe must be null or a non-empty absolute path";
        in
        pkgs.rustPlatform.buildRustPackage (
          {
            pname = "gakode";
            version = "0.1.0";
            src = rustSource;
            cargoLock.lockFile = ../Cargo.lock;
            cargoBuildFlags = [
              "-p"
              "gakode"
              "--bin"
              "gakode"
              "-p"
              "gakode-worker"
              "--bin"
              "gakode-worker"
            ];
            doCheck = false;
            stripAllList = [ "bin" ];
            GAKODE_IMAGE_HELPER = imageHelperPath;
            GAKODE_WL_PASTE = wlPastePath;
            GAKODE_LAZYGIT = lazygitPath;
            meta = {
              description = "Terminal client, daemon and worker for agentic coding sessions";
              license = lib.licenses.mit;
              mainProgram = "gakode";
            };
          }
          // lib.optionalAttrs (resolvedClaudeExe != null) {
            GAKODE_BUNDLED_CLAUDE = resolvedClaudeExe;
          }
        );

      gakode = mkGakode null;

      managedClaudeStub = pkgs.writeShellScript "managed-claude-stub" ''
        set -eu
        printf '%s\n' "$*" >> "$GAKODE_TEST_CLAUDE_LOG"
        if [ "$#" -ne 2 ] || [ "$1" != "auth" ] || [ "$2" != "login" ]; then
          exit 97
        fi
        if [ -n "''${GAKODE_TEST_CLAUDE_EXIT_CODE-}" ]; then
          exit "$GAKODE_TEST_CLAUDE_EXIT_CODE"
        fi
        exit 0
      '';
      managedGakode = (mkGakode managedClaudeStub).overrideAttrs (_: {
        CARGO_PROFILE_RELEASE_LTO = "off";
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "16";
      });
    in
    {
      packages = {
        nix-mcp = pkgs.callPackage ../integrations/nix-mcp { };
        gh-mcp = pkgs.callPackage ../integrations/gh-mcp { };
        git-mcp = pkgs.callPackage ../integrations/git-mcp { };
        docker-mcp = pkgs.callPackage ../integrations/docker-mcp { };
        agent-bus = pkgs.callPackage ../integrations/agent-bus { };
        gakode-jail = pkgs.callPackage ../integrations/jail { };
        inherit gakode;
        default = gakode;
      };

      checks.managed-claude =
        pkgs.runCommand "managed-claude-check"
          {
            nativeBuildInputs = [
              managedGakode
              pkgs.gnugrep
            ];
          }
          ''
            set -euo pipefail

            tmpdir="$(mktemp -d)"
            trap 'rm -rf "$tmpdir"' EXIT

            export HOME="$tmpdir/home"
            export XDG_CONFIG_HOME="$HOME/.config"
            export XDG_CACHE_HOME="$HOME/.cache"
            export XDG_STATE_HOME="$HOME/.local/state"
            export XDG_RUNTIME_DIR="$tmpdir/runtime"
            mkdir -p "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_STATE_HOME" "$XDG_RUNTIME_DIR"

            export PATH="${pkgs.coreutils}/bin:${pkgs.gnugrep}/bin"
            if command -v claude >/dev/null 2>&1; then
              echo "unexpected claude on PATH" >&2
              exit 1
            fi

            test ! -e "${managedGakode}/bin/claude"

            export GAKODE_TEST_CLAUDE_LOG="$tmpdir/claude.log"
            "${managedGakode}/bin/gakode" login claude >/dev/null

            grep -Fx "auth login" "$GAKODE_TEST_CLAUDE_LOG" >/dev/null

            export GAKODE_TEST_CLAUDE_EXIT_CODE=19
            if "${managedGakode}/bin/gakode" login claude >"$tmpdir/fail.out" 2>&1; then
              echo "expected login failure" >&2
              exit 1
            fi
            grep -F "claude auth login exited with" "$tmpdir/fail.out" >/dev/null

            test "$(wc -l < "$GAKODE_TEST_CLAUDE_LOG")" -eq 2
            test "$(grep -Fxc "auth login" "$GAKODE_TEST_CLAUDE_LOG")" -eq 2

            touch "$out"
          '';
    };
}
