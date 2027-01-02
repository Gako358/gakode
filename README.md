# gakode

`gakode` is a Linux terminal client, background daemon, and per-project sandboxed worker for agentic coding sessions. One user daemon owns project workers, resumable AI chats, and persistent terminals (shells and Neovim), so you can detach and reattach without losing running turns or editors.

## Requirements

- **Linux** (`x86_64-linux` or `aarch64-linux`) with `XDG_RUNTIME_DIR` set and a systemd user session (optional; without `gakode.service`, `gakode` spawns a detached daemon).
- **Nix with flakes** to install the package or Home Manager module, and a `flake.nix` in each project you want to run inside the bubblewrap jail.
- **Unprivileged user namespaces** (`bubblewrap`) for jailed projects.
- **Optional tools** depending on what you use: `nvim` for editor panes, `claude` (`claude-code`, bundled by the Home Manager module) for the `private` profile, `gh` / `git` credentials on the host for `ghMcp`/`gitMcp`, and `dtach` + a `mugge-chat` systemd user unit for Mugge.
- **Terminal**: any modern UTF-8 terminal (`C-RET` to send a prompt requires kitty keyboard protocol; `RET` in Normal mode always works).

## Quick start

### Home Manager (recommended)

Add `gakode` to your existing Home Manager flake inputs, pass `gakode` to your module list (or import `gakode.homeModules.default` directly in `modules`), and enable `programs.gakode`:

```nix
# In your existing flake.nix:
{
  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    impermanence.url = "github:nix-community/impermanence";
    gakode.url = "github:Gako358/gakode";
  };

  outputs = { nixpkgs, home-manager, impermanence, gakode, ... }: {
    homeConfigurations.you = home-manager.lib.homeManagerConfiguration {
      pkgs = import nixpkgs {
        system = "x86_64-linux";
        # For the bundled claude-code; or set programs.gakode.claude.package = null.
        config.allowUnfreePredicate = pkg: nixpkgs.lib.getName pkg == "claude-code";
      };
      modules = [
        # Required by modules/home-manager.nix to declare home.persistence:
        impermanence.homeManagerModules.impermanence
        gakode.homeModules.default
        ./home.nix
        {
          programs.gakode = {
            enable = true;
            persistence = false; # set to true if you use impermanence
            nixMcp.enable = true;
            ghMcp.enable = true;
            notes = {
              enable = true;
              directory = "/path/to/your/notes"; # default: ~/Documents/notes
            };
            mugge.enable = true;
          };
        }
      ];
    };
  };
}
```

Activate with `home-manager switch --flake .#you`. The module installs `gakode`, writes `~/.config/gakode/config.json`, and registers `gakode.service` (a `keep-old` user unit, so switching generations does not kill active sessions). After an upgrade, a client that connects to the still-running old daemon keeps using it until `gakode stop`. For optional Docker container support inside jailed projects, also enable `gakode.nixosModules.docker-proxy` on NixOS and set `programs.gakode.dockerMcp.enable = true`. Docker tools are enabled wherever the jailed Nix MCP server is, so with both `nixMcp` and `dockerMcp` enabled every jailed project gets them.

**Automatic project access**: every opened project automatically gets its own Nix MCP tools (no `roots` needed), and its GitHub and git MCP access follows the GitHub owners of that project's own `github.com` remotes, compared case-insensitively. `nixMcp.roots` and `nixMcp.rootParents` are extra flake directories exposed to *unjailed* sessions only. Remove `nixMcp.roots` entries you no longer need, because every listed root stays open to every unjailed session. `ghMcp.owners` and `gitMcp.owners` are extra GitHub owners allowed on top of what each project's own remotes already grant. A project with no `github.com` remotes has no GitHub tools unless you list owners explicitly. `GH_TOKEN` and `GH_CONFIG_DIR` from your shell never reach the GitHub MCP server; run `gh auth login` once so the bundled `gh` has its own credentials.

