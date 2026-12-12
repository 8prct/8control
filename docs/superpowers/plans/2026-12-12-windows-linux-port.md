# Windows and Linux port: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task by task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 8control builds, tests and runs on Windows, macOS and Linux, and on Windows it manages the user's persistent environment variables and moves their keys into MCP servers backed by Credential Manager.

**Architecture:**
- Mac-specific calls move behind `src/platform/` (secrets, clipboard, process check, Desktop path, exec), with one implementation per OS chosen by `cfg(target_os)`.
- The Windows registry environment is a new source (`user-env`, `system-env`). It goes through an `envreg` backend held in `Ctx`. The backend is the real registry on Windows, a JSON file in tests on every OS, or absent.
- Registry edits join the existing `Plan` / preview / backup / undo flow as `RegChange`s, next to file `Change`s.

**Tech stack:** Rust 2024, ratatui 0.30, clap 4, serde_json, toml_edit, plus these new crates:
- `winreg` (Windows only)
- `windows-sys` (Windows only, for `SendMessageTimeoutW`)
- `keyring-core` with `windows-native-keyring-store` (Windows) and `zbus-secret-service-keyring-store` (Linux)
- `arboard`

**Spec:** `docs/superpowers/specs/2026-12-12-windows-linux-port-design.md`

## Global constraints
- macOS behaviour is unchanged. Every existing test keeps passing; only messages that say "Keychain" may change wording.
- Registry values keep their type: `REG_EXPAND_SZ` stays `REG_EXPAND_SZ`, and `%VAR%` text is never expanded or truncated. Never shell out to `setx`, `reg` or `cmdkey`.
- Secrets never appear in argv, logs or unmasked previews.
- Tests never touch the real registry key `HKCU\Environment` or the real secret-store service `8control`:
  - Registry tests use `HKCU\Software\8control-test\Environment`, or the JSON fake.
  - Store tests use the service named by `EIGHTCONTROL_KEYCHAIN_SERVICE`, e.g. `8control-test`.
- Secret-store service is `8control`, and each item's account/user is the variable name, on every OS.
- `Value::Keychain` and the JSON `kind: "keychain"` keep their names.
- Location ids are exactly `user-env` and `system-env`. The `--into` flag is repeatable.
- Install dirs:
  - Windows: `%LOCALAPPDATA%\Programs\8control\8control.exe`
  - macOS/Linux: `~/.local/bin/8control`
- Exe candidate order on macOS/Linux: `~/.cargo/bin/8control`, then `~/.local/bin/8control`.
- CI runs `cargo clippy --all-targets -- -D warnings` and `cargo test` on `macos-latest`, `windows-latest` and `ubuntu-latest`.
- Version 0.2.0, tag `v0.2.0`.
- Every commit ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review focus
These are the input cases most likely to bite and that no single feature test covers. Each one is pinned by a test in the task named.
1. **Editing a `REG_EXPAND_SZ` value such as `Path = %USERPROFILE%\bin;C:\x`** keeps the type and the literal `%USERPROFILE%`. *(Task 4: `reg_expand_type_and_text_survive_edit`)*
2. **A value over 1024 characters (a long `Path`)** round-trips byte for byte through set, backup and undo. *(Task 4: `long_value_round_trips`)*
3. **A registry value changed by another program between the preview and the apply** aborts the write; nothing is written. *(Task 4: `registry_changed_after_preview_aborts`)*
4. **Registry names that fail `valid_name`** (for example `ProgramFiles(x86)`, or `My Var`) are still listed and can still be edited and deleted. New names are validated as before. *(Task 3 and Task 4: `odd_registry_names_listed_and_editable`)*
5. **`secure --into` a server that is already wrapped for another key, or that has a plaintext copy of the same key in its `env`:** the key is added to the existing `--key` list, and the plaintext copy is removed. *(Task 5: `secure_into_already_wrapped_server`)*

---

### Task 1: Portable platform layer (builds on all three OSes)

