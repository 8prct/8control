# 8control

One place to see and manage the environment variables that Claude Code, Claude Desktop, Codex and MCP servers use. It finds them in every config file, shows where each one lives, edits them in place, and can move secrets into the macOS Keychain.

```sh
cargo install --path .     # installs ~/.cargo/bin/8control
8control                   # interactive view
```

## Where it looks

| Location id | File |
|---|---|
| `settings`, `settings.local` | `~/.claude/settings.json`, `settings.local.json` (`env`) |
| `settings@~/proj`, `settings.local@~/proj` | `<project>/.claude/settings*.json` (`env`) |
| `mcp:<server>` | `~/.claude.json` user-scope MCP servers (`env`) |
| `mcp:<server>@~/proj` | `~/.claude.json` local-scope (per-project) MCP servers |
| `project-mcp:<server>@~/proj` | `<project>/.mcp.json` |
| `desktop:<server>` | `~/Library/Application Support/Claude/claude_desktop_config.json` |
| `codex:<server>` | `~/.codex/config.toml` (or `$CODEX_HOME`) MCP servers: `env`, and `env_vars` names passed through from Codex's environment |
| `codex:<server>@~/proj` | `<project>/.codex/config.toml`, when it exists |
| `codex-shell` | `[shell_environment_policy] set` in Codex's `config.toml` (variables for the commands Codex runs) |
| `shell:.zshrc` and others | `export NAME=…` in `~/.zshrc`, `.zprofile`, `.zshenv`, `.bash_profile`, `.bashrc` |
| `dotenv:.env@~/proj` | `<project>/.env`, `.env.local`, and any other `.env.*` (not templates such as `.env.example`) |
| `dotenv:~/.config/<tool>/env` | Key files CLI tools keep outside projects: `env`, `.env` or `*.env` in each `~/.config/<tool>/`, plus `~/.env` and `~/.<tool>.env` |

Projects are the folders listed in `~/.claude.json`, plus the current folder.

### Importing what it misses

If a key lives somewhere 8control does not look, import the file (any `NAME=value` file) or the project folder, and it is scanned from then on:

```sh
8control import ~/secrets/openrouter.txt
8control import ~/code/other-app
8control imported                      # what you have imported
8control forget ~/secrets/openrouter.txt
```

In the interactive view, press `i`. Imports are kept in `~/.config/8control/config.toml` (`extra_files`, `extra_projects`).

## Commands

```sh
8control list [--source mcp] [--name github] [--json] [--reveal]
8control targets                       # every place you can write to, with ids
8control get NAME [--target ID]
8control path NAME [--target ID] [--copy]   # the file it lives in, e.g. to hand to an agent
8control set NAME [VALUE] [--target ID] [--all]   # no VALUE: typed hidden; "-": read stdin
8control rm NAME [--target ID] [--all]
8control mv NAME NEW_NAME [--target ID]
8control secure NAME [--target ID]     # move a plaintext value into the Keychain
8control unsecure NAME [--target ID]   # put it back as plaintext
8control scan                          # plaintext secrets, conflicting values, .env files git would commit
8control undo                          # restore the files from the last change
```

Every write prints a diff (with secrets masked) and asks before applying. Add `--dry-run` to only see the diff, or `-y` to skip the prompt. Without `--target`, `set`, `rm` and the others act on the one place the variable is defined. If it is defined in several places, pass `--target` or `--all`. For example, `8control set GITHUB_TOKEN --all` rotates a token everywhere.

A `--target` id without `@…` also matches the current project, so inside a project `dotenv` means that project's `.env`.

## Secrets in the Keychain

`secure` stores the value in the login Keychain under service `8control`, with the variable name as the account. How the value gets back to whoever uses it depends on the file:

- **Shell files**: the line becomes
  `export NAME="$(security find-generic-password -s 8control -a NAME -w 2>/dev/null)"`.
- **MCP servers** (Claude Code, `.mcp.json`, Claude Desktop, Codex): the value is removed from `env`, and the server's command is wrapped:
  `8control exec --key NAME -- <original command>`. `exec` reads the Keychain and starts the real server. `unsecure` restores the original command.
- **Claude Code `settings.json`**: not possible, because `env` there only takes literal values. Move the variable to your shell instead; Claude Code inherits it when started from a terminal.
- **Codex `shell_environment_policy.set`**: not possible, for the same reason as `settings.json`. Move it to your shell instead.
- **`.env` files**: not possible, because apps read them directly. `scan` warns when such a file is not git-ignored.

Changing a Keychain-backed variable (`set`, or `e` in the interactive view) updates the Keychain item. Every place that reads it gets the new value.

## Safety

- Before each write, every changed file is backed up to `~/.config/8control/backups/<time>/`. `8control undo` restores the latest backup (Keychain items are not changed by undo).
- Files are replaced in one step (written to a temporary file, then renamed), and symlinks are kept.
- If a file changes between the preview and the write, nothing is written.
- 8control warns when it edits `~/.claude.json` while Claude Code is running, because Claude Code rewrites that file.
- Codex's `config.toml` is edited with `toml_edit`, so comments, ordering and formatting outside the changed keys stay as they were.
- Restart Claude Code, Claude Desktop or Codex, or open a new shell, to pick up changes.

## Interactive keys

`↑↓` move · `/` filter · `e` edit · `a` add · `d` delete · `n` rename · `i` import · `c` copy the file's path · `s` secure · `u` unsecure · `v` show secrets · `r` reload · `?` help · `q` quit

## Development

```sh
cargo test      # unit, TUI and end-to-end tests against a fake home folder;
                # the Keychain test uses service "8control-test" and cleans up
```