**Without impermanence**: `modules/home-manager.nix` unconditionally assigns `home.persistence = lib.mkIf cfg.persistence { ... };`, so Home Manager requires the `home.persistence` option to be declared even when `programs.gakode.persistence = false` (which is why the example above imports `impermanence.homeManagerModules.impermanence` with `persistence = false;`). If you prefer not to add the `impermanence` flake input at all, run `gakode` standalone instead of importing `gakode.homeModules.default` (install `gakode.packages.<system>.default` in `home.packages` and maintain `$XDG_CONFIG_HOME/gakode/config.json` yourself).

To try the binary directly without Home Manager:

```sh
nix run github:Gako358/gakode -- --version
```

### Log in, verify, and open your first chat

1. Log in to at least one provider:
   ```sh
   gakode login copilot    # GitHub Copilot device flow
   gakode login claude     # Claude Code CLI (`claude auth login`)
   gakode login anthropic  # Anthropic API key (stored in credentials.json)
   ```
2. Verify accounts, Claude, and jail startup:
   ```sh
   gakode doctor           # add --probe to run a live Claude check
   gakode status           # shows running daemon status
   ```
3. Attach to the UI (starts the daemon automatically if not running):
   ```sh
   gakode
   ```
4. Add your first project with `SPC p r` (enter an absolute directory path, `TAB` completes it) or discover configured directories with `SPC p d`, then open a chat with `SPC e n` (or `SPC e e` for the last chat). Press `i` in the chat to write, then `ESC` and `RET` to send (or `C-RET`, in terminals with the kitty keyboard protocol).
5. Detach at any time with `SPC q` — running turns, sub-agents, and terminals keep running in the daemon. Run `gakode` again to reattach. Use `gakode reload` after config changes, or `gakode stop` (`--force` if busy) to shut down the daemon.

## Configuration

### Paths

| Path | Purpose |
| --- | --- |
| `$XDG_CONFIG_HOME/gakode/config.json` | Main config (override with `GAKODE_CONFIG`, default `~/.config/gakode/config.json`) |
| `$XDG_STATE_HOME/gakode/credentials.json` | Provider OAuth tokens and API keys (default `~/.local/state/gakode/credentials.json`) |
| `$XDG_STATE_HOME/gakode/projects.json` | Known project list |
| `$XDG_STATE_HOME/gakode/chats/` | Resumable chat logs |
| `$XDG_RUNTIME_DIR/gakode/daemon.sock` | Daemon Unix socket |

Set `GAKODE_LOG` (tracing filter syntax, e.g. `info`) for daemon/client diagnostics on stderr.

### Provider profiles and custom endpoints

Profiles restrict which models a chat and its sub-agents may use; requesting a model outside the active profile fails before any request is sent. Built-in Home Manager profiles:

- **`github`** (default): `github-copilot` models.
- **`private`**: `claude` (`claude-code` CLI). Note: **`private` is not offline** — it sends prompts to Anthropic via your local `claude` CLI account rather than GitHub Copilot; `programs.gakode.claude.package` (default `pkgs.claude-code`, unfree) bundles `claude` and takes precedence over `PATH`; set it to `null` to use `claude` from `PATH`.
- **`private-api`**: direct `anthropic` API (`https://api.anthropic.com`).

You can add OpenAI-compatible and Azure OpenAI providers in `providers` in `config.json`, paired with a matching profile in `profiles` so the provider's models are selectable (via `SPC e m` or `defaultProfile`). Keep secrets out of the Nix store by pointing `apiKeyFile` at a runtime secret file (e.g. from sops-nix or agenix) instead of embedding keys in Nix:

```json
"providers": {
  "local": {
    "kind": "openai",
    "baseUrl": "https://llm.example.org/v1",
    "api": "chat",
    "apiKeyFile": "/run/secrets/openai-api-key"
  },
  "azure": {
    "kind": "azure",
    "baseUrl": "https://my-resource.openai.azure.com/openai/v1",
    "api": "responses",
    "apiVersion": null,
    "apiKeyFile": "/run/secrets/azure-api-key"
  }
},
"profiles": {
  "local": {
    "default": { "model": "local/my-model" },
    "agents": {
      "lead": { "model": "local/my-model", "variant": "high" }
    },
    "extraModels": []
  },
  "azure": {
    "default": { "model": "azure/my-deployment" },
    "agents": {},
    "extraModels": []
  }
}
```