**Files:**
- Create: `src/platform/mod.rs`, `src/platform/macos.rs`, `src/platform/windows.rs`, `src/platform/linux.rs`
- Delete: `src/keychain.rs`, `src/clipboard.rs` (their contents move into `platform`)
- Modify: `Cargo.toml`, `src/lib.rs`, `src/write.rs` (Unix modes behind `cfg(unix)`), `src/ctx.rs` (`desktop_config`), `src/ops.rs` (`claude_running`), every `keychain::` / `clipboard::` call site in `src/cli.rs`, `src/ops.rs`, `src/tui.rs` and `tests/flow.rs`

**Interfaces:**
- Produces, in `crate::platform`:
  - `pub mod secrets { pub fn get(account: &str) -> Result<Option<String>>; pub fn set(account: &str, value: &str) -> Result<()>; pub fn delete(account: &str) -> Result<()>; pub const SERVICE: &str = "8control"; pub fn store_name() -> &'static str; }`
  - `pub fn copy_to_clipboard(text: &str) -> Result<()>`
  - `pub fn process_running(name: &str) -> bool`
  - `pub fn desktop_config_rel() -> &'static str`: the path relative to home. Windows uses `AppData\Roaming\Claude\claude_desktop_config.json`, macOS uses today's path, Linux uses `.config/Claude/claude_desktop_config.json`.

- [ ] **Step 1:** Move `src/keychain.rs` to `src/platform/macos.rs` unchanged. Implement Windows/Linux `secrets` in their files with `keyring-core` and the store crate. The service comes from `EIGHTCONTROL_KEYCHAIN_SERVICE` or `SERVICE`, and the user is the account.
  - `set` reads the value back and errors if it differs, as on macOS.
  - When there's no Secret Service, Linux returns the error `no Secret Service running; secure needs a desktop keyring`.
- [ ] **Step 2:** Replace `pbcopy` with `arboard` in `copy_to_clipboard`.
- [ ] **Step 3:** Implement `process_running`: `pgrep -x` on Unix. On Windows, run `tasklist /FI "IMAGENAME eq {name}.exe" /NH` and check that the output contains `{name}.exe`. `ops::claude_running` calls `process_running("claude")`.
- [ ] **Step 4:** `Ctx::desktop_config` returns `home.join(platform::desktop_config_rel())`.
- [ ] **Step 5:** `write.rs`:
  - Put `OpenOptionsExt`/`PermissionsExt` and every `.mode()` / `from_mode` behind `#[cfg(unix)]`.
  - On Windows, open files without a mode, and carry over the existing file's permissions with `fs::set_permissions` as today.
  - Fix the clippy `type_complexity` warning on `undo_preview` with `type UndoPreview = (PathBuf, Vec<(PathBuf, bool)>);`.
- [ ] **Step 6:** In `tui.rs`, move `diff_line` above `mod tests` (the clippy items-after-test-module warning). Messages that say "Keychain" use `platform::secrets::store_name()`.
- [ ] **Step 7:** Shell-line `secure` is refused off macOS, because the generated line calls `security`. In `ops::secure` with `Source::Shell` and `cfg(not(target_os = "macos"))`, error with "securing shell lines works on macOS only for now; on this system use `secure --into` an MCP server". Add the test `shell_secure_refused_off_macos` behind `#[cfg(not(target_os = "macos"))]` in `tests/flow.rs`.
- [ ] **Step 8:** Verify that everything builds.
  - Run: `rustup target add x86_64-pc-windows-msvc x86_64-unknown-linux-gnu`
  - Run: `cargo check --all-targets --target x86_64-pc-windows-msvc` and `cargo check --all-targets --target x86_64-unknown-linux-gnu`
  - Expected: both finish with no errors.
  - `cli.rs` `exec` may stay `cfg(unix)`, with a `cfg(windows)` stub that returns an error until Task 2.
- [ ] **Step 9:** Run `cargo test && cargo clippy --all-targets -- -D warnings` on the Mac. Expected: every existing test passes and there are no warnings.
- [ ] **Step 10:** Commit: `Move Mac-specific calls behind a platform layer`.

