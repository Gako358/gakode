{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.gakode;
  system = pkgs.stdenv.hostPlatform.system;

  hooksPkg = import ../integrations/hooks.nix { inherit pkgs; };

  nixMcpManaged = cfg.nixMcp.enable;
  ghMcpManaged = cfg.ghMcp.enable;
  busManaged = cfg.agentBus.enable;
  gitMcpManaged = cfg.jail.enable && cfg.gitMcp.enable;
  dockerMcpManaged = cfg.jail.enable && cfg.dockerMcp.enable;

  nixMcpRootsFile = pkgs.writeText "gakode-nix-mcp-config.json" (
    builtins.toJSON (
      {
        inherit (cfg.nixMcp) roots;
        cwdRoot = true;
      }
      // lib.optionalAttrs (cfg.nixMcp.rootParents != [ ]) { rootParents = cfg.nixMcp.rootParents; }
      // lib.optionalAttrs (cfg.nixMcp.maxConcurrentJobs != null) {
        maxConcurrentJobs = cfg.nixMcp.maxConcurrentJobs;
      }
      // lib.optionalAttrs (cfg.nixMcp.slice != null) { slice = "gakode-nix-mcp.slice"; }
    )
  );

  ghOwnersFile = pkgs.writeText "gakode-gh-mcp-owners.json" (
    builtins.toJSON {
      inherit (cfg.ghMcp) owners;
      ownersFromCwd = true;
    }
  );

  mcpUnjailed =
    lib.optionalAttrs nixMcpManaged {
      nix = {
        command = [
          (lib.getExe cfg.nixMcp.package)
          "--config"
          "${nixMcpRootsFile}"
        ];
        env = { };
      };
    }
    // lib.optionalAttrs ghMcpManaged {
      gh = {
        command = [
          (lib.getExe cfg.ghMcp.package)
          "--config"
          "${ghOwnersFile}"
        ];
        env = { };
      };
    }
    // lib.optionalAttrs busManaged {
      bus = {
        command = [ (lib.getExe cfg.agentBus.package) ];
        env = { };
      };
    };

  baseHooks = {
    lead-workflow-record = {
      type = "postToolCall";
      matcher = "gakode__spawn_agent";
      command = [ (lib.getExe hooksPkg.record) ];
      timeoutMs = 10000;
      failClosed = false;
      when = "always";
    };
    lead-workflow-verify = {
      type = "postRequest";
      command = [ (lib.getExe hooksPkg.verify) ];
      timeoutMs = 10000;
      failClosed = false;
      when = "always";
    };
    version-git-approval = {
      type = "preToolCall";
      matcher = "gakode__git|gakode__shell_command";
      command = [ (lib.getExe hooksPkg.gitApproval) ];
      timeoutMs = 10000;
      failClosed = false;
      when = "always";
    };
  }
  // lib.optionalAttrs cfg.jail.enable {
    jail-path-guard = {
      type = "preToolCall";
      matcher = "gakode__(read_file|write_file|edit_file)";
      command = [ (lib.getExe hooksPkg.jailPathGuard) ];
      timeoutMs = 10000;
      failClosed = true;
      when = "jailed";
    };
  }
  // lib.optionalAttrs ghMcpManaged {
    pr-review-approval = {
      type = "preToolCall";
      matcher = "gh__pr_review";
      command = [ (lib.getExe hooksPkg.prReviewApproval) ];
      timeoutMs = 10000;
      failClosed = false;
      when = "always";
    };
    gh-stack-approval = {
      type = "preToolCall";
      matcher = "gh__(pr_create|stack_link)";
      command = [ (lib.getExe hooksPkg.ghStackApproval) ];
      timeoutMs = 10000;
      failClosed = false;
      when = "always";
    };
  }
  // lib.optionalAttrs gitMcpManaged {
    version-git-mcp-approval = {
      type = "preToolCall";
      matcher = "git__(push|commit|switch)";
      command = [ (lib.getExe hooksPkg.gitMcpApproval) ];
      timeoutMs = 10000;
      failClosed = false;
      when = "always";
    };
  }
  // lib.optionalAttrs (cfg.reviewStandardsFile != null) {
    review-standards-approval = {
      type = "preToolCall";
      matcher = "gakode__edit_file";
      command = [ (lib.getExe (hooksPkg.reviewStandardsApproval cfg.reviewStandardsFile)) ];
      timeoutMs = 10000;
      failClosed = false;
      when = "always";
    };
  };

  baseApprovalAllow = {
    nix__cargo = { };
  }
  // lib.optionalAttrs nixMcpManaged {
    nix__flake_metadata = { };
    nix__flake_show = { };
    nix__flake_check = { };
    nix__eval = { };
    nix__build = { };
    nix__develop = { };
    nix__run = { };
    nix__sbt = { };
    nix__cabal = { };
    nix__npm = { };
    nix__cargo = { };
    nix__maven = { };
    nix__sql = { };
    nix__python = { };
    nix__make = { };
    nix__gradle = { };
    nix__emacs = { };
  }
  // lib.optionalAttrs ghMcpManaged {
    gh__issue_list = { };
    gh__issue_view = { };
    gh__label_list = { };
    gh__milestone_list = { };
    gh__issue_type_list = { };
    gh__project_list = { };
    gh__project_view = { };
    gh__project_field_list = { };
    gh__project_item_list = { };
    gh__pr_list = { };
    gh__pr_inbox = { };
    gh__pr_view = { };
    gh__pr_diff = { };
    gh__pr_compare = { };
    gh__pr_checks = { };
    gh__pr_threads = { };
    gh__run_view = { };
    gh__job_log = { };
    gh__pr_wait = { };
    gh__repo_tree = { };
    gh__repo_file = { };
    gh__code_search = { };
    gh__branch_rules = { };
    gh__pr_template = { };
  }
  // lib.optionalAttrs busManaged {
    bus__post = { };
    bus__read = { };
  }
  // lib.optionalAttrs gitMcpManaged { git__fetch = { }; }
  // lib.optionalAttrs dockerMcpManaged {
    docker__ps = { };
    docker__logs = { };
    docker__rm = { };
  };

  defaultProviders = {
    "github-copilot" = {
      kind = "copilot";
    };
    anthropic = {
      kind = "anthropic";
      baseUrl = "https://api.anthropic.com";
      apiKeyFile = null;
    };
    claude = {
      kind = "claude-code";
      program = "claude";
    };
  };

  mkHigh = model: {
    inherit model;
    variant = "high";
  };
  mkPlain = model: { inherit model; };

  githubAgentModels = {
    lead = mkHigh "gpt-6.3-astra";
    designer = mkHigh "gpt-6.3-astra";
    debug = mkHigh "gpt-6.3-astra";
    version = mkHigh "gpt-6.3-astra";
    prreview = mkHigh "gpt-6.3-astra";
    watcher = mkHigh "gpt-6.3-astra";
    solo = mkPlain "gpt-6.3-astra";
    remediator = mkHigh "gpt-6.3-astra";
    architect = mkHigh "claude-opus-5.5";
    refactorer = mkPlain "claude-opus-5.5";
    reviewer = mkPlain "gpt-6.3-astra";
    implementor = mkPlain "gpt-5.3-codex";
    security = mkPlain "claude-sonnet-5";
  };
  claudeAgentModels = {
    lead = mkHigh "claude-opus-5-6";
    designer = mkHigh "claude-opus-5-6";
    debug = mkHigh "claude-opus-5-6";
    version = mkHigh "claude-opus-5-6";
    prreview = mkHigh "claude-opus-5-6";
    watcher = mkHigh "claude-opus-5-6";
    solo = mkPlain "claude-opus-5-6";
    remediator = mkHigh "claude-opus-5-6";
    architect = mkHigh "claude-opus-5-6";
    refactorer = mkPlain "claude-opus-5-6";
    reviewer = mkPlain "claude-opus-5-6";
    implementor = mkPlain "claude-sonnet-5";
    security = mkPlain "claude-sonnet-5";
  };

  mkProfile = provider: agentModels: defaultModel: {
    default.model = "${provider}/${defaultModel}";
    agents = lib.mapAttrs (_: choice: choice // { model = "${provider}/${choice.model}"; }) agentModels;
    extraModels = [ ];
  };

  defaultProfiles = {
    github = mkProfile "github-copilot" githubAgentModels "gemini-4-neon";
    private = mkProfile "claude" claudeAgentModels "claude-haiku-4-5-20251001";
    private-api = mkProfile "anthropic" claudeAgentModels "claude-haiku-4-5-20251001";
  };

  defaultSettings = {
    defaultAgent = "lead";
    approval = {
      byDefault = "ask";
      deny = {
        gakode__shell_command.argsMatchers.command = [ ".*\\bnix\\b.*--expr\\b.*" ];
      };
      ask = { };
      allow = baseApprovalAllow;
    };
    hooks = baseHooks;
    notifications = {
      approval = true;
      question = true;
      finished = true;
      failed = true;
      minTurnSeconds = 20;
    };
    keys.terminalLeader = "C-SPC";
    limits = {
      maxParallelAgents = 64;
      toolOutputBytes = 50000;
    };
  };

  effectiveSettings = lib.recursiveUpdate cfg.settings {
    mcp = mcpUnjailed;
  };

  finalPackage =
    if cfg.claude.package == null then
      cfg.package
    else
      cfg.package.overrideAttrs (_: {
        GAKODE_BUNDLED_CLAUDE = lib.getExe' cfg.claude.package "claude";
      });

  wrappedWorker =
    pkgs.runCommand "gakode-worker-wrapped"
      {
        nativeBuildInputs = [ pkgs.makeWrapper ];
      }
      ''
        mkdir -p $out/bin
        makeWrapper ${finalPackage}/bin/gakode-worker $out/bin/gakode-worker \
          --suffix PATH : ${
            lib.makeBinPath [
              pkgs.bash
              pkgs.coreutils
              pkgs.git
              pkgs.jq
              pkgs.ripgrep
            ]
          }
      '';

  agentsFileJailed =
    if dockerMcpManaged then
      pkgs.writeText "gakode-AGENTS-jail.md" (
        builtins.readFile ../assets/AGENTS-jail.md + builtins.readFile ../assets/AGENTS-jail-docker.md
      )
    else
      ../assets/AGENTS-jail.md;

  workerConfigTemplate = pkgs.writeText "gakode-worker-config.json" (
    builtins.toJSON {
      schemaVersion = 1;
      shell = [
        "${cfg.jail.package}/bin/gakode-jail-shell"
        "-c"
      ];
      mcpServers = {
        nix = { };
        gh = { };
        bus = { };
        git = { };
        docker = { };
      };
    }
  );

  dockerMcpExe = lib.getExe cfg.dockerMcp.package;

  jailLauncherConfig = {
    schemaVersion = 1;
    workerConfig = "${workerConfigTemplate}";
    nix = "${pkgs.nix}/bin/nix";
    inherit (cfg.jail) cacheDir;
    inherit (cfg) reviewStandardsFile;
    mcp = {
      nix =
        if nixMcpManaged then
          {
            command = [ (lib.getExe cfg.nixMcp.package) ];
            slice = if cfg.nixMcp.slice != null then "gakode-nix-mcp.slice" else null;
            inherit (cfg.nixMcp) maxConcurrentJobs;
          }
        else
          null;
      gh =
        if ghMcpManaged then
          {
            command = [ (lib.getExe cfg.ghMcp.package) ];
            inherit (cfg.ghMcp) owners;
          }
        else
          null;
      bus = if busManaged then { command = [ (lib.getExe cfg.agentBus.package) ]; } else null;
      git =
        if gitMcpManaged then
          {
            command = [ (lib.getExe cfg.gitMcp.package) ];
            inherit (cfg.gitMcp) owners;
          }
        else
          null;
      docker =
        if dockerMcpManaged then
          {
            command = [
              dockerMcpExe
              "mcp"
            ];
            proxyCommand = [
              dockerMcpExe
              "proxy"
            ];
            cleanupCommand = [
              dockerMcpExe
              "cleanup"
            ];
            inherit (cfg.dockerMcp) upstream allowHostNetwork;
          }
        else
          null;
    };
  };

  jailConfigJson = pkgs.writeText "gakode-jail-launch-config.json" (
    builtins.toJSON jailLauncherConfig
  );

  jailLauncher = pkgs.writeShellScript "gakode-jail-launch" ''
    exec ${cfg.jail.package}/bin/gakode-jail-launch --config ${jailConfigJson} "$@"
  '';

  color =
    description:
    lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "#[0-9a-fA-F]{6}");
      default = null;
      inherit description;
    };

  # An older running daemon (systemd's keep-old switch) rejects an unknown
  # `theme` key, so it is written only when at least one colour is set.
  themeColors = lib.filterAttrs (_: v: v != null) cfg.theme;

  finalConfig =
    effectiveSettings
    // {
      schemaVersion = 1;
      agentsFile = "${../assets/AGENTS.md}";
      agentsFileJailed = "${agentsFileJailed}";
      agentsFileUnjailed = "${../assets/AGENTS-unjailed.md}";
      agentsDirs = [ "${../assets/agents}" ] ++ cfg.extraAgentsDirs;
      skillsDirs = [ "${../assets/skills}" ] ++ cfg.extraSkillsDirs;
      commandsDirs = cfg.extraCommandsDirs;
      worker = "${wrappedWorker}/bin/gakode-worker";
      jail = {
        launcher = if cfg.jail.enable then "${jailLauncher}" else null;
        inherit (cfg.jail) enable;
      };
      providers = defaultProviders;
      models = { };
      notes = {
        inherit (cfg.notes) enable directory;
      };
      mugge = {
        inherit (cfg.mugge) enable;
      };
      inherit (cfg)
        defaultProfile
        reviewStandardsFile
        profiles
        projects
        ;
    }
    // lib.optionalAttrs (themeColors != { }) { theme = themeColors; };