- `api` is `"chat"` or `"responses"`.
- Azure sends the `api-key` header and treats the model name as the deployment name. `apiVersion` must be `null` (or omitted, which omits the `api-version` query parameter), `"v1"`, or `"preview"` (which appends `?api-version=v1` or `?api-version=preview`). OpenAI-compatible providers send `Authorization: Bearer` (Anthropic sends `x-api-key`).
- **Using custom providers with Home Manager**: the Home Manager module generates `~/.config/gakode/config.json` with only the three built-in `providers` (`github-copilot`, `anthropic`, `claude`), so adding `openai`/`azure` providers requires a custom `config.json` referenced via `GAKODE_CONFIG` (for example, copy the generated `~/.config/gakode/config.json` to `~/.config/gakode/custom.json` and add your `providers` and `profiles`). Ensure **both** the client shell and the `gakode.service` systemd user daemon see the same `GAKODE_CONFIG` — e.g., set `home.sessionVariables.GAKODE_CONFIG` and `systemd.user.services.gakode.Service.Environment = [ "GAKODE_CONFIG=%h/.config/gakode/custom.json" ];` in Home Manager (or `systemctl --user set-environment GAKODE_CONFIG=...`). After editing that file, run `gakode reload` (keeps active sessions). Because `gakode.service` uses `X-SwitchMethod = "keep-old"`, changing the unit's `Environment` does not restart an already-running daemon on `home-manager switch`; wait until no turns/terminals need to stay alive (check `gakode status`), then run `gakode stop` (or `systemctl --user restart gakode`) so the daemon picks up the new `GAKODE_CONFIG`.

### Theme

gakode uses the Bivrost colours by default. Change single colours with `programs.gakode.theme`. Each option takes a `"#rrggbb"` string, or `null` (the default) to leave it unset.

- **Base colours** (17): `background`, `backgroundAlt`, `line`, `gray`, `muted`, `foreground`, `white`, `cyan`, `blue`, `lightBlue`, `red`, `coral`, `yellow`, `green`, `purple`, `diffAddedBackground`, `diffRemovedBackground`.
- **Code roles** (13, syntax highlighting in code blocks and diffs): `keyword`, `string`, `comment`, `number`, `constant`, `function`, `type`, `operator`, `escape`, `regexp`, `tag`, `attribute`, `annotation`.
- **Chat roles** (11, chat text outside code blocks): `heading`, `strong`, `emphasis`, `link`, `inlineCode`, `quote`, `listMarker`, `quotedString`, `path`, `proseNumber`, `command`.

Most roles use a base colour until you set them. For example, `keyword` uses `red`, so a new `red` also changes keywords. The exceptions are:

- `comment`, `function` and `operator` have their own default colours.
- `quote` uses `comment`.
- `strong`, `emphasis`, `quotedString`, `path`, `proseNumber` and `command` use `foreground` until you set them.

While `background` is unset, gakode does not paint the main background, so your terminal's own background and transparency show through. When you set it, gakode paints that colour everywhere that has no background of its own, also in terminal panes, floating windows and the enlarged image. Text without a colour of its own then uses `foreground`.

```nix
programs.gakode.theme = {
  red = "#ff7a70";
  quotedString = "#b6d162";
  # background = "#0d1117"; # the terminal's transparency no longer shows through
};
```

The client reads the theme when it starts, so detach with `SPC q` and run `gakode` again to see a change.

A daemon from a version without theme options does not know the `theme` key, so `gakode reload` fails there. `gakode.service` keeps the old daemon running when you switch, so run `gakode stop` once after the upgrade. After that, `gakode reload` accepts a config with a theme.

### Project discovery

`SPC p d` lists new child directories under the roots configured here, instead of adding each project by hand with `SPC p r`:

```nix
programs.gakode.projects.discover = [ "/home/you/Projects" "/home/you/Projects/workspace" ];
```

Use absolute paths as strings (`~` is not expanded); only the direct child directories of each root are found, not nested ones. Run `gakode reload` after changing this.

### Notes and Mugge

Optional top-level blocks in `config.json` (also configurable via `programs.gakode.notes` and `programs.gakode.mugge` in Home Manager):

```json
"notes": { "enable": true, "directory": "/path/to/notes" },
"mugge": { "enable": true }
```

- **Notes** defaults to `~/Documents/notes`. Capture inserts `** TODO <text>` with an inactive timestamp as a child under `* Inbox` in `tasks.org` (which must contain one `* Inbox` and one `* Actions` heading); daily notes live at `Backlog/YYYY-MM-DD.org` and weekly plans at `Planning/%G-W%V.org`.
- **Mugge** checks `$XDG_RUNTIME_DIR/mugge.sock`, starts the `mugge-chat` user unit if missing (waiting up to 10 s), and attaches via `dtach`.

## Development

Run `nix run .#dev` from inside a checkout of this repository to build `gakode` incrementally with `cargo` and open its UI against a daemon, config, state, credentials and jail cache of its own — never the release `gakode` package, your real `~/.config/gakode`, or `gakode.service`. Running it again replaces only the previous dev daemon with a freshly built one.

Log in to the dev session separately from your daily one:

```sh
nix run .#dev -- login copilot
```

`nix run .#dev -- ARGS` runs `gakode ARGS` in the dev environment without restarting the dev daemon, for example `-- stop --force` to stop only it. Claude CLI logins (`claude auth login`) are not separated per session, so logging in to Claude from the dev environment logs in for your daily `gakode` too.

Known limits: the first build may be slow depending on what is already in `target/`; later builds are incremental. Each changed dev worker adds a stripped copy to the Nix store, which normal garbage collection removes.

## Keys

`SPC` is the leader in normal views. Inside terminal panes (shells and Neovim), `C-SPC` (configurable via `keys.terminalLeader`) opens the leader menu, `C-SPC C-SPC` sends `C-SPC` literally, and `C-SPC ESC` enters vim scroll/copy mode.

### Navigation, projects, and windows

| Keys | Action |
| --- | --- |
| `SPC o` | Overview (`j`/`k` move, `RET` open, `a` approve, `d` deny, `A` answer; on a row without a pending approval `d` marks or unmarks it for deletion and `x` deletes everything marked). Deleting a project removes its chats, terminals and worker from gakode, never its files on disk; it asks for confirmation only when something is running |
| `SPC q` | Detach client (daemon stays running) |
| `SPC p p`, `p r`, `p d`, `p c` | Switch project (type to fuzzy find); add directory (`TAB` completes the path); discover projects (type to fuzzy find); clean missing |
| `SPC p b`, `SPC TAB` | Chats and terminals of current project |
| `SPC p f`, `p w`, `SPC SPC`, `SPC f f`, `f g` | Find file in Neovim (current / split); search text |
| `SPC e E`, `e R`, `e S` | Open project unjailed; restart project worker; global status (`p` filter current project, `i` diagnostics, `RET` open target in split, `q`/`Esc` close) |
| `SPC e s` | Shut down project: cancels its turns, closes its terminals and worker/jail, and returns to the overview. Asks for confirmation only when something is running |
| `C-w` + `s v c o h j k l w m` | Vim window split, close, only, focus, maximize |
| `SPC w` + `m r t v h > < + -` | Maximize, rotate, transpose, flip, resize |
| `SPC Backspace`, `SPC k p` | Close window; close other windows of current project |

### Chats and terminals