### Task 2: `exec` on Windows, and CI

**Files:**
- Create: `src/platform/exec.rs`, `.github/workflows/ci.yml`
- Modify: `src/cli.rs` (`exec` calls `platform::exec::run`)

**Interfaces:**
- Produces:
  - `pub fn resolve_command(name: &str, path_var: &str, pathext: &str, exists: impl Fn(&Path) -> bool) -> Option<PathBuf>` (pure; runs everywhere)
  - `pub fn run(command: &[String], env: &[(String, String)]) -> Result<std::convert::Infallible>`
- Behaviour of `run`:
  - Unix uses `CommandExt::exec`.
  - Windows spawns a child with inherited stdio and calls `std::process::exit(code)`.
  - If the resolved file ends in `.cmd` or `.bat`, Windows runs `cmd.exe /D /C <file> <args…>` with `raw_arg` quoting: each arg is wrapped in `"` and inner `"` are doubled.

- [ ] **Step 1: Failing unit tests in `src/platform/exec.rs`.**
  - `resolve_command("npx", "C:\\a;C:\\node", ".COM;.EXE;.BAT;.CMD", |p| p == Path::new("C:\\node\\npx.cmd"))` returns `Some("C:\\node\\npx.cmd")`.
  - A name that already has an extension, or is an absolute path that exists, is returned as is.
  - A missing name returns `None`.
  - On Unix, `path_var` is split on `:` and `pathext` is ignored. Tests pass the separator through `cfg`.
- [ ] **Step 2:** Run `cargo test platform::exec`. Expected: FAIL (not defined).
- [ ] **Step 3:** Implement `resolve_command` and `run`.
- [ ] **Step 4:** Run `cargo test`. Expected: PASS.
- [ ] **Step 5:** Add a Windows-only integration test, `exec_runs_cmd_shims`, in `tests/flow.rs` behind `#[cfg(windows)]`.
  - Write `shim.cmd` containing `@echo %MY_KEY%` into a temp dir and prepend that dir to `PATH` for the child.
  - Store `MY_KEY` with `EIGHTCONTROL_KEYCHAIN_SERVICE=8control-test`.
  - Run the `8control` bin with `exec --key MY_KEY -- shim`. Assert that stdout trims to the value, then delete the item.
- [ ] **Step 6:** Write `ci.yml`: on `push` and `pull_request`, a matrix of `[macos-latest, windows-latest, ubuntu-latest]` with `dtolnay/rust-toolchain@stable` and `Swatinem/rust-cache`, running `cargo clippy --all-targets -- -D warnings` then `cargo test`.
  - On Ubuntu, the Keychain round-trip test skips itself when `secrets::set` returns the "no Secret Service" error. Change `secure_and_unsecure_with_keychain` and `codex_server_secure_and_unsecure` to return early in that case.
- [ ] **Step 7:** Commit, push, then check CI with `gh run watch --exit-status`. Expected: all three jobs green.
- [ ] **Step 8:** Commit message: `Run exec on Windows through PATHEXT, and test on three OSes in CI`.

### Task 3: Registry environment source (read)

**Files:**
- Create: `src/envreg.rs`
- Modify: `src/model.rs`, `src/ctx.rs`, `src/discover.rs`, `src/cli.rs`/`src/tui.rs`/`src/scan.rs`/`src/ops.rs` (call sites of `Target::file()`), `Cargo.toml` (`winreg`, target-specific)
- Test: `tests/flow.rs`

