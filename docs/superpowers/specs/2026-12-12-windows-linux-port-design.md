# 8control on Windows (and Linux): design

On approval:
1. Copy this design to `docs/superpowers/specs/2026-12-12-windows-linux-port-design.md` and commit it.
2. Write the step-by-step implementation plan with the superpowers:writing-plans skill.
3. Build it.

## Intent and why
The user does Roblox game development on their own Windows PC. To connect tools like Blender or Roblox Studio to Claude/Codex through MCP, setup guides tell them to "create an environment variable". They are not comfortable in the Windows terminal and follow whatever Claude or Codex tells them, usually `setx NAME value` or the "Edit environment variables" dialog. They want 8control on that PC so they can see, create, edit and secure those variables in the TUI without learning terminal syntax.

Today 8control is macOS-only:
- It doesn't compile on Windows: `std::os::unix::process::CommandExt` in `src/cli.rs`, and Unix modes in `src/write.rs`.
- Several parts are Mac-specific: the Keychain via `security` (`src/keychain.rs`), `pbcopy` (`src/clipboard.rs`), `pgrep` (`ops::claude_running`), and the Desktop path (`Ctx::desktop_config`).

## Goals
1. **Builds and passes tests on Windows, macOS and Linux.** CI runs the tests on all three on every push.
2. **Windows user environment variables become a first-class source.**
   - These are the persistent `HKCU\Environment` values that `setx` and the dialog create.
   - They can be listed, added, edited, renamed and deleted, with a preview, a backup and undo, the same as files.
   - After a write, 8control broadcasts `WM_SETTINGCHANGE` ("Environment") so newly started apps see the change without logging out.
3. **System environment variables (`HKLM\...\Session Manager\Environment`) are listed read-only.** Changing them needs admin rights.
4. **Secrets work on every system.**
   - Store: macOS Keychain (unchanged), Windows Credential Manager, Linux Secret Service.
   - `secure` works for MCP servers everywhere, through `8control exec`.