| Keys | Action |
| --- | --- |
| `SPC e e`, `e n`, `e g`, `e p` | Last/new chat; new chat; new `lead` (`github`); pick agent (`private`) |
| `SPC e f`, `e w`, `e r`, `e c`, `e q` | Find chat; toggle chat window; rename; compact; stop the current turn only (waiting prompts are kept and the next one is sent) |
| `SPC e k`, `e K` | Delete chat; delete and start new |
| `SPC e m`, `e a`, `e A`, `e t`, `e T`, `e @` | Switch profile; switch/next agent; toggle auto-edits; toggle allow all; add file |
| `SPC e u`, `e d`, `e l` | Edit a waiting prompt (direct with one waiting, a picker with several; an edited prompt is sent again from the end of the queue); remove a waiting prompt; toggle the task list |
| Question: `j`/`k`, `TAB`, `RET`, `/` | Move; select several (when the question accepts more than one); answer; free text, sent together with the selected options. Several questions are shown one after another |
| `SPC e y`, `e Y`, `e j` | Approve all; approve and remember; reject next |
| Approval: `y`, `Y`, `n`, `N`, `A` | Accept; accept and remember (what is remembered depends on the tool, see Safe use); reject; reject and tell the agent what to do differently; accept all waiting. These work from anywhere in the chat while something waits, also on a sub-agent's call |
| `SPC e i`, `e v`, `e x` | Attach image by path; paste clipboard image (Wayland PNG); remove staged image |
| Prompt: `i`, `RET` (Normal), `C-RET`, `C-c C-c`, `C-x C-e`, `TAB` | Write; send; send; stop; edit prompt in Neovim; complete the `/command`, agent, profile or file path before the cursor |
| Completion list: `TAB`/`RET`, `C-n`/`Down`, `C-p`/`Up`, typing/`Backspace`, `ESC` | Accept; next item; previous item; narrow the list; close the list only, keeping Insert mode |
| Chat scrolling: mouse wheel, `j`/`k`, `Down`/`Up`, `C-d`/`C-u`, `PageDown`/`PageUp`, `gg`/`G` | Scroll by screen rows; the wheel and page keys also work while writing. At the bottom the chat follows new text |
| Chat copy: mouse drag, or `v`/`V` and `y` | Copy to the system clipboard (the terminal must support OSC 52) |
| Chat paste: your terminal's paste key | Paste into the prompt, which opens if needed and grows with its text up to half the pane |
| Transcript: `TAB`, `]]`, `[[`, `gx`, `RET` on image | Open or close a tool call, thought or sub-agent (`RET` on a sub-agent line opens its own chat instead, also while it runs); next/prev message; open file; enlarge image (`q`/`Esc` restores). Your messages are shown in bold, without a `You` header or a `>` prefix. Each tool call is one foldable line with a mark after it: `⏳` while it runs, `🚧` while it waits for your approval, `✅` when done, `❌` when failed or rejected; a sub-agent's line also shows its step count and context use next to the mark |
| `SPC t t`, `t n`, `t o`, `t p`, `t v` | Terminal: toggle, new, split, floating, Neovim |
| `SPC t l`, `t f`, `t b`, `t r`, `t k` | Terminal: list, next, previous, rename, send interrupt (`C-c`) |

### Git, pull requests, notes, and Mugge

| Keys | Action |
| --- | --- |
| `SPC /`, `SPC g g`, `SPC g w` | Open the bundled lazygit in a large floating window, on the Files panel (`]` reaches Worktrees from there); `q` closes it and returns to the previous view |
| `SPC g l`, `g b` | Open lazygit on Commits; Branches |
| `SPC g i`, `SPC g r` | PR inbox; open PR by number or URL |
| PR review: `c`, `C`, `a`, `r`, `]h`, `[h` | Draft inline comment; drafts; approve; request changes; next/prev hunk |
| `SPC n n`, `n t`, `n p`, `n P`, `n w` | Notes: capture; `tasks.org`; today; tomorrow; this week |
| `SPC t m` | Open Mugge |

Fetch and push now happen inside lazygit itself; gakode no longer has separate keys for them. Lazygit keeps its own default keybindings inside its window; gakode only chooses which panel it opens on, and the bundled build never loads a repository's own `lazygit.yml` (see Safe use).

