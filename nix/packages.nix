_: {
  perSystem =
    {
      pkgs,
      lib,
      rustSource,
      ...
    }:
    let
      gakode = pkgs.rustPlatform.buildRustPackage {
        pname = "gakode";
        version = "0.1.0";
        src = rustSource;
        cargoLock.lockFile = ../Cargo.lock;
        # Only the gakode (client/daemon CLI) and gakode-worker programs ship;
        # gakode-worker's fake_mcp_server and gakode-claude's fake-claude are
        # test fixtures, not part of the package.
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
        meta = {
          description = "Terminal client, daemon and worker for agentic coding sessions";
          license = lib.licenses.mit;
          mainProgram = "gakode";
        };
      };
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
    };
}
