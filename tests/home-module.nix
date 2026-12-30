{
  pkgs,
  lib ? pkgs.lib,
  self,
}:
let
  module = self.homeModules.default;

  mkBinStub =
    name: bins: mainProgram:
    pkgs.runCommand name (lib.optionalAttrs (mainProgram != null) { meta.mainProgram = mainProgram; }) (
      ''
        mkdir -p $out/bin
      ''
      + lib.concatMapStrings (b: ''
        printf '#!/bin/sh\nexit 0\n' > "$out/bin/${b}"
        chmod +x "$out/bin/${b}"
      '') bins
    );

  gakodeStub = mkBinStub "gakode-stub" [
    "gakode"
    "gakode-worker"
  ] "gakode";
  jailStub = mkBinStub "gakode-jail-stub" [
    "gakode-jail-launch"
    "gakode-jail-shell"
  ] null;
  nixMcpStub = mkBinStub "nix-mcp-stub" [ "nix-mcp" ] "nix-mcp";
  ghMcpStub = mkBinStub "gh-mcp-stub" [ "gh-mcp" ] "gh-mcp";
  gitMcpStub = mkBinStub "git-mcp-stub" [ "git-mcp" ] "git-mcp";
  agentBusStub = mkBinStub "agent-bus-stub" [ "agent-bus" ] "agent-bus";
  dockerMcpStub = mkBinStub "docker-mcp-stub" [ "docker-mcp" ] "docker-mcp";

  # `builtins.fromJSON` refuses strings that carry store-path context, and
  # the config.json text always embeds the worker/hooks/jail store paths.
  # Strip the context before parsing; nothing here needs it to re-trigger a
  # build.
  parseJsonText = text: builtins.fromJSON (builtins.unsafeDiscardStringContext text);

  # A minimal stand-in for the home-manager option surface the real module
  # reads from / writes to, so this module can be evaluated standalone.
  hmStub =
    { lib, ... }:
    {
      options = {
        assertions = lib.mkOption {
          type = lib.types.listOf lib.types.anything;
          default = [ ];
        };
        home = {
          username = lib.mkOption {
            type = lib.types.str;
            default = "test";
          };
          homeDirectory = lib.mkOption {
            type = lib.types.str;
            default = "/home/test";
          };
          persistence = lib.mkOption {
            type = lib.types.attrsOf lib.types.anything;
            default = { };
          };
          packages = lib.mkOption {
            type = lib.types.listOf lib.types.anything;
            default = [ ];
          };
        };
        xdg = {
          cacheHome = lib.mkOption {
            type = lib.types.str;
            default = "/home/test/.cache";
          };
          configFile = lib.mkOption {
            type = lib.types.attrsOf lib.types.anything;
            default = { };
          };
        };
        systemd.user = lib.mkOption {
          type = lib.types.attrsOf lib.types.anything;
          default = { };
        };
      };
    };

  baseManaged = {
    enable = true;
    package = gakodeStub;
    nixMcp = {
      enable = true;
      roots = [ "/tmp/gakode-hm-test-root" ];
      package = nixMcpStub;
    };
    ghMcp = {
      enable = true;
      owners = [ "gako358" ];
      package = ghMcpStub;
    };
    agentBus.package = agentBusStub;
  };

  mkEval =
    overrides:
    lib.evalModules {
      specialArgs = { inherit pkgs; };
      modules = [
        hmStub
        module
        { programs.gakode = overrides; }
      ];
    };

  onEval = mkEval (
    lib.recursiveUpdate baseManaged {
      jail.package = jailStub;
      gitMcp.package = gitMcpStub;
    }
  );
  offEval = mkEval (lib.recursiveUpdate baseManaged { jail.enable = false; });
  dockerOnEval = mkEval (
    lib.recursiveUpdate baseManaged {
      jail.package = jailStub;
      gitMcp.package = gitMcpStub;
      dockerMcp = {
        enable = true;
        package = dockerMcpStub;
      };
    }
  );
  dockerJailOffEval = mkEval (
    lib.recursiveUpdate baseManaged {
      jail.enable = false;
      dockerMcp.enable = true;
    }
  );
  missingOwnersEval = mkEval (lib.recursiveUpdate baseManaged { ghMcp.owners = [ ]; });
  defaultsEval = mkEval (lib.recursiveUpdate baseManaged { ghMcp.enable = false; });
  notesDisabledEval = mkEval (
    lib.recursiveUpdate baseManaged {
      notes = {
        enable = false;
        directory = "/tmp/custom-notes";
      };
      mugge.enable = false;
    }
  );
  relativeNotesDirEval = mkEval (lib.recursiveUpdate baseManaged { notes.directory = "notes"; });

  onConfig = parseJsonText onEval.config.xdg.configFile."gakode/config.json".text;
  offConfig = parseJsonText offEval.config.xdg.configFile."gakode/config.json".text;
  notesDisabledConfig =
    parseJsonText
      notesDisabledEval.config.xdg.configFile."gakode/config.json".text;

  artifactsCheck =
    pkgs.runCommand "gakode-hm-module-test"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.coreutils
        ];
        # Carries the store-path context of every file it embeds (the
        # worker, the jail launcher, its launcher config, ...), so Nix
        # builds them all as inputs of this derivation.
        CONFIG_JSON_TEXT = onEval.config.xdg.configFile."gakode/config.json".text;
      }
      ''
        set -euo pipefail

        printf '%s' "$CONFIG_JSON_TEXT" > config.json
        JAIL_LAUNCHER=$(jq -r '.jail.launcher' config.json)
        WORKER=$(jq -r '.worker' config.json)
        test -f "$JAIL_LAUNCHER"

        launcher_config=$(sed -n 's/.*--config \([^ ]*\) .*/\1/p' "$JAIL_LAUNCHER")
        test -n "$launcher_config"
        test -f "$launcher_config"

        jq -e '.schemaVersion == 1' "$launcher_config" >/dev/null
        worker_config=$(jq -r '.workerConfig' "$launcher_config")
        test -f "$worker_config"
        jq -e '.mcpServers | has("nix") and has("gh") and has("bus") and has("git") and has("docker")' "$worker_config" >/dev/null
        jq -e '.shell[1] == "-c"' "$worker_config" >/dev/null
        jq -e '.shell[0] | endswith("/bin/gakode-jail-shell")' "$worker_config" >/dev/null

        jq -e '.mcp.nix.roots == ["/tmp/gakode-hm-test-root"]' "$launcher_config" >/dev/null
        jq -e '.mcp.gh != null' "$launcher_config" >/dev/null
        jq -e '.mcp.bus != null' "$launcher_config" >/dev/null
        jq -e '.mcp.git != null' "$launcher_config" >/dev/null
        jq -e '.mcp.docker == null' "$launcher_config" >/dev/null

        test -x "$WORKER"

        touch $out
      '';
