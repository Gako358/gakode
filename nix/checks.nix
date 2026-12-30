_: {
  perSystem =
    { cargoCheck, testPrograms, ... }:
    {
      checks = {
        tests = cargoCheck {
          name = "gakode-tests";
          command = ''
            export TMPDIR=/tmp
            mkdir -p "$TMPDIR"
            cargo build --workspace --locked --offline
            cargo test --workspace --locked --offline --no-fail-fast
          '';
          extraInputs = testPrograms;
        };
        clippy = cargoCheck {
          name = "gakode-clippy";
          command = "cargo clippy --workspace --all-targets --locked --offline -- -D warnings";
        };
        fmt = cargoCheck {
          name = "gakode-fmt";
          command = "cargo fmt --all --check";
        };
      };
    };
}
