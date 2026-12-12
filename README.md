# 8control

One place to see and manage the environment variables that Claude Code, Claude Desktop, Codex and MCP servers use. It finds them in every config file (and, on Windows, in your user environment variables), shows where each one lives, edits them in place, and can move secrets into the system's secret store: the macOS Keychain, Windows Credential Manager, or the Linux Secret Service.

Runs on macOS, Windows and Linux.

```sh
cargo install --path .     # installs ~/.cargo/bin/8control
8control                   # interactive view
```

Or download a ready-made program from [Releases](../../releases) and run `8control install` (see below for Windows).

## Windows

1. Download `8control-x86_64-pc-windows-msvc.zip` from [Releases](../../releases) and unzip it.
2. Open a terminal in that folder (in Explorer: right-click the folder › *Open in Terminal*) and run:
   ```
   .\8control.exe install
   ```
   This copies 8control to `%LOCALAPPDATA%\Programs\8control` and adds that folder to your Path. You can delete the download afterwards.
3. Open a **new** terminal and run `8control`.

**What is a "user environment variable"?** When a setup guide (for Blender, Roblox Studio or an MCP server) tells you to run `setx NAME value`, or to add a variable in *Edit environment variables for your account*, it creates one of these. Windows keeps it for your user account, and every program started *afterwards* sees it. Programs that were already open keep the old value until you restart them. 8control lists them under `user-env`, and you can add (`a`), edit (`e`), rename (`n`) and delete (`d`) them like anything else, with a preview and `undo`. You don't need `setx`, and 8control never truncates long values the way `setx` can. System variables (`system-env`) are shown but not changed, because that needs admin rights.

**Keeping an API key out of plain text.** Say a guide had you `setx BLENDER_API_KEY …` so the Blender MCP server can use it. In 8control, select the key and press `s`, tick the MCP servers that need it (Space), and press Enter to review. 8control saves the key in Windows Credential Manager, starts those servers through `8control exec` so they still get it, and deletes the plain-text variable. Then restart Claude Desktop. From the command line:

```
8control secure BLENDER_API_KEY --into desktop:blender
```

## Where it looks

| Location id | File |
|---|---|
| `settings`, `settings.local` | `~/.claude/settings.json`, `settings.local.json` (`env`) |
| `settings@~/proj`, `settings.local@~/proj` | `<project>/.claude/settings*.json` (`env`) |
| `mcp:<server>` | `~/.claude.json` user-scope MCP servers (`env`) |
| `mcp:<server>@~/proj` | `~/.claude.json` local-scope (per-project) MCP servers |
| `project-mcp:<server>@~/proj` | `<project>/.mcp.json` |
| `desktop:<server>` | Claude Desktop's config (macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`) |
| `codex:<server>` | `~/.codex/config.toml` (or `$CODEX_HOME`) MCP servers: `env`, and `env_vars` names passed through from Codex's environment |
| `codex:<server>@~/proj` | `<project>/.codex/config.toml`, when it exists |
| `codex-shell` | `[shell_environment_policy] set` in Codex's `config.toml` (variables for the commands Codex runs) |
| `shell:.zshrc` and others | `export NAME=…` in `~/.zshrc`, `.zprofile`, `.zshenv`, `.bash_profile`, `.bashrc` |
| `dotenv:.env@~/proj` | `<project>/.env`, `.env.local`, and any other `.env.*` (not templates such as `.env.example`) |
| `dotenv:~/.config/<tool>/env` | Key files CLI tools keep outside projects: `env`, `.env` or `*.env` in each `~/.config/<tool>/`, plus `~/.env` and `~/.<tool>.env` |
| `user-env` | Windows only: your user environment variables (`HKEY_CURRENT_USER\Environment`, what `setx` writes) |
| `system-env` | Windows only: system environment variables, read-only |

Claude Desktop's config is `%APPDATA%\Claude\claude_desktop_config.json` on Windows and `~/.config/Claude/claude_desktop_config.json` on Linux. Shell files are read on every system when they exist; securing a shell line works on macOS only for now.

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
8control secure NAME [--target ID]     # move a plaintext value into the secret store
8control secure NAME --into SERVER...  # move it into MCP servers (for user-env, settings, codex-shell)
8control unsecure NAME [--target ID]   # put it back as plaintext
8control scan                          # plaintext secrets, conflicting values, .env files git would commit
8control undo                          # restore the files (and Windows variables) from the last change
8control install                       # copy 8control to a stable place and put it on your PATH
```

Every write prints a diff (with secrets masked) and asks before applying. Add `--dry-run` to only see the diff, or `-y` to skip the prompt. Without `--target`, `set`, `rm` and the others act on the one place the variable is defined. If it is defined in several places, pass `--target` or `--all`. For example, `8control set GITHUB_TOKEN --all` rotates a token everywhere.

A `--target` id without `@…` also matches the current project, so inside a project `dotenv` means that project's `.env`.

## Secrets in the Keychain (or Credential Manager, or Secret Service)

`secure` stores the value in the system's secret store under service `8control`, with the variable name as the account: the login Keychain on macOS, Credential Manager on Windows, the Secret Service (GNOME Keyring, KWallet) on Linux. How the value gets back to whoever uses it depends on the file:

- **Shell files** (macOS): the line becomes
  `export NAME="$(security find-generic-password -s 8control -a NAME -w 2>/dev/null)"`.
- **MCP servers** (Claude Code, `.mcp.json`, Claude Desktop, Codex): the value is removed from `env`, and the server's command is wrapped:
  `8control exec --key NAME -- <original command>`. `exec` reads the store and starts the real server. `unsecure` restores the original command. Wrapping needs an installed 8control (`8control install`, or `cargo install`), so the servers don't point at a download you might delete.
- **Claude Code `settings.json`, Codex `shell_environment_policy.set`, Windows `user-env`**: these only hold literal values. Use `secure NAME --into SERVER` (or `s` in the interactive view) to move the key into the MCP servers that need it; the plain-text original is removed.
- **`.env` files**: not possible, because apps read them directly. `scan` warns when such a file is not git-ignored.

Changing a Keychain-backed variable (`set`, or `e` in the interactive view) updates the Keychain item. Every place that reads it gets the new value.

## Safety

- Before each write, every changed file (and the old value of every changed Windows variable) is backed up to `~/.config/8control/backups/<time>/`. `8control undo` restores the latest backup (secret store items are not changed by undo).
- Files are replaced in one step (written to a temporary file, then renamed), and symlinks are kept.
- If a file changes between the preview and the write, nothing is written.
- 8control warns when it edits `~/.claude.json` while Claude Code is running, because Claude Code rewrites that file.
- Codex's `config.toml` is edited with `toml_edit`, so comments, ordering and formatting outside the changed keys stay as they were.
- Windows variables are written directly to the registry, keeping their type (`%VAR%` references stay unexpanded), and running programs are told about the change.
- Restart Claude Code, Claude Desktop or Codex, or open a new shell, to pick up changes.

## Interactive keys

`↑↓` move · `/` filter · `e` edit · `a` add · `d` delete · `n` rename · `i` import · `c` copy the file's path · `s` secure (or choose MCP servers to move it into) · `u` unsecure · `v` show secrets · `r` reload · `?` help · `q` quit

## Development

```sh
cargo test      # unit, TUI and end-to-end tests against a fake home folder;
                # the secret store tests use service "8control-test" and clean up;
                # Windows registry tests use HKCU\Software\8control-test
```

CI runs the tests on macOS, Windows and Linux. Pushing a `v*` tag builds release archives for all three.