in
assert lib.all (a: a.assertion) offEval.config.assertions;
assert lib.all (a: a.assertion) onEval.config.assertions;
assert lib.all (a: a.assertion) dockerOnEval.config.assertions;
assert lib.all (a: a.assertion) defaultsEval.config.assertions;
assert !(lib.all (a: a.assertion) dockerJailOffEval.config.assertions);
assert lib.any (
  a: !a.assertion && lib.hasInfix "dockerMcp.enable" a.message
) dockerJailOffEval.config.assertions;

# the missing owner list is rejected with an assertion.
assert !(lib.all (a: a.assertion) missingOwnersEval.config.assertions);
assert lib.any (
  a: !a.assertion && lib.hasInfix "ghMcp.owners" a.message
) missingOwnersEval.config.assertions;

# gitMcp and its owners default from ghMcp.
assert defaultsEval.config.programs.gakode.gitMcp.enable == false;
assert onEval.config.programs.gakode.gitMcp.owners == onEval.config.programs.gakode.ghMcp.owners;

# unit settings: keep-old, mixed kill, 90s stop, continue on OOM.
assert onEval.config.systemd.user.services.gakode.Unit.X-SwitchMethod == "keep-old";
assert onEval.config.systemd.user.services.gakode.Service.KillMode == "mixed";
assert onEval.config.systemd.user.services.gakode.Service.TimeoutStopSec == 90;
assert onEval.config.systemd.user.services.gakode.Service.OOMPolicy == "continue";