**Interfaces:**
- Produces, in `envreg`:
  - `pub struct RegValue { pub data: String, pub expand: bool }` (Serialize, Deserialize, Clone, PartialEq, Debug)
  - `pub enum RegScope { User, System }`
  - `pub enum Backend { None, Native { user_key: String }, Fake(PathBuf) }`
    - `Native.user_key` defaults to `"Environment"`.
    - `Fake` is a JSON file shaped like `{"user": {NAME: RegValue}, "system": {…}}`.
  - `pub fn read(b: &Backend, s: RegScope) -> Result<Vec<(String, RegValue)>>` (`None` gives an empty list)
  - `pub fn get(b: &Backend, name: &str) -> Result<Option<RegValue>>` (user scope)
  - `pub fn put(b: &Backend, name: &str, v: Option<&RegValue>) -> Result<()>` (user scope; `None` deletes)
  - `pub fn broadcast(b: &Backend)`: a no-op unless `Native` with `user_key == "Environment"`. Warnings go to stderr. The implementation is Task 4.
- Model and context changes:
  - `Ctx.registry: envreg::Backend`. `Ctx::new` sets `None`. `Ctx::from_env` sets `Native { user_key: "Environment" }` on Windows and `None` elsewhere.
  - `Source::WinUser` ("user-env") and `Source::WinSystem` ("system-env").
  - `Target::Registry { scope: RegScope }`.
  - `Target::file(&self) -> Option<&Path>`, plus `Target::place(&self, ctx: &Ctx) -> String`: `~/…` for files, `HKEY_CURRENT_USER\Environment` / `HKEY_LOCAL_MACHINE\…\Environment` for the registry.

- [ ] **Step 1: Failing test `registry_vars_are_listed`.**
  - Set `ctx.registry = Backend::Fake(tmp/reg.json)` with:
    - user: `{"ROBLOX_KEY": {"data": "rbx-abcdefghijklmnopqrstuv", "expand": false}, "Path": {"data": "%USERPROFILE%\\bin", "expand": true}, "My Var": {"data": "1", "expand": false}}`
    - system: `{"ProgramFiles(x86)": {"data": "C:\\PF", "expand": false}}`
  - Assert:
    - `ROBLOX_KEY@user-env` is a plaintext secret with source `WinUser`.
    - `Path@user-env` is `Value::Expansion("%USERPROFILE%\\bin")`.
    - `My Var@user-env` and `ProgramFiles(x86)@system-env` are listed.
    - `user-env` and `system-env` are both in `targets`.
  - When `registry` is `Backend::None`, neither id appears (the macOS default).
- [ ] **Step 2:** Run `cargo test registry_vars_are_listed`. Expected: FAIL.
- [ ] **Step 3:** Implement `envreg` (the `Fake` and `None` backends work everywhere; `Native` is `cfg(windows)` with `winreg`, reading `REG_SZ` and `REG_EXPAND_SZ` and skipping other types) and the model fields.
  - `discover` adds the two locations when the backend isn't `None`.
  - On Windows (`cfg(windows)`), `.zshrc` is only a target when it exists; it's no longer always offered.
  - A value with `expand && data.contains('%')` becomes `Value::Expansion`.
  - Update the `Target::file()` call sites:
    - The "new file" label only applies to files.
    - `scan`'s git check skips non-files.
    - `path` / `c` on a registry row copies the variable name, and the footer says `Copied NAME (Windows user variable, no file)`.
    - `import`'s "already scanned" check compares `file()`.
- [ ] **Step 4:** Add a Windows-only test, `native_registry_reads_test_key`: create `HKCU\Software\8control-test\Environment` with one `REG_SZ` and one `REG_EXPAND_SZ`, read it through `Backend::Native { user_key: "Software\\8control-test\\Environment" }`, and delete the key afterwards.
- [ ] **Step 5:** Run `cargo test`. Expected: PASS on the Mac; CI is green after pushing.
- [ ] **Step 6:** Commit: `List Windows user and system environment variables`.

### Task 4: Registry writes with preview, backup, undo and broadcast

**Files:**
- Modify: `src/ops.rs` (`Plan`, `set`, `delete`, `rename`, `secure`), `src/write.rs` (manifest, undo), `src/envreg.rs` (`broadcast`), `src/cli.rs` (undo output), `Cargo.toml` (`windows-sys`, features `Win32_UI_WindowsAndMessaging` and `Win32_Foundation`)
- Test: `tests/flow.rs`

