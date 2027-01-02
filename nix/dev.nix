{ self, ... }:
{
  perSystem =
    {
      pkgs,
      lib,
      imageHelperPath,
      wlPastePath,
      lazygitPath,
      ...
    }:
    let
      # Stands in for `programs.gakode.package` while evaluating the real
      # home-manager module below, so that evaluation never forces a build of
      # the release `gakode`/`gakode-worker` derivation; the script replaces
      # `.worker` and `.jail.launcher` in the generated config with its own
      # cargo-built binaries at run time.
      devPackageStub = pkgs.runCommand "gakode-dev-package-stub" { } ''
        mkdir -p $out/bin
        for b in gakode gakode-worker; do
          printf '#!/bin/sh\nexit 0\n' > "$out/bin/$b"
          chmod +x "$out/bin/$b"
        done
      '';

      devEval = lib.evalModules {
        specialArgs = { inherit pkgs; };
        modules = [
          {
            _module.freeformType = lib.types.lazyAttrsOf lib.types.anything;
            home.homeDirectory = "/var/empty";
            xdg.cacheHome = "/var/empty/.cache";
          }
          self.homeModules.default
          {
            programs.gakode = {
              enable = true;
              package = devPackageStub;
              claude.package = null;
              nixMcp = {
                enable = true;
                slice = null;
              };
              ghMcp.enable = true;
              notes.enable = false;
              mugge.enable = false;
              persistence = false;
            };
          }
        ];
      };

      # The config.json a managed home would get, except for `.worker` and
      # `.jail.launcher`, which the script below rewrites to point at its own
      # build.
      devConfigTemplate =
        pkgs.writeText "gakode-dev-config-template.json"
          devEval.config.xdg.configFile."gakode/config.json".text;

      cargoToolsPath = lib.makeBinPath [
        pkgs.cargo
        pkgs.rustc
        pkgs.stdenv.cc
        pkgs.binutils
      ];
      # Deliberately not `runtimeInputs`: the daemon forwards the client's own
      # PATH to the worker, so these tools must land on *that* PATH rather
      # than wrap this script in a PATH-prefixing binary.
      sessionToolsPath = lib.makeBinPath [
        pkgs.bash
        pkgs.coreutils
        pkgs.git
        pkgs.jq
        pkgs.ripgrep
      ];

      jqBin = lib.getExe pkgs.jq;
      sedBin = "${pkgs.gnused}/bin/sed";
      gitBin = lib.getExe pkgs.git;
      flockBin = "${pkgs.util-linux}/bin/flock";
      setsidBin = "${pkgs.util-linux}/bin/setsid";
      stripBin = "${pkgs.binutils}/bin/strip";
      nixStoreBin = "${pkgs.nix}/bin/nix-store";

      devApp = pkgs.writeShellApplication {
        name = "gakode-dev";
        # The cargo toolchain's PATH is deliberately scoped to the build
        # subshell only; it never needs to reach the later exec'd commands.
        excludeShellChecks = [
          "SC2030"
          "SC2031"
        ];
        text = ''
          repo=$(${gitBin} rev-parse --show-toplevel)
          if [ ! -f "$repo/crates/gakode/Cargo.toml" ]; then
            echo "gakode-dev: $repo is not the gakode repository" >&2
            exit 1
          fi

          (
            export PATH="${cargoToolsPath}:$PATH"
            export GAKODE_IMAGE_HELPER="${imageHelperPath}"
            export GAKODE_WL_PASTE="${wlPastePath}"
            export GAKODE_LAZYGIT="${lazygitPath}"
            cd "$repo" || exit 1
            cargo build --locked --target-dir "$repo/target" -p gakode --bin gakode -p gakode-worker --bin gakode-worker
          )

          dev_state="''${XDG_STATE_HOME:-$HOME/.local/state}/gakode-dev"
          mkdir -p "$dev_state"
          chmod 700 "$dev_state"
          mkdir -p "$dev_state/bin"

          tmp_gakode=$(mktemp "$dev_state/bin/.gakode.XXXXXX")
          cp "$repo/target/debug/gakode" "$tmp_gakode"
          chmod 755 "$tmp_gakode"
          mv -f "$tmp_gakode" "$dev_state/bin/gakode"

          tmp_dir=$(mktemp -d)
          trap 'rm -rf "$tmp_dir"' EXIT
          cp "$repo/target/debug/gakode-worker" "$tmp_dir/gakode-worker"
          chmod 755 "$tmp_dir/gakode-worker"
          ${stripBin} "$tmp_dir/gakode-worker"
          worker=$(${nixStoreBin} --add "$tmp_dir/gakode-worker")
          # The EXIT trap does not run on `exec`.
          rm -rf "$tmp_dir"

          jail_launcher=$(${jqBin} -r '.jail.launcher' "${devConfigTemplate}")
          launcher_config=$(${sedBin} -n 's/.*--config \([^ ]*\) .*/\1/p' "$jail_launcher")
          if [ -z "$launcher_config" ]; then
            echo "gakode-dev: could not read the jail launcher config path from $jail_launcher" >&2
            exit 1
          fi

          jail_cache="''${XDG_CACHE_HOME:-$HOME/.cache}/gakode-dev-jail"
          ${jqBin} --arg c "$jail_cache" '.cacheDir = $c' "$launcher_config" > "$dev_state/jail.json"

          # A repeated `--config` wins last, so this wraps the generated
          # launcher instead of editing its (read-only, store) config.
          wrapper_launcher="$dev_state/bin/gakode-jail-launch"
          {
            printf '#!/bin/sh\n'
            printf 'exec %q --config %q "$@"\n' "$jail_launcher" "$dev_state/jail.json"
          } > "$wrapper_launcher"
          chmod 755 "$wrapper_launcher"

          ${jqBin} --arg w "$worker" --arg l "$wrapper_launcher" \
            '.worker = $w | .jail.launcher = $l' "${devConfigTemplate}" > "$dev_state/config.json"

          : "''${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR is not set}"
          orig_runtime="$XDG_RUNTIME_DIR"
          # Must be resolved against the real runtime directory before it is
          # replaced below, or the defaults would point into the dev one.
          : "''${DBUS_SESSION_BUS_ADDRESS:=unix:path=$orig_runtime/bus}"
          export DBUS_SESSION_BUS_ADDRESS
          if [ -n "''${WAYLAND_DISPLAY:-}" ]; then
            case "$WAYLAND_DISPLAY" in
              /*) ;;
              *) WAYLAND_DISPLAY="$orig_runtime/$WAYLAND_DISPLAY" ;;
            esac
            export WAYLAND_DISPLAY
          fi

          dev_runtime="$orig_runtime/gakode-dev"
          mkdir -p "$dev_runtime"
          chmod 700 "$dev_runtime"

          export GAKODE_CONFIG="$dev_state/config.json"
          export XDG_STATE_HOME="$dev_state"
          export XDG_RUNTIME_DIR="$dev_runtime"

          export PATH="$PATH:${sessionToolsPath}"

          # A bare `gakode --` would attach, and could start gakode.service.
          if [ "''${1:-}" = "--" ]; then
            shift
          fi
          if [ "$#" -gt 0 ]; then
            exec "$dev_state/bin/gakode" "$@"
          fi

          runtime_gakode_dir="$dev_runtime/gakode"
          lock_file="$runtime_gakode_dir/daemon.lock"
          if [ -f "$lock_file" ]; then
            if ! ${flockBin} -n "$lock_file" true; then
              pid=$(cat "$lock_file" 2>/dev/null || true)
              case "$pid" in
                *[!0-9]*|"") pid="" ;;
              esac
              if [ -n "$pid" ]; then
                kill -TERM "$pid" 2>/dev/null || true
              fi
              if ! ${flockBin} -w 90 "$lock_file" true; then
                echo "gakode-dev: the previous dev daemon''${pid:+ (pid $pid)} did not stop within 90 s; stop it and try again" >&2
                exit 1
              fi
            fi
          fi

          socket_file="$runtime_gakode_dir/daemon.sock"
          rm -f "$socket_file"
          daemon_log="$dev_state/daemon.log"
          ${setsidBin} "$dev_state/bin/gakode" daemon </dev/null >"$daemon_log" 2>&1 &
          daemon_pid=$!

          deadline=$((SECONDS + 20))
          while [ ! -S "$socket_file" ]; do
            if ! kill -0 "$daemon_pid" 2>/dev/null; then
              echo "gakode-dev: the dev daemon exited before starting; see $daemon_log" >&2
              cat "$daemon_log" >&2 || true
              exit 1
            fi
            if [ "$SECONDS" -ge "$deadline" ]; then
              echo "gakode-dev: timed out waiting for the dev daemon socket at $socket_file" >&2
              exit 1
            fi
            sleep 0.2
          done

          exec "$dev_state/bin/gakode"
        '';
      };
    in
    {
      apps.dev = {
        type = "app";
        program = "${devApp}/bin/gakode-dev";
      };
      checks.dev = devApp;
    };
}