in
{
  options.programs.gakode = {
    enable = lib.mkEnableOption "gakode (daemon, worker and terminal client)";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${system}.gakode;
      defaultText = lib.literalExpression "self.packages.<system>.gakode";
      description = "The gakode package, providing the `gakode` CLI/daemon and `gakode-worker` binaries. It is rebuilt with Claude Code bundled when `claude.package` is set.";
    };

    claude.package = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = pkgs.claude-code;
      defaultText = lib.literalExpression "pkgs.claude-code";
      description = ''
        Claude package whose `bin/claude` is compiled in as the program for
        the `claude` provider, `gakode login claude` and `gakode doctor`.
        The package is also added to `home.packages`. The default is unfree,
        so it needs `allowUnfree` or a matching `allowUnfreePredicate`;
        otherwise set this to `null`. This is applied to `package` via
        `overrideAttrs` setting `GAKODE_BUNDLED_CLAUDE`, so an explicitly set
        `package` is rebuilt the same way and must honour that variable at
        build time like the flake's `gakode`. `null` leaves `package`
        unchanged and `claude` is looked up on `PATH`.
      '';
    };

    settings = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = defaultSettings;
      description = ''
        Attribute set recursively overlaid on the MCP-managed settings and
        written to `config.json`'s approval, hooks, notifications, keys and
        limits. Override to extend or replace the defaults.
      '';
    };

    profiles = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = defaultProfiles;
      description = "The `profiles` map of `config.json`: per-profile default and per-agent model choices.";
    };

    defaultProfile = lib.mkOption {
      type = lib.types.str;
      default = "github";
      description = "The profile new chats start with.";
    };

    notes = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Whether notes and planning commands are enabled.";
      };
      directory = lib.mkOption {
        type = lib.types.str;
        default = "${config.home.homeDirectory}/Documents/notes";
        defaultText = lib.literalExpression ''"''${config.home.homeDirectory}/Documents/notes"'';
        description = "Absolute notes directory used by capture, day and week planning commands.";
      };
    };

    mugge = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Whether mugge chat commands are enabled.";
      };
    };

    theme = lib.mapAttrs (_: color) {
      background = "Main background colour, painted only when set (also terminal panes, floats and the enlarged image).";
      backgroundAlt = "Background of the top and bottom bars, pickers, dialogs, terminal scrollback and the completion list.";
      line = "Background of the selected row in most lists, including the completion list, and of the input row in prompts.";
      gray = "Colour of unfocused borders and background of selected chat text.";
      muted = "Colour of secondary and dimmed text, such as help lines and tool output.";
      foreground = "Main text colour.";
      white = "Colour of your own chat messages, titles and selected items.";
      cyan = "Base cyan accent colour.";
      blue = "Base blue accent colour.";
      lightBlue = "Base light blue accent colour.";
      red = "Base red accent colour.";
      coral = "Base coral accent colour.";
      yellow = "Base yellow accent colour.";
      green = "Base green accent colour.";
      purple = "Base purple accent colour.";
      diffAddedBackground = "Background of added lines in a diff.";
      diffRemovedBackground = "Background of removed lines in a diff.";
      keyword = "Colour of keywords in code blocks and diffs.";
      string = "Colour of string literals in code blocks and diffs.";
      comment = "Colour of comments in code blocks and diffs.";
      number = "Colour of numeric literals in code blocks and diffs.";
      constant = "Colour of named constants in code blocks and diffs.";
      function = "Colour of function and macro names in code blocks and diffs.";
      type = "Colour of type names in code blocks and diffs.";
      operator = "Colour of operators in code blocks and diffs.";
      escape = "Colour of escape sequences in code blocks and diffs.";
      regexp = "Colour of regular expression literals in code blocks and diffs.";
      tag = "Colour of markup tags in code blocks and diffs.";
      attribute = "Colour of markup and tag attributes in code blocks and diffs.";
      annotation = "Colour of decorators and annotations in code blocks and diffs.";
      heading = "Colour of headings in chat prose.";
      strong = "Colour of bold text in chat prose.";
      emphasis = "Colour of italic text in chat prose.";
      link = "Colour of links in chat prose.";
      inlineCode = "Colour of inline code in chat prose.";
      quote = "Colour of block quotes in chat prose.";
      listMarker = "Colour of list markers in chat prose.";
      quotedString = "Colour of \"quoted strings\" in chat prose.";
      path = "Colour of file paths in chat prose.";
      proseNumber = "Colour of numbers in chat prose.";
      command = "Colour of built-in /commands in chat prose.";
    };

    extraAgentsDirs = lib.mkOption {
      type = lib.types.listOf lib.types.path;
      default = [ ];
      description = "Extra directories of `*.md` agent definitions, appended after the bundled one.";
    };

    extraSkillsDirs = lib.mkOption {
      type = lib.types.listOf lib.types.path;
      default = [ ];
      description = "Extra skill directories, appended after the bundled one.";
    };

    extraCommandsDirs = lib.mkOption {
      type = lib.types.listOf lib.types.path;
      default = [ ];
      description = "Directories of `*.md` custom slash-command prompts.";
    };

    reviewStandardsFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Absolute path to the writable checkout of the `review-standards`
        skill. When set, the `prreview` agent's edits to that one file are
        auto-approved.
      '';
    };

    projects = lib.mkOption {
      type = lib.types.attrsOf lib.types.anything;
      default = {
        discover = [ ];
        settings = { };
      };
      description = "The `projects` map of `config.json`.";
    };

    persistence = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Whether to register impermanence persistence directories used by the
        jail and the Nix MCP server. Only takes effect when the impermanence
        home-manager module is also imported by the consumer.
      '';
    };

    jail = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Whether every project runs through the per-project bubblewrap jail.";
      };
      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.callPackage ../integrations/jail { };
        defaultText = lib.literalExpression "pkgs.callPackage ../integrations/jail { }";
        description = "The jail launcher, inner shell and Landlock scope helper package.";
      };
      cacheDir = lib.mkOption {
        type = lib.types.str;
        default = "${config.xdg.cacheHome}/gakode-jail";
        defaultText = lib.literalExpression ''"''${config.xdg.cacheHome}/gakode-jail"'';
        description = "Absolute directory holding per-project jailed gakode state.";
      };
    };

    nixMcp = {
      enable = lib.mkEnableOption "the Nix MCP server";
      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.callPackage ../integrations/nix-mcp { };
        defaultText = lib.literalExpression "pkgs.callPackage ../integrations/nix-mcp { }";
        description = "The Nix MCP server package.";
      };
      roots = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = ''
          Extra absolute canonical flake roots exposed to the Nix MCP server
          for unjailed sessions, in addition to the project that opened it.
          Jailed sessions get their own project automatically and ignore
          this option.
        '';
      };
      rootParents = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = ''
          Extra absolute canonical directories whose descendant flake
          directories are also exposed to the Nix MCP server for unjailed
          sessions. Jailed sessions ignore this option.
        '';
      };
      maxConcurrentJobs = lib.mkOption {
        type = lib.types.nullOr (lib.types.ints.between 1 64);
        default = 1;
        description = "How many heavy Nix MCP jobs may run at once across all gakode sessions. `null` removes the limit.";
      };
      slice = lib.mkOption {
        type = lib.types.nullOr (
          lib.types.attrsOf (
            lib.types.oneOf [
              lib.types.str
              lib.types.int
              lib.types.bool
            ]
          )
        );
        default = {
          CPUWeight = 20;
          MemoryHigh = "6G";
          MemoryMax = "10G";
        };
        description = ''
          systemd `[Slice]` settings for the user unit `gakode-nix-mcp.slice`.
          `null` runs commands without a slice.
        '';
      };
    };

    ghMcp = {
      enable = lib.mkEnableOption "the GitHub MCP server for issues, sub-issues, Projects and pull requests";
      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.callPackage ../integrations/gh-mcp { };
        defaultText = lib.literalExpression "pkgs.callPackage ../integrations/gh-mcp { }";
        description = "The GitHub MCP server package.";
      };
      owners = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = ''
          Extra GitHub users or organizations, beyond the owners of the
          opened project's github.com remotes, whose repositories and
          Projects the GitHub MCP server may access.
        '';
      };
    };

    gitMcp = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = cfg.ghMcp.enable;
        defaultText = lib.literalExpression "cfg.ghMcp.enable";
        description = "Whether to run the jailed git MCP server. Only takes effect when the jail is enabled.";
      };
      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.callPackage ../integrations/git-mcp { };
        defaultText = lib.literalExpression "pkgs.callPackage ../integrations/git-mcp { }";
        description = "The git MCP server package.";
      };
      owners = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = cfg.ghMcp.owners;
        defaultText = lib.literalExpression "cfg.ghMcp.owners";
        description = ''
          Extra GitHub users or organizations, beyond the owners of the
          opened project's github.com remotes, whose remotes the git MCP
          server may fetch from and push to.
        '';
      };
    };

    agentBus = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Whether to run the agent-bus MCP server, an in-memory message bus for concurrently running subagents.";
      };
      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.callPackage ../integrations/agent-bus { };
        defaultText = lib.literalExpression "pkgs.callPackage ../integrations/agent-bus { }";
        description = "The agent-bus MCP server package.";
      };
    };

    dockerMcp = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether to run the jailed Docker MCP server. Requires the jail to be enabled.";
      };
      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.callPackage ../integrations/docker-mcp { };
        defaultText = lib.literalExpression "pkgs.callPackage ../integrations/docker-mcp { }";
        description = "The docker-mcp proxy and MCP server package.";
      };
      upstream = lib.mkOption {
        type = lib.types.str;
        default = "/run/gakode-docker-proxy/docker.sock";
        description = "Absolute path of the system gakode-docker-proxy socket the session proxy forwards to.";
      };
      allowHostNetwork = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Whether containers created through the Docker MCP server may use host networking.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion =
          !nixMcpManaged
          || (
            lib.all (root: lib.hasPrefix "/" root) cfg.nixMcp.roots
            && lib.length (lib.unique cfg.nixMcp.roots) == lib.length cfg.nixMcp.roots
            && lib.all (parent: lib.hasPrefix "/" parent) cfg.nixMcp.rootParents
            && lib.length (lib.unique cfg.nixMcp.rootParents) == lib.length cfg.nixMcp.rootParents
          );
        message = "programs.gakode.nixMcp.roots must be unique and absolute, and rootParents unique and absolute, when the Nix MCP server is enabled.";
      }
      {
        assertion =
          !ghMcpManaged
          || (
            lib.all (owner: builtins.match "[A-Za-z0-9][A-Za-z0-9-]{0,38}" owner != null) cfg.ghMcp.owners
            && lib.length (lib.unique (map lib.toLower cfg.ghMcp.owners)) == lib.length cfg.ghMcp.owners
          );
        message = "programs.gakode.ghMcp.owners must be a list of unique GitHub logins when the GitHub MCP server is enabled.";
      }
      {
        assertion = cfg.reviewStandardsFile == null || lib.hasPrefix "/" cfg.reviewStandardsFile;
        message = "programs.gakode.reviewStandardsFile must be an absolute path.";
      }
      {
        assertion = !cfg.jail.enable || lib.hasPrefix "/" cfg.jail.cacheDir;
        message = "programs.gakode.jail.cacheDir must be an absolute path when the jail is enabled.";
      }
      {
        assertion = !cfg.notes.enable || lib.hasPrefix "/" cfg.notes.directory;
        message = "programs.gakode.notes.directory must be an absolute path when notes are enabled.";
      }
      {
        assertion =
          !gitMcpManaged
          || (
            lib.all (owner: builtins.match "[A-Za-z0-9][A-Za-z0-9-]{0,38}" owner != null) cfg.gitMcp.owners
            && lib.length (lib.unique (map lib.toLower cfg.gitMcp.owners)) == lib.length cfg.gitMcp.owners
          );
        message = "programs.gakode.gitMcp.owners must be a list of unique GitHub logins when the git MCP server is managed.";
      }
      {
        assertion = !cfg.dockerMcp.enable || cfg.jail.enable;
        message = "programs.gakode.dockerMcp.enable requires the jail to be enabled (programs.gakode.jail.enable).";
      }
    ];

    home.packages = [ finalPackage ] ++ lib.optional (cfg.claude.package != null) cfg.claude.package;

    systemd.user.slices.gakode-nix-mcp = lib.mkIf (nixMcpManaged && cfg.nixMcp.slice != null) {
      Unit.Description = "Nix MCP commands run by gakode agents";
      Slice = cfg.nixMcp.slice;
    };

    xdg.configFile."gakode/config.json".text = builtins.toJSON finalConfig;

    home.persistence = lib.mkIf cfg.persistence {
      "/persist/" = {
        directories =
          lib.optional cfg.jail.enable ".cache/gakode-jail" ++ lib.optional nixMcpManaged ".cache/nix-mcp";
      };
    };

    systemd.user.services.gakode = {
      Unit = {
        Description = "gakode daemon";
        X-SwitchMethod = "keep-old";
      };
      Install.WantedBy = [ "default.target" ];
      Service = {
        ExecStart = "${finalPackage}/bin/gakode daemon";
        Restart = "on-failure";
        KillMode = "mixed";
        TimeoutStopSec = 90;
        OOMPolicy = "continue";
      };
    };
  };
}