**Interfaces:**
- Consumes: `envreg::{get, put, broadcast, RegValue}` from Task 3.
- Produces:
  - `pub struct RegChange { pub name: String, pub before: Option<RegValue>, pub after: Option<RegValue> }`, stored in `Plan.reg_changes: Vec<RegChange>`.
  - `write::apply(ctx, &changes, &reg_changes) -> Result<Option<PathBuf>>`. The manifest gains `registry: Vec<RegChange>`, `#[serde(default)]` so old backups still load.
  - Preview lines use the format `user-env: NAME  <before|(none)> → <after|(deleted)>`, masked through `mask_text`.

- [ ] **Step 1: Failing tests, all against `Backend::Fake`.**
  - `registry_set_rename_delete_undo`: add `BLENDER_PORT=9876`, rename it to `BLENDER_MCP_PORT`, delete `My Var` (rename and delete in one plan), then `undo`. The fake file then equals the original. Undo reports `user-env`.
  - `reg_expand_type_and_text_survive_edit`: setting `Path` to `%USERPROFILE%\bin;C:\x` keeps `expand: true` and the literal text. A new value `A=%TEMP%\x` is written with `expand: true`; `B=plain` with `expand: false`.
  - `long_value_round_trips`: a 5000-character value survives set and undo byte for byte.
  - `registry_changed_after_preview_aborts`: build the plan, change the fake file, then `apply` errors with "changed … after the preview" and the file is unchanged.
  - `odd_registry_names_listed_and_editable`: editing and deleting `My Var` works. `ops::set` with a new name `My Other` still fails `check_name`.
  - `system_env_and_secure_refused`: `set` on `system-env` errors with "needs admin". `secure` on `ROBLOX_KEY@user-env` errors and mentions `--into`.
  - `preview_masks_registry_secret`: the preview of a set on `ROBLOX_KEY` doesn't contain the value.
- [ ] **Step 2:** Run `cargo test registry_`. Expected: FAIL.
- [ ] **Step 3:** Implement.
  - Add `Target::Registry` arms in `ops::{set, delete, rename}`.
  - `check_name` only runs when there's no existing value.
  - Type rule: keep the existing `expand`; a new value is `expand = data.contains('%')`.
  - `Plan::apply` order: secret-store sets, then a stale check on files and registry, then backup, then file writes, then registry `put`s, then one `broadcast`, then secret-store deletes.
  - `undo` restores registry entries (re-putting `before`) after the files, then broadcasts.
  - Windows preview note: "Apps started from now on see this; restart Claude Desktop, Roblox Studio, Blender or terminals that were already open."
- [ ] **Step 4:** Implement `broadcast` on Windows: `SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, 0, "Environment\0" as UTF-16, SMTO_ABORTIFHUNG, 5000, null)`. A failure prints a warning and doesn't return an error.
- [ ] **Step 5:** Add a Windows-only `native_registry_write_round_trip` against the test key, covering set, undo and delete key. It must not broadcast; that's guaranteed because `user_key != "Environment"`.
- [ ] **Step 6:** Run `cargo test && cargo clippy --all-targets -- -D warnings`. Expected: PASS. Push; CI green.
- [ ] **Step 7:** Commit: `Edit Windows user variables with preview, backup and undo`.

### Task 5: `secure --into` (move a key into MCP servers)

**Files:**
- Modify: `src/ops.rs`, `src/cli.rs` (`Secure` gains `#[arg(long = "into")] into: Vec<String>`), `src/scan.rs`/`src/cli.rs` (hint)
- Test: `tests/flow.rs`

**Interfaces:**
- Consumes: `mcp::wrap`, `tomlfile::with_command`, `Plan::edit_json` / `edit_toml`, `release_keychain`, `RegChange`.
- Produces:
  - `pub fn secure_into(plan: &mut Plan, ctx: &Ctx, inv: &Inventory, var: &EnvVar, servers: &[Location]) -> Result<()>`
  - `pub fn movable(var: &EnvVar) -> bool`: true for a plaintext value in `WinUser`, `ClaudeSettings` or `CodexShell`.

