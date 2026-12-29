{ inputs, ... }:
{
  perSystem =
    { system, ... }:
    {
      checks.pre-commit = inputs.pre-commit-hooks-nix.lib.${system}.run {
        src = ../.;
        excludes = [ "^integrations/" ];
        hooks = {
          statix = {
            enable = true;
            settings.ignore = [
              "/integrations"
              "/reference"
            ];
          };
          deadnix.enable = true;
          nil.enable = true;
          nixfmt.enable = true;
          actionlint.enable = true;
        };
      };
    };
}
