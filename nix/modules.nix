{ self, ... }:
{
  flake = {
    homeModules.default = import ../modules/home-manager.nix { inherit self; };
    nixosModules.docker-proxy = import ../integrations/docker-mcp/nixos-module.nix;
  };
}