- [ ] **Step 1: Failing tests, using the fake home and the test store service.**
  - `secure_into_two_servers`: `ANTHROPIC_API_KEY@settings` into `mcp:github` and `desktop:notes`.
    - The store holds the value.
    - Both servers are wrapped with `--key ANTHROPIC_API_KEY`.
    - `settings.json` `env` no longer has the key.
    - Both servers list it as `Value::Keychain`.
    - `undo` restores all three files.
    - Clean up the store item.
  - `secure_into_already_wrapped_server`: wrap `mcp:github` for `GITHUB_TOKEN` first, put a plaintext `ANTHROPIC_API_KEY` in its `env`, then `secure_into` that server. The args become `["exec","--key","GITHUB_TOKEN","--key","ANTHROPIC_API_KEY","--",…]` and the plaintext copy is gone.
  - `secure_into_from_user_env`: with the fake registry, `ROBLOX_KEY@user-env` into `codex:linear`. The registry value is removed, the Codex server is wrapped, and undo restores both.
  - `secure_into_refusals`:
    - A source of `dotenv` errors.
    - An empty `servers` errors and lists the MCP ids.
    - A non-MCP server errors.
    - A store holding a different value errors.
- [ ] **Step 2:** Run `cargo test secure_into`. Expected: FAIL.
- [ ] **Step 3:** Implement, reusing the store write and wrap logic in `ops::secure`. Remove the source with the same code path as `ops::delete`. Plain `secure` on a `movable` var errors with ``use `8control secure NAME --into <server>`; MCP servers here: …``.
- [ ] **Step 4:** CLI: `secure NAME --into ID…` resolves each id with `resolve_target`, requiring `source.is_mcp()`, then runs `finish`. The `scan` hint for `movable` plaintext secrets becomes `8control secure NAME --into <server>`.
- [ ] **Step 5:** Run `cargo test && cargo clippy --all-targets -- -D warnings`. Expected: PASS.
- [ ] **Step 6:** Commit: `Add secure --into to move a key into MCP servers`.

### Task 6: TUI checklist for `secure --into`

**Files:**
- Modify: `src/tui.rs`

**Interfaces:**
- Consumes: `ops::{secure_into, movable}`.
- Produces: `Mode::Check { var: EnvVar, servers: Vec<Location>, picked: Vec<bool>, state: ListState }`.

- [ ] **Step 1: Failing TUI test `s_on_settings_var_opens_server_checklist`.** In a temp home with `settings.json` holding a secret and `.claude.json` holding two MCP servers:
  - `s` opens `Mode::Check`.
  - `Space` on row 0, then `j`, then `Space`, then `Enter` opens `Mode::Confirm`, whose text contains both server ids.
  - `Enter` with nothing ticked shows the error "Tick at least one server".
  - Use the fake clipboard pattern already in the tests; no store writes happen before `y`.
- [ ] **Step 2:** Run `cargo test tui::`. Expected: FAIL.
- [ ] **Step 3:** Implement the mode, drawing it like `Mode::Pick` with `[x]` / `[ ]` and the bottom title ` Space tick · Enter review · Esc cancel `. Add `s` help text: "secure (for user/settings vars: choose MCP servers)".
- [ ] **Step 4:** Run `cargo test`. Expected: PASS.
- [ ] **Step 5:** Commit: `Choose MCP servers for secure --into in the TUI`.

### Task 7: `install`, and refusing to wrap from a temporary copy

**Files:**
- Modify: `src/ctx.rs` (exe candidates, `installed: bool`), `src/cli.rs` (`Install { #[command(flatten)] w: ConfirmOpts }`), `src/ops.rs` (wrap guard; `install` plan), `src/platform/mod.rs` (`install_dir(home)`)
- Test: `tests/flow.rs`