# profiles: the three built-in profiles with the right provider prefixes.
assert onConfig.defaultProfile == "github";
assert
  onConfig.profiles.github.agents.lead == {
    model = "github-copilot/gpt-6.3-astra";
    variant = "high";
  };
assert onConfig.profiles.github.default.model == "github-copilot/gemini-4-neon";
assert
  onConfig.profiles.private.agents.lead == {
    model = "claude/claude-opus-5-6";
    variant = "high";
  };
assert onConfig.profiles.private-api.default.model == "anthropic/claude-haiku-4-5-20251001";
assert onConfig.profiles.github.agents.implementor == { model = "github-copilot/gpt-5.3-codex"; };

# allow and deny rules.
assert
  onConfig.approval.deny.gakode__shell_command.argsMatchers.command == [ ".*\\bnix\\b.*--expr\\b.*" ];
assert onConfig.approval.allow ? nix__cargo;
assert onConfig.approval.allow ? nix__flake_check;
assert onConfig.approval.allow ? gh__pr_view;
assert onConfig.approval.allow ? git__fetch;
assert !(offConfig.approval.allow ? git__fetch);

# hooks: jail-path-guard only when jailed, MCP approval hooks only when managed.
assert onConfig.hooks ? jail-path-guard;
assert onConfig.hooks.jail-path-guard.when == "jailed";
assert !(offConfig.hooks ? jail-path-guard);
assert onConfig.hooks ? pr-review-approval;
assert onConfig.hooks ? gh-stack-approval;
assert onConfig.hooks ? version-git-mcp-approval;
assert !(offConfig.hooks ? version-git-mcp-approval);
assert onConfig.hooks ? lead-workflow-record;
assert onConfig.hooks ? lead-workflow-verify;
assert onConfig.hooks ? version-git-approval;

# the home-manager module never touches ~/.config/eca or ~/.cache/eca.
assert !(lib.hasAttrByPath [ "eca" ] onEval.config.xdg.configFile);
assert lib.elem ".cache/gakode-jail" onEval.config.home.persistence."/persist/".directories;
assert lib.elem ".cache/nix-mcp" onEval.config.home.persistence."/persist/".directories;

# notes/mugge defaults and overrides.
assert onConfig.notes.enable == true;
assert onConfig.notes.directory == "/home/test/Documents/notes";
assert onConfig.mugge.enable == true;
assert notesDisabledConfig.notes.enable == false;
assert notesDisabledConfig.notes.directory == "/tmp/custom-notes";
assert notesDisabledConfig.mugge.enable == false;

# relative notes directories are rejected while notes are enabled.
assert !(lib.all (a: a.assertion) relativeNotesDirEval.config.assertions);
assert lib.any (
  a: !a.assertion && lib.hasInfix "notes.directory" a.message
) relativeNotesDirEval.config.assertions;

# jail on/off only changes the jail block and its hooks; agentsDirs/skillsDirs/commandsDirs stay.
assert onConfig.agentsDirs == offConfig.agentsDirs;
assert onConfig.skillsDirs == offConfig.skillsDirs;
assert onConfig.commandsDirs == [ ];
assert onConfig.jail.enable == true && onConfig.jail.launcher != null;
assert offConfig.jail.enable == false && offConfig.jail.launcher == null;

artifactsCheck