### Status bars

A top bar spans the full width; for the focused chat pane it shows `PROJECT │ title`, with a `🚧` mark while an approval or question waits. Other panes keep `PROJECT │ AGENT │ PROVIDER/MODEL` (with `(VARIANT)` appended when one is set) for the focused chat, or the project's most recently updated chat from other panes of that project; without a project it shows only `gakode`.

Inside the chat itself, a header above the transcript shows `model:NAME agent:NAME variant:NAME mcps:N` (`variant` is `-` when unset; `mcps` shows whichever of failed or running MCP servers is nonzero, so all running is just that count in green, all failed is just that count in red, a mix is `F/R` with `F` red and `R` green, and it is `mcps:0` with no servers at all), and on the right `EDITS` while automatic edits are on, `ALLOW ALL` while allow all is on, and a red `failed` while the chat is in a failed state.

The bottom bar shows the project path on the left (`~` for your home directory), then on the right: `total TIME` (every turn's worked time, including the one still running), the current turn's time (`⏱ TIME…` while it runs, `⏱ TIME` once it finishes, or `🚧` instead of `⏱` while something waits for you), a 16-cell context bar (used cells green, free cells muted), the context tokens as e.g. `510.1K / 1M`, the cost as e.g. `($1.23)` (`~$` when estimated), a trust mark (`●` in bold red when every tool call of that chat is allowed without asking, `○` in muted otherwise), and finally today's warning in red: `❄ ALLOW ALL` while allow all is on for that chat, `❄ UNJAILED` while the project runs unjailed, or `❄ ALLOW ALL │ UNJAILED` for both. Anything before the warning is left out when its data is unknown, and on a narrow terminal the path, the context bar, the total, the tokens and the turn time are dropped in that order; the warning is never dropped. Durations are written as `14s`, `2m 4s`, or `72m 5s` (no hours).

### Built-in slash commands

Typed in the prompt and run directly by the client, without going to your agent. A project slash command file (a `.md` file in one of `commandsDirs`) with the same name always wins over a built-in.

| Command | Purpose | With an argument | Without an argument |
| --- | --- | --- | --- |
| `/agent NAME` | Switch agent | switches to `NAME`, or warns `unknown agent: NAME` and keeps your draft | same as `SPC e a` |
| `/profile NAME` | Switch profile | switches to `NAME`, or warns `unknown profile: NAME` and keeps your draft | same as `SPC e m` |
| `/rename TEXT` | Rename this chat | renames it to `TEXT` | same as `SPC e r` |
| `/add-file PATH` | Add a file to the prompt | adds `PATH` | same as `SPC e @` |
| `/attach-image PATH` | Attach an image | attaches `PATH`, relative to the project | same as `SPC e i` |
| `/compact` | Compact this chat | warns `/compact takes no argument` and keeps your draft | same as `SPC e c` |
| `/stop` | Stop the current turn | warns `/stop takes no argument` and keeps your draft | same as `SPC e q` |
| `/new` | Start a new chat | warns `/new takes no argument` and keeps your draft | same as `SPC e n` |
| `/find` | Find a chat | warns `/find takes no argument` and keeps your draft | same as `SPC e f` |
| `/auto-edit` | Toggle automatic edits | warns `/auto-edit takes no argument` and keeps your draft | same as `SPC e t` |
| `/allow-all` | Toggle allow all actions | warns `/allow-all takes no argument` and keeps your draft | same as `SPC e T` |
| `/delete` | Delete this chat | warns `/delete takes no argument` and keeps your draft | same as `SPC e k` |

An argument that spans more than one line warns `/NAME takes one line` instead and also keeps your draft.

## Safe use

- **Jail scope**: Jailed projects run inside `bubblewrap` with only the project root (must be strictly below `$HOME` and not inside a dot-directory), a per-session `/tmp`, and read-only `/nix/store` mounted. Host `$HOME`, `~/.ssh`, `~/.local/state/gakode/credentials.json`, and the daemon socket are not visible inside the jail, and `.git/config` and `.git/hooks` are read-only. Jailed workers still share network access (`--share-net`) and can reach configured host MCP servers (`nix`, `gh`, `git`, `bus`, `docker`), so treat untrusted code with care.
- **New repositories inside the jail**: in a project that has no `.git` at launch, a jailed agent can run `git init` and add remotes; those remotes are then treated as the project's own and grant GitHub/git access from the next session onward, up to whatever the `gh` login can see. This is accepted and only closed for repositories that already have a `.git` at launch.
- **Sandbox lifetime**: Deleting a project's last chat (`SPC e k`) checks once, right then, whether its jailed worker is idle, and if so releases that project's Bubblewrap session; the project stays registered and visible as Closed, and reopening it starts a fresh worker. If other work is still running at that moment — for example a call from a turn that was just cancelled, or a background shell command — the worker keeps running until an ordinary close or restart (`SPC e R`). Deleting one of several chats only cleans up that chat and its descendants, and `SPC e K` (delete and start new) still creates its replacement safely. `SPC e s` shuts down the whole project at once: it cancels every chat's turns and queued messages, closes its terminals (Neovim included) and background shell jobs, and stops the project's worker and jail. Chat history is kept, and only the sandbox goes away; reopen a project that was running unjailed with `SPC e E` before resuming it, since an ordinary reopen defaults to jailed.
- **Unjailed projects**: Opening a project unjailed (`SPC e E` or `U` on a failed project) requires explicit confirmation and gives agents your full filesystem, credentials, and daemon socket access. Use unjailed mode only for trusted projects.
- **Chat images**: `SPC e i` enters an image path, `SPC e v` pastes a clipboard PNG (Wayland), and `SPC e x` removes the staged image; `RET` on an inline image enlarges it in place (`q`/`Esc` restores). Staged and decoded images are capped at 5 MiB, 8192 px per side, and 16,777,216 pixels total; oversized or malformed images are rejected before sending. Original (not thumbnail) image bytes are sent in provider requests and kept in stored chat history like any other message.
- **Approvals and automatic edits**: Tools default to `ask` unless allowed by policy (`DEFAULT_ALLOW` read-only tools are confined to the project root). Automatic edits (`SPC e t`) are off for every new chat, apply only to file writes inside the project root, and prompt for confirmation in unjailed projects. Allow all (`SPC e T`) runs every tool call of the chat and its sub-agents without asking, approves what is already waiting, and shows `ALLOW ALL` in the chat header until you turn it off, also across daemon restarts. It overrides `ask` rules and hooks that ask; `deny` rules, rejecting hooks and disabled tools still block, and questions from the agent still wait for you. It is off for every new chat and prompts for confirmation in unjailed projects.
- **Accept and remember**: In the approval panel, accepting and remembering a `shell_command` or `git` call remembers that exact command; for every other tool it then allows every call of that tool for the rest of the chat. It lasts until the daemon stops, not across a restart.
- **Secrets**: Never put API keys in Nix expressions or `config.json` directly (Nix-managed configs are world-readable in `/nix/store`). Use `gakode login` (writes to `~/.local/state/gakode/credentials.json` under `0700` state dirs) or `apiKeyFile` pointing to a secret path outside `/nix/store`.
- **Lazygit runs on the host**: `SPC /`, `SPC g g`, `SPC g w`, `SPC g l` and `SPC g b` open a bundled lazygit that runs as you, on the host and outside the jail, also for jailed projects — needed for fetch, push and commit signing to use your real host credentials. A jailed agent can still write a nested repository, a `.git/commondir`, or hook scripts kept in the tree, and lazygit refreshes and fetches on its own; git config, hooks and scripts that it or you then run have your full host access. The bundled lazygit never loads a repository's own `lazygit.yml`, but that closes only one path into this exposure. Use it only on projects you would also open in a host shell. Lazygit keeps its own confirmations for committing, discarding, force-pushing and removing worktrees.
- **PR confirmations**: Submitting PR approvals or change requests requires explicit confirmation before executing.