**Interfaces:**
- Produces:
  - `Ctx.installed: bool`: true when `exe` is one of the candidates. `Ctx::new` sets it to true.
  - `pub fn platform::install_dir(home: &Path) -> PathBuf`
  - `pub fn ops::install(plan: &mut Plan, ctx: &Ctx, src: &Path) -> Result<()>`
- Candidates, in order:
  - macOS/Linux: `~/.cargo/bin/8control`, then `~/.local/bin/8control`
  - Windows: `%LOCALAPPDATA%\Programs\8control\8control.exe`, derived as `home/AppData/Local/Programs/8control/8control.exe`

- [ ] **Step 1: Failing tests.**
  - `wrap_refused_when_not_installed`: with `ctx.installed = false`, `secure` on `GITHUB_TOKEN@mcp:github` errors, and the message contains `8control install`.
  - `install_plan_appends_path`: with the fake registry user `Path = "C:\\a;%USERPROFILE%\\b"` (expand), the install plan's registry change is `Path = "C:\\a;%USERPROFILE%\\b;<install_dir>"` with `expand` still true. Running it a second time adds nothing more.
  - On Unix: with the fake backend set to `None`, the plan adds no registry change, and `install` prints the `~/.local/bin` hint when that folder isn't on `PATH` (test the hint function separately: `path_hint(path_var, dir) -> Option<String>`).
- [ ] **Step 2:** Run `cargo test install`. Expected: FAIL.
- [ ] **Step 3:** Implement:
  - The binary isn't text, so it's not a file `Change`. `cli` copies it after the plan is confirmed.
    - Windows: rename an existing target to `8control.old.exe` first, then `fs::copy`.
    - Unix: `fs::copy`, then set mode `0o755`.
  - The plan only carries the `Path` `RegChange` and the summary line `copy 8control to <dir>`.
  - It warns if another `8control` appears earlier on `PATH` (check with `platform::exec::resolve_command`).
- [ ] **Step 4:** Run `cargo test && cargo clippy --all-targets -- -D warnings`. Expected: PASS. Push; CI green.
- [ ] **Step 5:** Commit: `Add install, and keep wrapped servers off temporary copies`.

### Task 8: Release workflow, README, v0.2.0

**Files:**
- Create: `.github/workflows/release.yml`
- Modify: `README.md`, `Cargo.toml` (`version = "0.2.0"`)

- [ ] **Step 1:** Write `release.yml`: on `push: tags: ['v*']`, a matrix of:
  - `x86_64-pc-windows-msvc` on `windows-latest`, zipped to `8control-x86_64-pc-windows-msvc.zip`
  - `aarch64-apple-darwin` on `macos-latest`, packaged as `.tar.gz`
  - `x86_64-unknown-linux-gnu` on `ubuntu-latest`, packaged as `.tar.gz`

  Each job builds `cargo build --release --target …` and uploads with `softprops/action-gh-release`.
- [ ] **Step 2:** README:
  - Add a "Windows" section: download the zip from Releases, unzip, double-click or run `8control.exe install`, open a new terminal, run `8control`.
  - Explain in plain words what a "user environment variable" is (the persistent kind that `setx` and the "Edit environment variables" dialog make, and that new apps see).
  - Show the Blender/Roblox Studio flow: press `s` on the key and tick the servers.
  - Add the `user-env` and `system-env` rows to the location table, and `secure --into` and `install` to the command list.
- [ ] **Step 3:** Bump the version, run `cargo test`, commit `Release 0.2.0`, push, and wait for CI to be green.
- [ ] **Step 4:** Run `git tag v0.2.0 && git push origin v0.2.0`, then `gh run watch --exit-status` on the release run.
  - Expected: `gh release view v0.2.0` lists the three archives.

## Verification (whole branch)
- On the Mac: `cargo test`, clippy and `cargo check --target` for Windows and Linux are clean.
- On the Mac, read-only: `8control list` and `scan` give the same variables as before this work.
- CI: green on three OSes.
- The v0.2.0 release has the Windows zip.
- Manual, on the user's PC: the checklist from the spec's Verification section.
