{ self, ... }:
{
  perSystem =
    {
      config,
      pkgs,
      lib,
      system,
      ...
    }:
    {
      checks = {
        nix-mcp = pkgs.callPackage ../integrations/nix-mcp/check.nix { nix-mcp = config.packages.nix-mcp; };
        gh-mcp = pkgs.callPackage ../integrations/gh-mcp/check.nix { gh-mcp = config.packages.gh-mcp; };
        git-mcp = pkgs.callPackage ../integrations/git-mcp/check.nix { git-mcp = config.packages.git-mcp; };
        docker-mcp = pkgs.callPackage ../integrations/docker-mcp/check.nix {
          docker-mcp = config.packages.docker-mcp;
        };
        agent-bus = pkgs.callPackage ../integrations/agent-bus/check.nix {
          agent-bus = config.packages.agent-bus;
        };
        hooks = import ../integrations/hooks-check.nix {
          inherit pkgs;
          hooks = import ../integrations/hooks.nix { inherit pkgs; };
        };
        home-module = import ../tests/home-module.nix { inherit pkgs lib self; };
        package = config.packages.gakode;
      }
      // lib.optionalAttrs (system == "x86_64-linux") {
        docker-mcp-vm = pkgs.callPackage ../integrations/docker-mcp/vm-check.nix {
          docker-mcp = config.packages.docker-mcp;
        };
        jail = pkgs.callPackage ../integrations/jail/check.nix {
          gakode-jail = config.packages.gakode-jail;
          agent-bus = config.packages.agent-bus;
        };
      };
    };
}
