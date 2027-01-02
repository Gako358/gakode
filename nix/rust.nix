_: {
  perSystem =
    { lib, pkgs, ... }:
    let
      rustFiles = lib.fileset.unions [
        ../Cargo.toml
        ../Cargo.lock
        ../rustfmt.toml
        ../crates
        ../assets
      ];

      rustSource = lib.fileset.toSource {
        root = ../.;
        fileset = rustFiles;
      };

      # The gakode-views tests embed the README; it stays out of rustSource so
      # that README edits do not rebuild the package.
      checkSource = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.union rustFiles ../README.md;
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

      # The only way chat images get decoded: an isolated, Nix-built CPython
      # script (no network, no shell, no filesystem writes) run as a
      # subprocess.
      imageHelper =
        pkgs.writers.writePython3 "gakode-image-helper"
          {
            libraries = [ pkgs.python3Packages.pillow ];
          }
          ''
            import json
            import sys
            import base64
            import io
            import warnings
            import resource

            from PIL import Image

            MAX_STDIN_BYTES = 7 * 1024 * 1024
            MAX_FILE_BYTES = 5 * 1024 * 1024
            MAX_OUTPUT_BYTES = 1024 * 1024
            MAX_SIDE = 8192
            MAX_PIXELS = 16777216
            MAX_ADDRESS_SPACE = 384 * 1024 * 1024
            TARGET_WIDTH = 320
            TARGET_HEIGHT = 240
            BACKGROUND = (32, 32, 32)

            ALLOWED_FORMATS = {
                "image/png": "PNG",
                "image/jpeg": "JPEG",
                "image/gif": "GIF",
                "image/webp": "WEBP",
                "image/bmp": "BMP",
            }


            def fail():
                sys.exit(1)


            def decode_request(raw):
                if len(raw) > MAX_STDIN_BYTES:
                    fail()
                request = json.loads(raw.decode("utf-8"))
                if not isinstance(request, dict):
                    fail()
                media_type = request.get("media_type")
                data = request.get("data")
                if not isinstance(media_type, str) or not isinstance(data, str):
                    fail()
                fmt = ALLOWED_FORMATS.get(media_type)
                if fmt is None:
                    fail()
                file_bytes = base64.b64decode(data, validate=True)
                if len(file_bytes) > MAX_FILE_BYTES:
                    fail()
                return fmt, file_bytes


            def load_image(fmt, file_bytes):
                Image.MAX_IMAGE_PIXELS = MAX_PIXELS
                warnings.simplefilter("error", Image.DecompressionBombWarning)
                image = Image.open(io.BytesIO(file_bytes), formats=[fmt])
                if image.format != fmt:
                    fail()
                width, height = image.size
                if width <= 0 or height <= 0 or width > MAX_SIDE or height > MAX_SIDE:
                    fail()
                if width * height > MAX_PIXELS:
                    fail()
                image.load()
                return image


            def scaled_size(width, height):
                scale = min(TARGET_WIDTH / width, TARGET_HEIGHT / height)
                new_width = max(1, min(TARGET_WIDTH, round(width * scale)))
                new_height = max(1, min(TARGET_HEIGHT, round(height * scale)))
                return new_width, new_height


            def render(image):
                if image.mode not in ("RGB", "RGBA"):
                    image = image.convert("RGBA")
                new_width, new_height = scaled_size(image.width, image.height)
                if (new_width, new_height) != image.size:
                    image = image.resize((new_width, new_height), Image.Resampling.LANCZOS)
                if image.mode == "RGBA":
                    background = Image.new("RGB", image.size, BACKGROUND)
                    background.paste(image, mask=image.split()[3])
                    image = background
                elif image.mode != "RGB":
                    image = image.convert("RGB")
                rgb = [channel for pixel in image.getdata() for channel in pixel]
                return image.width, image.height, rgb


            def main():
                resource.setrlimit(
                    resource.RLIMIT_AS, (MAX_ADDRESS_SPACE, MAX_ADDRESS_SPACE)
                )
                raw = sys.stdin.buffer.read(MAX_STDIN_BYTES + 1)
                fmt, file_bytes = decode_request(raw)
                image = load_image(fmt, file_bytes)
                width, height, rgb = render(image)
                output = json.dumps(
                    {"width": width, "height": height, "rgb": rgb},
                    separators=(",", ":"),
                ).encode("utf-8")
                if len(output) > MAX_OUTPUT_BYTES:
                    fail()
                sys.stdout.buffer.write(output)


            if __name__ == "__main__":
                try:
                    main()
                except SystemExit:
                    raise
                except BaseException:
                    fail()
          '';

      imageFixtures =
        pkgs.writers.writePython3 "gakode-image-fixtures"
          {
            libraries = [ pkgs.python3Packages.pillow ];
          }
          ''
            import base64
            import io
            import json
            import sys

            from PIL import Image

            out_dir = sys.argv[1]


            def write_fixture(name, image, media_type="image/png"):
                buf = io.BytesIO()
                image.save(buf, format="PNG")
                data = base64.b64encode(buf.getvalue()).decode("ascii")
                with open(f"{out_dir}/{name}.json", "w") as f:
                    json.dump({"media_type": media_type, "data": data}, f)


            two_color = Image.new("RGB", (320, 1), (255, 0, 0))
            two_color.paste((0, 0, 255), (160, 0, 320, 1))
            write_fixture("two-color", two_color)

            mismatch = Image.new("RGB", (2, 1), (10, 20, 30))
            write_fixture("mime-mismatch", mismatch, media_type="image/jpeg")

            write_fixture("too-wide", Image.new("RGB", (8193, 1)))
            write_fixture("most-pixels", Image.new("RGB", (8192, 2048)))
            write_fixture("too-many-pixels", Image.new("RGB", (8192, 2049)))

            max_size = Image.new("RGB", (320, 240), (255, 255, 255))
            write_fixture("max-size", max_size)
          '';

      imageHelperPath = "${imageHelper}";
      wlPastePath = "${pkgs.wl-clipboard}/bin/wl-paste";

      # Lazygit loads `<gitdir>/lazygit.yml` on its own, and the jail leaves that path
      # writable by a jailed agent while lazygit itself runs on the host, so the bundled
      # binary is patched at its one call site to never load it.
      lazygit = pkgs.lazygit.overrideAttrs (old: {
        nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [ pkgs.makeWrapper ];
        postPatch = (old.postPatch or "") + ''
          substituteInPlace pkg/gui/gui.go --replace-fail \
            'gui.Config.ReloadUserConfigForRepo(gui.getPerRepoConfigFiles())' \
            'gui.Config.ReloadUserConfigForRepo(nil)'
        '';
        postFixup = (old.postFixup or "") + ''
          wrapProgram $out/bin/lazygit --suffix PATH : ${lib.makeBinPath [ pkgs.git ]}
        '';
      });
      lazygitPath = "${lazygit}/bin/lazygit";

      cargoCheck =
        {
          name,
          command,
          extraInputs ? [ ],
        }:
        pkgs.stdenv.mkDerivation {
          inherit name;
          src = checkSource;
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
          GAKODE_IMAGE_HELPER = imageHelperPath;
          GAKODE_WL_PASTE = wlPastePath;
          GAKODE_LAZYGIT = lazygitPath;
          buildPhase = ''
            export HOME=$TMPDIR
            ${command}
          '';
          installPhase = "touch $out";
        };
    in
    {
      _module.args = {
        inherit
          rustSource
          cargoCheck
          testPrograms
          imageHelperPath
          wlPastePath
          lazygitPath
          ;
      };

      checks.image-helper =
        pkgs.runCommand "gakode-image-helper-check"
          {
            nativeBuildInputs = [ pkgs.jq ];
          }
          ''
            set -euo pipefail
            helper="${imageHelperPath}"
            fixtures="$TMPDIR/fixtures"
            mkdir -p "$fixtures"

            ${imageFixtures} "$fixtures"

            run_helper() {
              "$helper" < "$fixtures/$1.json"
            }

            two_color_out=$(run_helper two-color)
            printf '%s' "$two_color_out" | jq -e '.width == 320 and .height == 1' >/dev/null
            printf '%s' "$two_color_out" | jq -e '(.rgb | length) == 960' >/dev/null
            printf '%s' "$two_color_out" | jq -e '.rgb[0:3] == [255,0,0]' >/dev/null
            printf '%s' "$two_color_out" | jq -e '.rgb[957:960] == [0,0,255]' >/dev/null

            if run_helper mime-mismatch >"$TMPDIR/mismatch.out" 2>"$TMPDIR/mismatch.err"; then
              echo "expected a declared/actual format mismatch to be rejected" >&2
              exit 1
            fi
            test ! -s "$TMPDIR/mismatch.out"

            if printf '{"media_type":"image/png","data":"not-base64!!"}' | "$helper" >"$TMPDIR/badb64.out" 2>"$TMPDIR/badb64.err"; then
              echo "expected invalid base64 to be rejected" >&2
              exit 1
            fi
            test ! -s "$TMPDIR/badb64.out"

            if run_helper too-wide >"$TMPDIR/toowide.out" 2>"$TMPDIR/toowide.err"; then
              echo "expected an over-wide image to be rejected" >&2
              exit 1
            fi
            test ! -s "$TMPDIR/toowide.out"

            # Same width and exactly at the pixel limit, so the rejection below
            # can only come from the pixel count.
            run_helper most-pixels | jq -e '.width == 320 and .height == 80' >/dev/null

            if run_helper too-many-pixels >"$TMPDIR/toomany.out" 2>"$TMPDIR/toomany.err"; then
              echo "expected an image with too many pixels to be rejected" >&2
              exit 1
            fi
            test ! -s "$TMPDIR/toomany.out"

            max_out=$(run_helper max-size)
            printf '%s' "$max_out" | jq -e '.width == 320 and .height == 240' >/dev/null
            printf '%s' "$max_out" | jq -e '(.rgb | length) == 230400' >/dev/null
            max_bytes=$(printf '%s' "$max_out" | wc -c)
            test "$max_bytes" -le 1048576

            test -x "${wlPastePath}"
            case "${wlPastePath}" in
              /nix/store/*) ;;
              *)
                echo "GAKODE_WL_PASTE must be an absolute nix store path" >&2
                exit 1
                ;;
            esac

            touch "$out"
          '';
    };
}