5. **Windows paths:**
   - Claude Desktop config: `%APPDATA%\Claude\claude_desktop_config.json`.
   - Claude Code (`%USERPROFILE%\.claude.json`, `.claude\`) and Codex (`%USERPROFILE%\.codex`) use the same home-relative paths as macOS.
6. **A prebuilt `8control.exe`, so there's no Rust or C++ toolchain on the Windows PC.**
   - Each `v*` tag builds release binaries for Windows x64, macOS arm64 and Linux x64, and attaches them to a GitHub Release.
   - `8control install` copies the running binary to a stable place and adds that folder to the user `PATH`. Wrapped MCP commands need a stable absolute exe path, and the user shouldn't have to edit `PATH` by hand.
     - Windows: `%LOCALAPPDATA%\Programs\8control\`
     - macOS/Linux: `~/.local/bin`

## Non-goals
- **PowerShell profiles and cmd `doskey`/AutoRun:** GUI apps never read them.
- **Writing system (HKLM) variables, or anything needing elevation.**
- **Secure references inside Windows registry variables:** registry values can only be literals. Those keys are moved into MCP servers with `secure --into` instead.
- **Secure for Linux shell lines:** refused for now with a clear message; Linux MCP `secure` works. The user doesn't use Linux, and a `secret-tool` shell line would depend on store internals.
- **Code signing or an installer (MSI/winget).**
- **Git Bash / WSL-specific behaviour:** existing shell rc files are still read if present.

## Anti-goals (a failure even if it "works")
- **Corrupting or truncating `PATH` or any other value.**
  - Keep each value's registry type: `REG_EXPAND_SZ` stays `REG_EXPAND_SZ`.
  - Never truncate (this is why `setx` is not used).
  - Leave `%VAR%` text unexpanded.
- **Secrets in the process list, in logs or unmasked in previews.** Same rules as today.
- **Any change to macOS behaviour or Keychain semantics.** Existing tests keep passing unchanged, apart from renamed messages.
- **Tests touching the developer's real registry or real secret store.** They use throwaway keys and services.

## Approaches (user picked A)
- **A. One platform layer with proper libraries (chosen).**
  - Per-OS modules behind one interface.
  - `winreg` for the registry, `windows-sys` for the broadcast, `keyring-core` plus native store crates for Windows/Linux secrets, `arboard` for the clipboard.
  - Trade-off: four new crates and the most up-front work, but secrets are secure on Windows from the first version, which matters because these MCP servers need API keys.
- **B. Same as A, but Windows secrets come later.** Sooner, but keys would stay plaintext for a while.
- **Dropped: wrapping `setx` / `reg` / `cmdkey`.** `setx` silently truncates at 1024 characters, which can wreck `PATH`, and `cmdkey` can't read a secret back, so `exec` couldn't work.

## Design

### Platform layer: `src/platform/{mod,macos,windows,linux}.rs`
One interface, selected with `cfg(target_os)`:
- `secrets::{get,set,delete}(account)`, plus `store_name()`: "Keychain", "Credential Manager" or "Secret Service".
  - macOS keeps today's `security` CLI code. It's moved from `src/keychain.rs` and its behaviour is unchanged, so shell lines read it without prompts.
  - Windows and Linux use `keyring-core` with `windows-native-keyring-store` / `zbus-secret-service-keyring-store` (service `8control`, user = variable name). `keyring` v4 is a thin wrapper over these; the builder checks the current API.
  - The test override `EIGHTCONTROL_KEYCHAIN_SERVICE` works on every system.
  - If the Linux store is unavailable (headless or WSL), return a clear error: "no Secret Service running; secure needs a desktop keyring".
- `clipboard::copy` uses `arboard` on every system, replacing `pbcopy`.
- `process_running(name)`:
  - `pgrep -x` on macOS/Linux
  - `tasklist /FI "IMAGENAME eq claude.exe" /NH` on Windows
- `desktop_config(home)`:
  - macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`
  - Windows: `dirs::config_dir()` gives `%APPDATA%`, then `Claude\claude_desktop_config.json`
  - Linux: `~/.config/Claude/claude_desktop_config.json`
  - Tests use `Ctx::new`, which derives it from the fake home with the platform's relative layout.
- **`exec(keys, command)`:**
  - Unix: `CommandExt::exec`, as today.
  - Windows: spawn a child with inherited stdio, wait, exit with its code.
  - Windows command lookup: resolve `command[0]` through `PATH` × `PATHEXT`. If the match is `.cmd` or `.bat` (`npx`, `uvx` shims), run it via `cmd /C`. Without this, wrapping `npx`-based servers breaks.
- **File modes:** the mode code in `src/write.rs` moves behind `cfg(unix)`. On Windows, files keep the default user-profile ACLs (already private), and existing files keep their attributes.
- **Renames:** user-facing text that says "Keychain" uses `store_name()`. The internal module rename `keychain` → `secrets` is the builder's call. The `Value::Keychain` variant name and the JSON `kind: "keychain"` stay as they are (no format break).

### Windows environment source
- **Model:**
  - `Source::WinUser` has label `user-env`; `Source::WinSystem` has label `system-env`.
  - New `Target::Registry { scope: RegScope::{User, System} }`.
  - `Target::file()` returns `Option<&Path>`, or registry targets get their own accessor; the builder chooses. Call sites that assume a file (write checks, scan's git check, `c` copy, the "new file" label) handle registry targets.
- **Discovery:**
  - Read `HKCU\Environment` and HKLM.
  - `REG_SZ` values become `Value::Plain`.
  - `REG_EXPAND_SZ` containing `%` becomes `Value::Expansion`, shown as written and never expanded.
  - The location ids are `user-env` and `system-env`. On Windows, `user-env` is always offered as a target and is the TUI's natural default; `.zshrc` is not offered unless it exists.
- **Writes:**
  - The plan gains registry changes next to file changes: `RegChange { name, before: Option<(String, kind)>, after: Option<(String, kind)> }`.
  - Preview lines look like `user-env: NAME  old → new` (masked when secret).
  - Writes preserve the value's type. A new value containing `%...%` is written as `REG_EXPAND_SZ`; otherwise `REG_SZ`.
  - Before applying, re-read each value and abort if it changed since the preview. Same rule as files.
  - **Backup:** prior values (name, type, data) go in the same backup folder's `manifest.json` as a `registry` section. `undo` restores them (and deletes values that didn't exist before), then broadcasts.
  - After apply, broadcast `WM_SETTINGCHANGE` with `lParam="Environment"` using `SendMessageTimeoutW(HWND_BROADCAST, …, SMTO_ABORTIFHUNG, 5000ms)`. A broadcast failure is a warning, not an error.
- **Ops:**
  - `set`, `delete` and `rename` work on `user-env`.
  - Any write to `system-env` is refused ("needs admin; edit it in System Properties").
  - Plain `secure` on `user-env` is refused, pointing to `secure --into` (below).
- **Test isolation:** the env var `EIGHTCONTROL_REG_KEY` points the user source at `HKCU\Software\8control-test\Environment`. Windows tests create and delete that key, and skip the broadcast when the override is set.
- **Preview note on Windows:** "Apps started from now on see this; restart Claude Desktop, Roblox Studio, Blender or terminals that were already open."

### Secure a key into MCP servers ("move it in"): the user's choice
**Why:** on Windows, the user's MCP keys mostly sit in `user-env` (created with `setx`), and the servers inherit them, so the key isn't in any server config and plain `secure` has nothing to wrap. The user picked "move it in": the key goes to the secret store, the chosen servers get it from there, and the plaintext copy is removed.

- **New operation:** `ops::secure_into(plan, ctx, inv, var, servers: &[Location])`. One plan does all of this:
  1. Stores the value in the secret store. If the store already holds a different value, it refuses, the same as `secure` today.
  2. For each chosen MCP server, wraps it with `8control exec --key NAME`, reusing `mcp::wrap`, and `tomlfile::with_command` for Codex. If the server's `env` has a plaintext copy, that copy is removed.
  3. Removes the source variable. For `user-env` this is a registry delete, backed up.
- **Sources it accepts** are places that can't hold a secure reference themselves:
  - `user-env`
  - `settings*` (Claude Code `env`)
  - `codex-shell`
  - `.env` files stay refused, because apps read them directly.
  - Plain `secure` on those sources now points to this.
- **Servers:** any target whose `source.is_mcp()` (Claude Code, `.mcp.json`, Desktop, Codex). The user picks one or more; 8control can't know which servers inherit a variable.
- **One preview, one backup:**
  - The preview shows the store write, every file diff and the registry removal.
  - `undo` restores files and registry in one go.
  - As today, store items are not touched by undo. The preview says so.
- **CLI:** `8control secure NAME --into mcp:blender --into desktop:roblox-studio`, with `--into` repeatable. Without `--into`, a source from the list above errors with a message listing the MCP server ids.
- **TUI:** `s` on such a variable opens a checklist of MCP servers. Space toggles a server, Enter goes to the usual diff review. This is a new multi-select mode next to `Mode::Pick`.
- **`scan`:** for plaintext secrets in these sources, the hint becomes `8control secure NAME --into <server>`.
- **Tests:**
  - Integration (every OS, fake home): settings variable into two MCP servers.
  - Windows: `user-env` variable into a Desktop server, against the throwaway registry key and test store service. Checks the value was removed, both servers are wrapped, and undo restores both.

### `install` command
- `8control install [-y]` copies `current_exe()` to the per-OS location and adds the folder to the user `PATH`.
  - On Windows this is a registry write through the same plan, preview, backup and broadcast path, appended without touching the existing entries.
  - On Unix, it prints a hint if `~/.local/bin` is not on `PATH`.
  - Running it again replaces the binary. On Windows a running exe can't be overwritten; it can be renamed aside first.
- `Ctx::from_env` prefers an installed copy, which is what makes wrapped MCP commands stable.
  - macOS/Linux candidates, in order: `~/.cargo/bin/8control`, then `~/.local/bin/8control`. A Mac that already uses cargo keeps writing the same path, so macOS behaviour doesn't change.
  - Windows candidate: `%LOCALAPPDATA%\Programs\8control\8control.exe`, with the `.exe`.
  - *(my call)*
- **Wrapping refuses to run from a temporary location** *(my call)*. If no installed copy exists, a write that wraps an MCP server is refused with "run `8control install` first, so the server keeps working after you move or delete this file." This matters when the exe is run straight from `Downloads`.
- Wraps keep storing the absolute exe path, as today, so they don't depend on `PATH` order *(my call)*.
- `install` appends its folder to the end of the user `PATH` and never reorders or edits existing entries. It warns if another `8control` appears earlier on `PATH` (`where` or `which`) *(my call)*.
- `install` doesn't rewrite existing wraps that point at an older path *(my call)*.

### CI and releases: `.github/workflows/`
- **`ci.yml`, on push and PR:** a matrix of `macos-latest`, `windows-latest` and `ubuntu-latest` running `cargo test` and `cargo clippy --all-targets -- -D warnings`. Real secret-store tests run where a store exists:
  - macOS: Keychain
  - Windows: Credential Manager on the runner
  - Linux: skipped when no Secret Service is available
- **`release.yml`, on `v*` tags:** build `--release` for `x86_64-pc-windows-msvc`, `aarch64-apple-darwin` and `x86_64-unknown-linux-gnu`, and upload `8control-<target>.zip`/`.tar.gz` to the GitHub Release.
- Fix the two existing clippy warnings (`src/tui.rs` items after the test module, `src/write.rs` complex type) so `-D warnings` passes.
- Bump the version to 0.2.0 and tag `v0.2.0` once CI is green, so the user gets a downloadable `.exe`.

### README
Add a Windows section: download, run `8control install`, open a new terminal, run `8control`. Include a short "what's a user environment variable" explanation in plain words, and add the `user-env` / `system-env` rows to the location table.

## Left to the builder
- Exact crate versions and APIs (`keyring-core` and store crates, `winreg`, `windows-sys` feature flags, `arboard`).
- The module and file layout inside `src/platform/`, and whether `Target::file()` becomes `Option`.
- The wording of messages, keeping the existing tone.
- Whether `c` on a registry row copies `HKEY_CURRENT_USER\Environment` or the variable name, with the footer saying which.

## Verification
- Local (macOS): `cargo test` and clippy are clean, and `cargo check --target x86_64-pc-windows-msvc` with `x86_64-unknown-linux-gnu` added via rustup compiles. Re-run `8control list` and `scan` read-only on the Mac: same results as before, apart from wording.
- CI: all three systems green, including Windows registry tests against the throwaway key and the Windows Credential Manager round trip, plus an `exec` test that launches a `.cmd` shim and checks the variable arrives.
- Release: tagging `v0.2.0` produces a downloadable `8control-x86_64-pc-windows-msvc.zip`.
- On the user's Windows PC (manual, by the user): download the exe, run `8control install`, open a new terminal and run `8control`. Variables created earlier with `setx` should be listed under `user-env`. Add one with `a` and check that it appears in the "Edit environment variables" dialog. Run `secure --into` on a key that was set with `setx` (or press `s` and tick the Blender or Studio server). Then restart Claude Desktop and check that the server still connects and the plaintext variable is gone from the dialog.

## Calls I made (for the user to check)
- Wrapping is refused until `8control install` has run, so configs never point at a file in `Downloads`.
- macOS keeps preferring `~/.cargo/bin/8control`, so nothing changes there.
- `install` appends to `PATH` and only warns about an earlier copy; it never reorders or edits existing entries.
- `secure --into` also accepts Claude Code `settings` and Codex `codex-shell` variables, not just Windows ones.
- Linux shell-line `secure` is refused for now.
