{ config, lib, pkgs, ... }:
let
  cfg = config.services.gakode-docker-proxy;
in
{
  options.services.gakode-docker-proxy = {
    enable = lib.mkEnableOption "the gakode-docker-proxy system Docker filtering proxy";
    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ./default.nix { };
      defaultText = lib.literalExpression "pkgs.callPackage ./default.nix { }";
      description = "The docker-mcp package providing the gakode-docker-proxy CLI.";
    };
    users = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Users granted membership in the gakode-docker group, allowing access to the proxy socket.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = config.virtualisation.docker.enable;
        message = "services.gakode-docker-proxy requires virtualisation.docker.enable";
      }
    ];

    users.groups.gakode-docker.members = cfg.users;
    users.users.gakode-docker-proxy = {
      isSystemUser = true;
      group = "gakode-docker";
    };

    environment.etc."gakode-docker-proxy/config.json".text = builtins.toJSON {
      schemaVersion = 1;
      role = "system";
      labelKey = "gakode-jail.managed";
      labelValue = "1";
      upstream = "/run/docker.sock";
      listen = "/run/gakode-docker-proxy/docker.sock";
      socketMode = "0660";
      allowHostNetwork = true;
    };

    systemd.services.gakode-docker-proxy = {
      wantedBy = [ "multi-user.target" ];
      after = [ "docker.service" "docker.socket" ];
      wants = [ "docker.socket" ];
      serviceConfig = {
        ExecStart = "${lib.getExe cfg.package} proxy --config /etc/gakode-docker-proxy/config.json";
        User = "gakode-docker-proxy";
        Group = "gakode-docker";
        SupplementaryGroups = [ "docker" ];
        RuntimeDirectory = "gakode-docker-proxy";
        RuntimeDirectoryMode = "0750";
        UMask = "0007";
        NoNewPrivileges = true;
        CapabilityBoundingSet = "";
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        PrivateDevices = true;
        PrivateNetwork = true;
        RestrictAddressFamilies = [ "AF_UNIX" ];
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectKernelLogs = true;
        ProtectControlGroups = true;
        RestrictNamespaces = true;
        LockPersonality = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        SystemCallArchitectures = "native";
        Restart = "on-failure";
      };
    };
  };
}
