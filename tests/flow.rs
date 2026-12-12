//! End-to-end tests against a fake home folder. Real files are never touched;
//! Keychain tests use the throwaway service `8control-test`.

use eightcontrol::ctx::Ctx;
use eightcontrol::discover::{Inventory, discover};
use eightcontrol::model::{EnvVar, Source, Value};
use eightcontrol::ops::{self, Plan};
use eightcontrol::platform::secrets;
use eightcontrol::{envreg, write};
use serde_json::{Value as J, json};
use std::fs;
use std::path::{Path, PathBuf};

struct Home {
    _dir: tempfile::TempDir,
    ctx: Ctx,
    proj: PathBuf,
}

fn put(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}

fn read_json(p: &Path) -> J {
    serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
}

fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let h = dir.path().canonicalize().unwrap();
    let proj = h.join("code/app");
    fs::create_dir_all(&proj).unwrap();
    put(&h.join(".claude/settings.json"), &serde_json::to_string_pretty(&json!({
        "model": "opus", "env": {"DEBUG": "1", "ANTHROPIC_API_KEY": "sk-ant-api03-abcdefghijklmnop"}
    })).unwrap());
    put(&h.join(".claude.json"), &serde_json::to_string_pretty(&json!({
        "numStartups": 3,
        "mcpServers": {
            "github": {"type": "stdio", "command": "npx", "args": ["-y", "server-github"],
                       "env": {"GITHUB_TOKEN": "ghp_abcdefghijklmnopqrstuvwxyz"}},
            "remote": {"type": "http", "url": "https://example.com/mcp"}
        },
        "projects": { proj.to_str().unwrap(): {"mcpServers": {"db": {"command": "db-mcp", "env": {"DB_URL": "x"}}}} }
    })).unwrap());
    put(&proj.join(".mcp.json"), r#"{"mcpServers":{"fs":{"command":"fs-mcp","env":{"ROOT":"${HOME}/x"}}}}"#);
    put(&h.join(eightcontrol::platform::desktop_config_rel()),
        r#"{"mcpServers":{"notes":{"command":"/usr/local/bin/notes","args":[],"env":{"NOTES_TOKEN":"abc"}}}}"#);
    put(&h.join(".zshrc"), "# my rc\nexport PATH=\"$HOME/bin:$PATH\"\nexport OPENAI_API_KEY='sk-proj-abcdefghijkl'\nalias ll='ls -l'\n");
    put(&proj.join(".env"), "PORT=3000\nSTRIPE_KEY=sk_test_abcdefghijklmn\n");
    put(&h.join(".codex/config.toml"), CODEX);
    let ctx = Ctx::new(h.clone(), proj.clone(), PathBuf::from("/opt/bin/8control"));
    Home { _dir: dir, ctx, proj }
}

const CODEX: &str = r#"# Codex settings
model = "gpt-5"

[mcp_servers.linear]
command = "npx"
args = ["-y", "linear-mcp"] # pinned
env_vars = ["LINEAR_ORG"]

[mcp_servers.linear.env]
LINEAR_API_KEY = "lin_api_abcdefghijklmnopqrstuvwxyz" # rotate me
LOG = "1"

[mcp_servers.remote]
url = "https://example.com/mcp"

[shell_environment_policy]
inherit = "core"
set = { CI = "1" }

[projects."/tmp/x"]
trust_level = "trusted"
"#;

/// Point the secret store at the throwaway service. False (skip the test)
/// when this machine has no store, such as Linux CI without a desktop keyring.
fn test_store() -> bool {
    // Every test sets the same value, so parallel tests agree.
    unsafe { std::env::set_var("EIGHTCONTROL_KEYCHAIN_SERVICE", "8control-test") };
    match secrets::delete("8CONTROL_PROBE") {
        Ok(()) => true,
        Err(e) if e.to_string().contains("no Secret Service") => {
            eprintln!("skipping: {e}");
            false
        }
        Err(e) => panic!("{e:#}"),
    }
}

fn find<'a>(inv: &'a Inventory, name: &str, loc: &str) -> &'a EnvVar {
    inv.at(loc, name).unwrap_or_else(|| panic!("{name} not found in {loc}"))
}

fn apply(h: &Home, f: impl FnOnce(&mut Plan, &Inventory) -> anyhow::Result<()>) -> Inventory {
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    f(&mut plan, &inv).unwrap();
    plan.apply(&h.ctx).unwrap();
    discover(&h.ctx)
}

#[test]
fn discovers_every_source() {
    let h = home();
    let inv = discover(&h.ctx);
    assert!(inv.warnings.is_empty(), "{:?}", inv.warnings);
    let got: Vec<(String, String)> = inv.vars.iter().map(|v| (v.name.clone(), v.loc.id.clone())).collect();
    for (name, loc) in [
        ("DEBUG", "settings"),
        ("ANTHROPIC_API_KEY", "settings"),
        ("GITHUB_TOKEN", "mcp:github"),
        ("DB_URL", "mcp:db@~/code/app"),
        ("ROOT", "project-mcp:fs@~/code/app"),
        ("NOTES_TOKEN", "desktop:notes"),
        ("PATH", "shell:.zshrc"),
        ("OPENAI_API_KEY", "shell:.zshrc"),
        ("PORT", "dotenv:.env@~/code/app"),
        ("STRIPE_KEY", "dotenv:.env@~/code/app"),
        ("LINEAR_API_KEY", "codex:linear"),
        ("LOG", "codex:linear"),
        ("LINEAR_ORG", "codex:linear"),
        ("CI", "codex-shell"),
    ] {
        assert!(got.contains(&(name.into(), loc.into())), "missing {name} @ {loc}: {got:?}");
    }
    assert_eq!(inv.vars.len(), 14);
    assert!(find(&inv, "GITHUB_TOKEN", "mcp:github").plaintext_secret());
    assert!(!find(&inv, "DEBUG", "settings").secret);
    assert!(matches!(find(&inv, "ROOT", "project-mcp:fs@~/code/app").value, Value::Expansion(_)));
    // The HTTP server takes no env, so it is not a target.
    assert!(!inv.targets.iter().any(|t| t.id.contains("remote")));
    // Specs without @scope match the current project.
    let t = inv.targets.iter().filter(|t| t.matches("dotenv", &h.ctx.cwd)).count();
    assert_eq!(t, 1);
}

#[test]
fn set_rename_delete_keep_the_rest_of_the_file() {
    let h = home();
    let settings = h.ctx.claude_dir().join("settings.json");
    let inv = apply(&h, |p, inv| {
        let loc = inv.targets.iter().find(|t| t.id == "settings").unwrap();
        ops::set(p, loc, "NEW_VAR", "hello", None)?;
        let d = find(inv, "DEBUG", "settings");
        ops::set(p, &d.loc, "DEBUG", "0", Some(&d.value))
    });
    let j = read_json(&settings);
    assert_eq!(j["model"], "opus");
    assert_eq!(j["env"], json!({"DEBUG": "0", "ANTHROPIC_API_KEY": "sk-ant-api03-abcdefghijklmnop", "NEW_VAR": "hello"}));
    // Key order is kept.
    let keys: Vec<&String> = j["env"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["DEBUG", "ANTHROPIC_API_KEY", "NEW_VAR"]);

    let inv = apply(&h, |p, _| ops::rename(p, &inv, find(&inv, "DEBUG", "settings"), "VERBOSE"));
    let keys: Vec<String> = read_json(&settings)["env"].as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["VERBOSE", "ANTHROPIC_API_KEY", "NEW_VAR"]);

    apply(&h, |p, _| {
        ops::delete(p, &inv, find(&inv, "PORT", "dotenv:.env@~/code/app"))?;
        ops::delete(p, &inv, find(&inv, "OPENAI_API_KEY", "shell:.zshrc"))
    });
    assert_eq!(fs::read_to_string(h.proj.join(".env")).unwrap(), "STRIPE_KEY=sk_test_abcdefghijklmn\n");
    assert_eq!(
        fs::read_to_string(h.ctx.home.join(".zshrc")).unwrap(),
        "# my rc\nexport PATH=\"$HOME/bin:$PATH\"\nalias ll='ls -l'\n"
    );

    // New shell vars go into the managed block.
    apply(&h, |p, inv| {
        let loc = inv.targets.iter().find(|t| t.id == "shell:.zshrc").unwrap();
        ops::set(p, loc, "GREETING", "hi there", None)
    });
    assert!(fs::read_to_string(h.ctx.home.join(".zshrc")).unwrap().ends_with(
        "\n# >>> 8control >>>\nexport GREETING='hi there'\n# <<< 8control <<<\n"
    ));
}

#[test]
fn backups_and_undo() {
    let h = home();
    let env = h.proj.join(".env");
    let before = fs::read_to_string(&env).unwrap();
    let local = h.ctx.claude_dir().join("settings.local.json");
    assert!(!local.exists());
    apply(&h, |p, inv| {
        let d = find(inv, "PORT", "dotenv:.env@~/code/app");
        ops::set(p, &d.loc, "PORT", "8080", Some(&d.value))?;
        let loc = inv.targets.iter().find(|t| t.id == "settings.local").unwrap();
        ops::set(p, loc, "X", "1", None)
    });
    assert!(fs::read_to_string(&env).unwrap().contains("PORT=8080"));
    assert!(local.exists());
    let restored = write::undo(&h.ctx).unwrap();
    assert_eq!(restored.len(), 2);
    assert_eq!(fs::read_to_string(&env).unwrap(), before);
    assert!(!local.exists(), "a file 8control created is removed by undo");
    assert!(write::undo(&h.ctx).is_err(), "nothing left to undo");
}

#[test]
fn refuses_to_write_over_a_file_changed_after_the_preview() {
    let h = home();
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let d = find(&inv, "PORT", "dotenv:.env@~/code/app");
    ops::set(&mut plan, &d.loc, "PORT", "1", Some(&d.value)).unwrap();
    put(&h.proj.join(".env"), "PORT=2\n");
    assert!(plan.apply(&h.ctx).is_err());
    assert_eq!(fs::read_to_string(h.proj.join(".env")).unwrap(), "PORT=2\n");
}

#[test]
fn preview_masks_secrets() {
    let h = home();
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let v = find(&inv, "GITHUB_TOKEN", "mcp:github");
    ops::set(&mut plan, &v.loc, "GITHUB_TOKEN", "ghp_NEWNEWNEWNEWNEWNEWNEW1234", Some(&v.value)).unwrap();
    let text = plan.preview(&h.ctx);
    assert!(!text.contains("ghp_NEWNEWNEWNEWNEWNEWNEW1234"), "{text}");
    assert!(!text.contains("ghp_abcdefghijklmnopqrstuvwxyz"), "{text}");
    assert!(text.contains("GITHUB_TOKEN"));
}

#[test]
fn settings_and_dotenv_cannot_be_secured() {
    let h = home();
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let e = ops::secure(&mut plan, &h.ctx, find(&inv, "ANTHROPIC_API_KEY", "settings")).unwrap_err();
    assert!(e.to_string().contains("literal values"));
    assert!(ops::secure(&mut plan, &h.ctx, find(&inv, "STRIPE_KEY", "dotenv:.env@~/code/app")).is_err());
}

/// Uses the real Keychain under service `8control-test`, and cleans up.
#[test]
fn secure_and_unsecure_mcp_server() {
    if !test_store() {
        return;
    }
    secrets::delete("GITHUB_TOKEN").unwrap();
    let h = home();
    let cj = h.ctx.claude_json();
    let original = read_json(&cj);

    // MCP server: value moves to the store and the command is wrapped.
    let inv = apply(&h, |p, inv| ops::secure(p, &h.ctx, find(inv, "GITHUB_TOKEN", "mcp:github")));
    let srv = &read_json(&cj)["mcpServers"]["github"];
    assert_eq!(srv["command"], "/opt/bin/8control");
    assert_eq!(srv["args"], json!(["exec", "--key", "GITHUB_TOKEN", "--", "npx", "-y", "server-github"]));
    assert_eq!(srv["env"], json!({}));
    assert_eq!(secrets::get("GITHUB_TOKEN").unwrap().as_deref(), Some("ghp_abcdefghijklmnopqrstuvwxyz"));
    let v = find(&inv, "GITHUB_TOKEN", "mcp:github");
    assert_eq!(v.value, Value::Keychain);
    assert_eq!(v.loc.source, Source::ClaudeMcp);

    // exec puts the value in the child's environment (Windows: exec_runs_cmd_shims).
    #[cfg(unix)]
    {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_8control"))
            .env("EIGHTCONTROL_KEYCHAIN_SERVICE", "8control-test")
            .args(["exec", "--key", "GITHUB_TOKEN", "--", "printenv", "GITHUB_TOKEN"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ghp_abcdefghijklmnopqrstuvwxyz");
    }

    // Unsecure puts it back and removes the store item.
    apply(&h, |p, _| ops::unsecure(p, &inv, find(&inv, "GITHUB_TOKEN", "mcp:github")));
    assert_eq!(read_json(&cj), original);
    assert_eq!(secrets::get("GITHUB_TOKEN").unwrap(), None);
}

/// Shell lines read the Keychain through macOS's `security`.
#[cfg(target_os = "macos")]
#[test]
fn secure_and_unsecure_shell_line() {
    if !test_store() {
        return;
    }
    secrets::delete("OPENAI_API_KEY").unwrap();
    let h = home();

    let inv = apply(&h, |p, inv| ops::secure(p, &h.ctx, find(inv, "OPENAI_API_KEY", "shell:.zshrc")));
    let rc = fs::read_to_string(h.ctx.home.join(".zshrc")).unwrap();
    assert!(rc.contains("export OPENAI_API_KEY=\"$(security find-generic-password -s 8control -a OPENAI_API_KEY -w 2>/dev/null)\""), "{rc}");
    assert!(!rc.contains("sk-proj"));
    assert_eq!(find(&inv, "OPENAI_API_KEY", "shell:.zshrc").value, Value::Keychain);

    // Updating a Keychain-backed var changes the Keychain, not the file.
    let rc_before = rc.clone();
    let inv = apply(&h, |p, inv| {
        let v = find(inv, "OPENAI_API_KEY", "shell:.zshrc");
        ops::set(p, &v.loc, "OPENAI_API_KEY", "sk-proj-rotated12345", Some(&v.value))
    });
    assert_eq!(fs::read_to_string(h.ctx.home.join(".zshrc")).unwrap(), rc_before);
    assert_eq!(secrets::get("OPENAI_API_KEY").unwrap().as_deref(), Some("sk-proj-rotated12345"));

    apply(&h, |p, _| ops::unsecure(p, &inv, find(&inv, "OPENAI_API_KEY", "shell:.zshrc")));
    assert!(fs::read_to_string(h.ctx.home.join(".zshrc")).unwrap().contains("export OPENAI_API_KEY=sk-proj-rotated12345"));
    assert_eq!(secrets::get("OPENAI_API_KEY").unwrap(), None);
}

#[test]
fn codex_config_is_found_and_edited_in_place() {
    let h = home();
    let inv = discover(&h.ctx);
    assert!(inv.warnings.is_empty(), "{:?}", inv.warnings);
    let key = find(&inv, "LINEAR_API_KEY", "codex:linear");
    assert_eq!(key.loc.source, Source::CodexMcp);
    assert!(key.plaintext_secret());
    assert_eq!(find(&inv, "LINEAR_ORG", "codex:linear").value, Value::Expansion("${LINEAR_ORG}".into()));
    assert_eq!(find(&inv, "CI", "codex-shell").value, Value::Plain("1".into()));
    assert!(inv.targets.iter().all(|t| t.id != "codex:remote"), "http servers take no env");

    let cfg = h.ctx.codex_config();
    let inv = apply(&h, |p, inv| {
        let loc = &find(inv, "LOG", "codex:linear").loc;
        ops::set(p, loc, "LOG", "2", Some(&Value::Plain("1".into())))?;
        ops::set(p, loc, "NEW_ONE", "x", None)?;
        ops::rename(p, inv, find(inv, "CI", "codex-shell"), "IS_CI")?;
        ops::delete(p, inv, find(inv, "LINEAR_ORG", "codex:linear"))
    });
    let got = fs::read_to_string(&cfg).unwrap();
    let want = CODEX
        .replace("LOG = \"1\"\n", "LOG = \"2\"\nNEW_ONE = \"x\"\n")
        .replace("env_vars = [\"LINEAR_ORG\"]", "env_vars = []")
        .replace("set = { CI = \"1\" }", "set = { IS_CI = \"1\" }");
    assert_eq!(got, want);
    assert!(inv.at("codex:linear", "LINEAR_ORG").is_none());
    assert_eq!(find(&inv, "IS_CI", "codex-shell").value, Value::Plain("1".into()));

    // shell_environment_policy takes literals only.
    let mut plan = Plan::default();
    let err = ops::secure(&mut plan, &h.ctx, find(&inv, "IS_CI", "codex-shell")).unwrap_err();
    assert!(err.to_string().contains("literal values"), "{err}");
}

/// Uses the real Keychain under service `8control-test`, and cleans up.
#[test]
fn codex_server_secure_and_unsecure() {
    if !test_store() {
        return;
    }
    secrets::delete("LINEAR_API_KEY").unwrap();
    let h = home();
    let cfg = h.ctx.codex_config();

    let inv = apply(&h, |p, inv| ops::secure(p, &h.ctx, find(inv, "LINEAR_API_KEY", "codex:linear")));
    let got = fs::read_to_string(&cfg).unwrap();
    assert!(got.contains(r#"command = "/opt/bin/8control""#), "{got}");
    assert!(got.contains(r#"args = ["exec", "--key", "LINEAR_API_KEY", "--", "npx", "-y", "linear-mcp"]"#), "{got}");
    assert!(!got.contains("lin_api_"), "{got}");
    assert!(got.starts_with("# Codex settings\n") && got.contains("[projects.\"/tmp/x\"]"), "{got}");
    assert_eq!(secrets::get("LINEAR_API_KEY").unwrap().as_deref(), Some("lin_api_abcdefghijklmnopqrstuvwxyz"));
    assert_eq!(find(&inv, "LINEAR_API_KEY", "codex:linear").value, Value::Keychain);

    apply(&h, |p, inv| ops::unsecure(p, inv, find(inv, "LINEAR_API_KEY", "codex:linear")));
    let got = fs::read_to_string(&cfg).unwrap();
    assert!(got.contains(r#"command = "npx""#) && got.contains(r#"args = ["-y", "linear-mcp"]"#), "{got}");
    assert!(got.contains(r#"LINEAR_API_KEY = "lin_api_abcdefghijklmnopqrstuvwxyz""#), "{got}");
    assert_eq!(secrets::get("LINEAR_API_KEY").unwrap(), None);
}

#[test]
fn finds_key_files_outside_projects() {
    let h = home();
    let home = &h.ctx.home;
    put(&home.join(".config/router/env"), "OPENROUTER_API_KEY=sk-or-v1-abcdefghijklmnopqrstuvwxyz\n");
    put(&home.join(".config/router/.env.example"), "OPENROUTER_API_KEY=\n");
    put(&home.join(".config/other/settings.json"), "{}");
    put(&home.join(".tool.env"), "export TOOL_TOKEN=abc\n");
    put(&h.proj.join(".env.production"), "API_URL=https://example.com\n");
    put(&h.proj.join(".env.example"), "API_URL=\n");
    let inv = discover(&h.ctx);
    assert!(inv.warnings.is_empty(), "{:?}", inv.warnings);
    let key = find(&inv, "OPENROUTER_API_KEY", "dotenv:~/.config/router/env");
    assert!(key.plaintext_secret());
    assert_eq!(key.loc.source, Source::Dotenv);
    find(&inv, "TOOL_TOKEN", "dotenv:~/.tool.env");
    find(&inv, "API_URL", "dotenv:.env.production@~/code/app");
    let ids: Vec<&str> = inv.targets.iter().map(|t| t.id.as_str()).collect();
    assert!(!ids.iter().any(|i| i.contains("example")), "{ids:?}");

    // Editing one keeps the rest of the file, like any other .env file.
    apply(&h, |p, inv| {
        let v = find(inv, "OPENROUTER_API_KEY", "dotenv:~/.config/router/env");
        ops::set(p, &v.loc, "OPENROUTER_API_KEY", "sk-or-v1-new", Some(&v.value))
    });
    assert_eq!(fs::read_to_string(home.join(".config/router/env")).unwrap(), "OPENROUTER_API_KEY=sk-or-v1-new\n");
}

#[test]
fn import_and_forget() {
    let h = home();
    let home = &h.ctx.home;
    put(&home.join("secrets/keys.txt"), "# mine\nOPENROUTER_API_KEY=sk-or-v1-abcdefghijklmnopqrstuvwxyz\n");
    put(&home.join("secrets/notes.txt"), "just some text\n");
    put(&home.join("other/.env"), "OTHER=1\n");
    let inv = discover(&h.ctx);
    assert!(inv.at("dotenv:~/secrets/keys.txt", "OPENROUTER_API_KEY").is_none());

    // A file, given with ~.
    let mut plan = Plan::default();
    ops::import(&mut plan, &h.ctx, &inv, Path::new("~/secrets/keys.txt")).unwrap();
    let text = plan.preview(&h.ctx);
    assert!(text.contains("OPENROUTER_API_KEY") && !text.contains("sk-or-v1"), "{text}");
    plan.apply(&h.ctx).unwrap();
    let inv = discover(&h.ctx);
    assert!(find(&inv, "OPENROUTER_API_KEY", "dotenv:~/secrets/keys.txt").plaintext_secret());

    // Twice, or a file with no variables, is refused.
    let mut plan = Plan::default();
    let err = ops::import(&mut plan, &h.ctx, &inv, &home.join("secrets/keys.txt")).unwrap_err();
    assert!(err.to_string().contains("already scanned"), "{err}");
    let err = ops::import(&mut plan, &h.ctx, &inv, &home.join("secrets/notes.txt")).unwrap_err();
    assert!(err.to_string().contains("no NAME=value"), "{err}");

    // A folder is scanned as a project.
    let inv = apply(&h, |p, inv| ops::import(p, &h.ctx, inv, &home.join("other")));
    find(&inv, "OTHER", "dotenv:.env@~/other");
    let cfg = fs::read_to_string(h.ctx.config_file()).unwrap();
    assert_eq!(cfg, "extra_files = [\"~/secrets/keys.txt\"]\nextra_projects = [\"~/other\"]\n");

    let inv = apply(&h, |p, _| {
        ops::forget(p, &h.ctx, Path::new("~/secrets/keys.txt"))?;
        ops::forget(p, &h.ctx, &home.join("other"))
    });
    assert!(inv.at("dotenv:~/secrets/keys.txt", "OPENROUTER_API_KEY").is_none());
    assert!(inv.at("dotenv:.env@~/other", "OTHER").is_none());
    let mut plan = Plan::default();
    assert!(ops::forget(&mut plan, &h.ctx, Path::new("~/secrets/keys.txt")).is_err());
}

/// The shell line 8control writes calls macOS's `security`, so other systems refuse.
#[cfg(not(target_os = "macos"))]
#[test]
fn shell_secure_refused_off_macos() {
    let h = home();
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let err = ops::secure(&mut plan, &h.ctx, find(&inv, "OPENAI_API_KEY", "shell:.zshrc")).unwrap_err();
    assert!(err.to_string().contains("macOS only"), "{err}");
    assert!(plan.is_empty());
}

/// npx, uvx and similar are .cmd shims on Windows; exec must find and run them.
#[cfg(windows)]
#[test]
fn exec_runs_cmd_shims() {
    assert!(test_store());
    secrets::set("MY_KEY", "shim-value-123").unwrap();
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("shim.cmd"), "@echo %MY_KEY%\r\n").unwrap();
    let path = format!("{};{}", dir.path().display(), std::env::var("PATH").unwrap_or_default());
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_8control"))
        .env("EIGHTCONTROL_KEYCHAIN_SERVICE", "8control-test")
        .env("PATH", path)
        .args(["exec", "--key", "MY_KEY", "--", "shim"])
        .output()
        .unwrap();
    secrets::delete("MY_KEY").unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "shim-value-123");
}

/// A fake registry file: the user's and the system's environment.
fn fake_registry(h: &mut Home) -> PathBuf {
    let f = h.ctx.home.join("fake-registry.json");
    put(&f, &serde_json::to_string_pretty(&json!({
        "user": {
            "ROBLOX_KEY": {"data": "rbx-abcdefghijklmnopqrstuv", "expand": false},
            "Path": {"data": "%USERPROFILE%\\bin", "expand": true},
            "My Var": {"data": "1", "expand": false}
        },
        "system": {"ProgramFiles(x86)": {"data": "C:\\PF", "expand": false}}
    })).unwrap());
    h.ctx.registry = envreg::Backend::Fake(f.clone());
    f
}

#[test]
fn registry_vars_are_listed() {
    let mut h = home();
    // Without a registry (macOS and Linux) there are no such places.
    let inv = discover(&h.ctx);
    assert!(!inv.targets.iter().any(|t| t.id == "user-env" || t.id == "system-env"));

    fake_registry(&mut h);
    let inv = discover(&h.ctx);
    assert!(inv.warnings.is_empty(), "{:?}", inv.warnings);
    let key = find(&inv, "ROBLOX_KEY", "user-env");
    assert_eq!(key.loc.source, Source::WinUser);
    assert!(key.plaintext_secret());
    assert_eq!(find(&inv, "Path", "user-env").value, Value::Expansion("%USERPROFILE%\\bin".into()));
    find(&inv, "My Var", "user-env");
    assert_eq!(find(&inv, "ProgramFiles(x86)", "system-env").loc.source, Source::WinSystem);
    let ids: Vec<&str> = inv.targets.iter().map(|t| t.id.as_str()).collect();
    assert!(ids.contains(&"user-env") && ids.contains(&"system-env"), "{ids:?}");
    assert_eq!(key.loc.target.file(), None);
    assert_eq!(key.loc.target.place(&h.ctx), "HKEY_CURRENT_USER\\Environment");
}

/// The real registry, under a throwaway key (never HKCU\Environment).
#[cfg(windows)]
#[test]
fn native_registry_reads_test_key() {
    let b = envreg::Backend::Native { user_key: r"Software\8control-test\Read\Environment".into() };
    let plain = envreg::RegValue { data: "abc".into(), expand: false };
    let exp = envreg::RegValue { data: r"%USERPROFILE%\bin".into(), expand: true };
    envreg::put(&b, "EIGHT_PLAIN", Some(&plain)).unwrap();
    envreg::put(&b, "EIGHT_EXPAND", Some(&exp)).unwrap();
    let got = envreg::read(&b, envreg::RegScope::User).unwrap();
    let _ = std::process::Command::new("reg").args(["delete", r"HKCU\Software\8control-test\Read", "/f"]).output();
    assert!(got.contains(&("EIGHT_PLAIN".into(), plain)), "{got:?}");
    assert!(got.contains(&("EIGHT_EXPAND".into(), exp)), "{got:?}");
    // The system environment is readable without admin rights.
    let sys = envreg::read(&b, envreg::RegScope::System).unwrap();
    assert!(sys.iter().any(|(n, _)| n.eq_ignore_ascii_case("Path")), "{sys:?}");
}

fn reg_user(f: &Path) -> J {
    read_json(f)["user"].clone()
}

#[test]
fn registry_set_rename_delete_undo() {
    let mut h = home();
    let f = fake_registry(&mut h);
    let original = fs::read_to_string(&f).unwrap();
    apply(&h, |p, inv| {
        let loc = &find(inv, "ROBLOX_KEY", "user-env").loc;
        ops::set(p, loc, "BLENDER_PORT", "9876", None)
    });
    assert_eq!(reg_user(&f)["BLENDER_PORT"], json!({"data": "9876", "expand": false}));
    let inv = apply(&h, |p, inv| {
        ops::rename(p, inv, find(inv, "BLENDER_PORT", "user-env"), "BLENDER_MCP_PORT")?;
        ops::delete(p, inv, find(inv, "My Var", "user-env"))
    });
    assert!(inv.at("user-env", "BLENDER_PORT").is_none());
    assert_eq!(find(&inv, "BLENDER_MCP_PORT", "user-env").value, Value::Plain("9876".into()));
    assert!(inv.at("user-env", "My Var").is_none());
    // Undo the rename+delete, then the add.
    let undone = write::undo(&h.ctx).unwrap();
    assert!(undone.iter().any(|u| u == "user-env"), "{undone:?}");
    write::undo(&h.ctx).unwrap();
    assert_eq!(read_json(&f), serde_json::from_str::<J>(&original).unwrap());
}

#[test]
fn reg_expand_type_and_text_survive_edit() {
    let mut h = home();
    let f = fake_registry(&mut h);
    apply(&h, |p, inv| {
        let path = find(inv, "Path", "user-env");
        ops::set(p, &path.loc, "Path", "%USERPROFILE%\\bin;C:\\x", Some(&path.value))?;
        ops::set(p, &path.loc, "A", "%TEMP%\\x", None)?;
        ops::set(p, &path.loc, "B", "plain", None)
    });
    let u = reg_user(&f);
    assert_eq!(u["Path"], json!({"data": "%USERPROFILE%\\bin;C:\\x", "expand": true}));
    assert_eq!(u["A"], json!({"data": "%TEMP%\\x", "expand": true}));
    assert_eq!(u["B"], json!({"data": "plain", "expand": false}));
}

#[test]
fn long_value_round_trips() {
    let mut h = home();
    let f = fake_registry(&mut h);
    let long: String = (0..5000).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    apply(&h, |p, inv| {
        let v = find(inv, "My Var", "user-env");
        ops::set(p, &v.loc, "My Var", &long, Some(&v.value))
    });
    assert_eq!(reg_user(&f)["My Var"]["data"].as_str().unwrap(), long);
    write::undo(&h.ctx).unwrap();
    assert_eq!(reg_user(&f)["My Var"]["data"], "1");
}

#[test]
fn registry_changed_after_preview_aborts() {
    let mut h = home();
    let f = fake_registry(&mut h);
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let v = find(&inv, "My Var", "user-env");
    ops::set(&mut plan, &v.loc, "My Var", "2", Some(&v.value)).unwrap();
    // Another program changes it in the meantime.
    envreg::put(&h.ctx.registry, "My Var", Some(&envreg::RegValue { data: "other".into(), expand: false })).unwrap();
    let before = fs::read_to_string(&f).unwrap();
    let err = plan.apply(&h.ctx).unwrap_err();
    assert!(err.to_string().contains("after the preview"), "{err}");
    assert_eq!(fs::read_to_string(&f).unwrap(), before);
}

#[test]
fn odd_registry_names_listed_and_editable() {
    let mut h = home();
    let f = fake_registry(&mut h);
    apply(&h, |p, inv| {
        let v = find(inv, "My Var", "user-env");
        ops::set(p, &v.loc, "My Var", "2", Some(&v.value))
    });
    assert_eq!(reg_user(&f)["My Var"]["data"], "2");
    apply(&h, |p, inv| ops::delete(p, inv, find(inv, "My Var", "user-env")));
    assert!(reg_user(&f).get("My Var").is_none());
    // New names are still checked.
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let loc = &find(&inv, "Path", "user-env").loc;
    assert!(ops::set(&mut plan, loc, "My Other", "x", None).is_err());
}

#[test]
fn system_env_and_secure_refused() {
    let mut h = home();
    fake_registry(&mut h);
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let sys = find(&inv, "ProgramFiles(x86)", "system-env");
    let err = ops::set(&mut plan, &sys.loc, "ProgramFiles(x86)", "x", Some(&sys.value)).unwrap_err();
    assert!(err.to_string().contains("needs admin"), "{err}");
    assert!(ops::delete(&mut plan, &inv, sys).unwrap_err().to_string().contains("needs admin"));
    let err = ops::secure(&mut plan, &h.ctx, find(&inv, "ROBLOX_KEY", "user-env")).unwrap_err();
    assert!(err.to_string().contains("--into"), "{err}");
    assert!(plan.is_empty());
}

#[test]
fn preview_masks_registry_secret() {
    let mut h = home();
    fake_registry(&mut h);
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let v = find(&inv, "ROBLOX_KEY", "user-env");
    ops::set(&mut plan, &v.loc, "ROBLOX_KEY", "rbx-newnewnewnewnewnewnew", Some(&v.value)).unwrap();
    let text = plan.preview(&h.ctx);
    assert!(text.contains("user-env: ROBLOX_KEY"), "{text}");
    assert!(!text.contains("rbx-abcdefghijklmnopqrstuv") && !text.contains("rbx-newnewnewnewnewnewnew"), "{text}");
}

/// Writes and undo against the real registry, under a throwaway key. Never
/// broadcasts: only the real `Environment` key does.
#[cfg(windows)]
#[test]
fn native_registry_write_round_trip() {
    let mut h = home();
    h.ctx.registry = envreg::Backend::Native { user_key: r"Software\8control-test\Write\Environment".into() };
    let b = h.ctx.registry.clone();
    envreg::put(&b, "Path", Some(&envreg::RegValue { data: r"%USERPROFILE%\bin".into(), expand: true })).unwrap();
    let long: String = "x".repeat(3000);
    apply(&h, |p, inv| {
        let path = find(inv, "Path", "user-env");
        ops::set(p, &path.loc, "Path", &format!(r"%USERPROFILE%\bin;C:\{long}"), Some(&path.value))?;
        ops::set(p, &path.loc, "EIGHT_NEW", "v", None)
    });
    let got = envreg::get(&b, "Path").unwrap().unwrap();
    assert!(got.expand && got.data.ends_with(&long) && got.data.starts_with("%USERPROFILE%"), "{got:?}");
    assert_eq!(envreg::get(&b, "EIGHT_NEW").unwrap().unwrap().data, "v");
    write::undo(&h.ctx).unwrap();
    let back = envreg::get(&b, "Path").unwrap();
    let gone = envreg::get(&b, "EIGHT_NEW").unwrap();
    let _ = std::process::Command::new("reg").args(["delete", r"HKCU\Software\8control-test\Write", "/f"]).output();
    assert_eq!(back, Some(envreg::RegValue { data: r"%USERPROFILE%\bin".into(), expand: true }));
    assert_eq!(gone, None);
}

fn targets_named(inv: &Inventory, ids: &[&str]) -> Vec<eightcontrol::model::Location> {
    ids.iter()
        .map(|id| inv.targets.iter().find(|t| t.id == *id).unwrap_or_else(|| panic!("no target {id}")).clone())
        .collect()
}

#[test]
fn secure_into_two_servers() {
    if !test_store() {
        return;
    }
    secrets::delete("ANTHROPIC_API_KEY").unwrap();
    let h = home();
    let settings = h.ctx.claude_dir().join("settings.json");
    let desktop = h.ctx.desktop_config();
    let originals: Vec<String> = [&settings, &h.ctx.claude_json(), &desktop].iter().map(|f| fs::read_to_string(f).unwrap()).collect();

    let inv = apply(&h, |p, inv| {
        let servers = targets_named(inv, &["mcp:github", "desktop:notes"]);
        ops::secure_into(p, &h.ctx, inv, find(inv, "ANTHROPIC_API_KEY", "settings"), &servers)
    });
    assert_eq!(secrets::get("ANTHROPIC_API_KEY").unwrap().as_deref(), Some("sk-ant-api03-abcdefghijklmnop"));
    assert!(read_json(&settings)["env"].get("ANTHROPIC_API_KEY").is_none());
    let gh = &read_json(&h.ctx.claude_json())["mcpServers"]["github"];
    assert_eq!(gh["args"], json!(["exec", "--key", "ANTHROPIC_API_KEY", "--", "npx", "-y", "server-github"]));
    let notes = &read_json(&desktop)["mcpServers"]["notes"];
    assert_eq!(notes["args"], json!(["exec", "--key", "ANTHROPIC_API_KEY", "--", "/usr/local/bin/notes"]));
    assert_eq!(find(&inv, "ANTHROPIC_API_KEY", "mcp:github").value, Value::Keychain);
    assert_eq!(find(&inv, "ANTHROPIC_API_KEY", "desktop:notes").value, Value::Keychain);

    write::undo(&h.ctx).unwrap();
    let now: Vec<String> = [&settings, &h.ctx.claude_json(), &desktop].iter().map(|f| fs::read_to_string(f).unwrap()).collect();
    assert_eq!(now, originals);
    secrets::delete("ANTHROPIC_API_KEY").unwrap();
}

#[test]
fn secure_into_already_wrapped_server() {
    if !test_store() {
        return;
    }
    for k in ["NOTES_TOKEN", "STUDIO_API_KEY"] {
        secrets::delete(k).unwrap();
    }
    let h = home();
    let desktop = h.ctx.desktop_config();
    apply(&h, |p, inv| ops::secure(p, &h.ctx, find(inv, "NOTES_TOKEN", "desktop:notes")));
    // The same key as plaintext in the server and in settings.
    apply(&h, |p, inv| {
        let notes = &targets_named(inv, &["desktop:notes"])[0];
        ops::set(p, notes, "STUDIO_API_KEY", "studio-abcdefghijklmnopqrst", None)?;
        let settings = &targets_named(inv, &["settings"])[0];
        ops::set(p, settings, "STUDIO_API_KEY", "studio-abcdefghijklmnopqrst", None)
    });
    apply(&h, |p, inv| {
        let servers = targets_named(inv, &["desktop:notes"]);
        ops::secure_into(p, &h.ctx, inv, find(inv, "STUDIO_API_KEY", "settings"), &servers)
    });
    let notes = &read_json(&desktop)["mcpServers"]["notes"];
    assert_eq!(
        notes["args"],
        json!(["exec", "--key", "NOTES_TOKEN", "--key", "STUDIO_API_KEY", "--", "/usr/local/bin/notes"])
    );
    assert!(notes["env"].get("STUDIO_API_KEY").is_none(), "{notes}");
    for k in ["NOTES_TOKEN", "STUDIO_API_KEY"] {
        secrets::delete(k).unwrap();
    }
}

#[test]
fn secure_into_from_user_env() {
    if !test_store() {
        return;
    }
    secrets::delete("ROBLOX_KEY").unwrap();
    let mut h = home();
    let f = fake_registry(&mut h);
    let cfg = h.ctx.codex_config();
    apply(&h, |p, inv| {
        let servers = targets_named(inv, &["codex:linear"]);
        ops::secure_into(p, &h.ctx, inv, find(inv, "ROBLOX_KEY", "user-env"), &servers)
    });
    assert!(reg_user(&f).get("ROBLOX_KEY").is_none());
    let got = fs::read_to_string(&cfg).unwrap();
    assert!(got.contains(r#"args = ["exec", "--key", "ROBLOX_KEY", "--", "npx", "-y", "linear-mcp"]"#), "{got}");
    assert_eq!(secrets::get("ROBLOX_KEY").unwrap().as_deref(), Some("rbx-abcdefghijklmnopqrstuv"));

    write::undo(&h.ctx).unwrap();
    assert_eq!(reg_user(&f)["ROBLOX_KEY"]["data"], "rbx-abcdefghijklmnopqrstuv");
    assert_eq!(fs::read_to_string(&cfg).unwrap(), CODEX);
    secrets::delete("ROBLOX_KEY").unwrap();
}

#[test]
fn secure_into_refusals() {
    if !test_store() {
        return;
    }
    let h = home();
    let inv = apply(&h, |p, inv| {
        let settings = &targets_named(inv, &["settings"])[0];
        ops::set(p, settings, "BLENDER_API_KEY", "blender-abcdefghijklmnopq", None)
    });
    let github = targets_named(&inv, &["mcp:github"]);
    let mut plan = Plan::default();
    let err = ops::secure_into(&mut plan, &h.ctx, &inv, find(&inv, "STRIPE_KEY", "dotenv:.env@~/code/app"), &github).unwrap_err();
    assert!(err.to_string().contains(".env"), "{err}");
    let err = ops::secure_into(&mut plan, &h.ctx, &inv, find(&inv, "BLENDER_API_KEY", "settings"), &[]).unwrap_err();
    assert!(err.to_string().contains("mcp:github") && err.to_string().contains("desktop:notes"), "{err}");
    let not_mcp = targets_named(&inv, &["settings.local"]);
    let err = ops::secure_into(&mut plan, &h.ctx, &inv, find(&inv, "BLENDER_API_KEY", "settings"), &not_mcp).unwrap_err();
    assert!(err.to_string().contains("not an MCP server"), "{err}");
    secrets::set("BLENDER_API_KEY", "a-different-value").unwrap();
    let err = ops::secure_into(&mut plan, &h.ctx, &inv, find(&inv, "BLENDER_API_KEY", "settings"), &github).unwrap_err();
    secrets::delete("BLENDER_API_KEY").unwrap();
    assert!(err.to_string().contains("different value"), "{err}");
    assert!(plan.is_empty());
}

#[test]
fn wrap_refused_when_not_installed() {
    let mut h = home();
    h.ctx.installed = false;
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let err = ops::secure(&mut plan, &h.ctx, find(&inv, "GITHUB_TOKEN", "mcp:github")).unwrap_err();
    assert!(err.to_string().contains("8control install"), "{err}");
    let servers = targets_named(&inv, &["mcp:github"]);
    let err = ops::secure_into(&mut plan, &h.ctx, &inv, find(&inv, "ANTHROPIC_API_KEY", "settings"), &servers).unwrap_err();
    assert!(err.to_string().contains("8control install"), "{err}");
    assert!(plan.is_empty());
}

#[test]
fn install_plan_appends_path() {
    let mut h = home();
    let f = fake_registry(&mut h);
    envreg::put(&h.ctx.registry, "Path", Some(&envreg::RegValue { data: "C:\\a;%USERPROFILE%\\b".into(), expand: true })).unwrap();
    let dir = h.ctx.install_dir.clone();
    apply(&h, |p, _| ops::install(p, &h.ctx));
    assert_eq!(
        reg_user(&f)["Path"],
        json!({"data": format!("C:\\a;%USERPROFILE%\\b;{}", dir.display()), "expand": true})
    );
    // Already there: nothing to change.
    let mut plan = Plan::default();
    ops::install(&mut plan, &h.ctx).unwrap();
    assert!(plan.is_empty());
}

#[test]
fn install_plan_without_registry_changes_nothing() {
    let h = home();
    let mut plan = Plan::default();
    ops::install(&mut plan, &h.ctx).unwrap();
    assert!(plan.is_empty());
    assert!(plan.summary.iter().any(|s| s.contains("copy 8control to")), "{:?}", plan.summary);
}

#[test]
fn path_hint_only_when_missing() {
    let dir = Path::new("/home/me/.local/bin");
    assert_eq!(ops::path_hint("/usr/bin:/home/me/.local/bin", dir, ':'), None);
    let hint = ops::path_hint("/usr/bin", dir, ':').unwrap();
    assert!(hint.contains("/home/me/.local/bin"), "{hint}");
}

/// Windows variable names ignore case: `Blender_Port` and `BLENDER_PORT` are
/// one variable. A case-only rename is refused, and the value stays.
#[test]
fn registry_case_only_rename_refused() {
    let mut h = home();
    let f = fake_registry(&mut h);
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let err = ops::rename(&mut plan, &inv, find(&inv, "ROBLOX_KEY", "user-env"), "Roblox_Key").unwrap_err();
    assert!(err.to_string().contains("ignore"), "{err}");
    assert!(plan.is_empty());
    assert_eq!(reg_user(&f)["ROBLOX_KEY"]["data"], "rbx-abcdefghijklmnopqrstuv");
}

/// Renaming onto a name that exists in another case is "already exists".
#[test]
fn registry_rename_onto_other_case_refused() {
    let mut h = home();
    fake_registry(&mut h);
    let inv = discover(&h.ctx);
    let mut plan = Plan::default();
    let err = ops::rename(&mut plan, &inv, find(&inv, "My Var", "user-env"), "PATH").unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
}

/// Adding `api_key` when `API_KEY` exists updates that variable (keeping its
/// name), and the preview masks the old secret.
#[test]
fn registry_add_in_other_case_updates_existing() {
    let mut h = home();
    let f = fake_registry(&mut h);
    let inv = discover(&h.ctx);
    let existing = inv.at("user-env", "roblox_key").expect("found regardless of case");
    let mut plan = Plan::default();
    ops::set(&mut plan, &existing.loc, "roblox_key", "rbx-newnewnewnewnewnewnew", Some(&existing.value)).unwrap();
    let text = plan.preview(&h.ctx);
    assert!(!text.contains("rbx-abcdefghijklmnopqrstuv"), "{text}");
    plan.apply(&h.ctx).unwrap();
    let user = reg_user(&f);
    assert_eq!(user["ROBLOX_KEY"]["data"], "rbx-newnewnewnewnewnewnew", "{user}");
    assert!(user.get("roblox_key").is_none(), "{user}");
}

/// A different plaintext copy in the server's own env is masked too.
#[test]
fn secure_into_masks_server_copy() {
    if !test_store() {
        return;
    }
    secrets::delete("ANTHROPIC_API_KEY").unwrap();
    let h = home();
    let inv = apply(&h, |p, inv| {
        let gh = &targets_named(inv, &["mcp:github"])[0];
        ops::set(p, gh, "ANTHROPIC_API_KEY", "sk-ant-api03-oldrotatedvaluezzzz", None)
    });
    let mut plan = Plan::default();
    let servers = targets_named(&inv, &["mcp:github"]);
    ops::secure_into(&mut plan, &h.ctx, &inv, find(&inv, "ANTHROPIC_API_KEY", "settings"), &servers).unwrap();
    let text = plan.preview(&h.ctx);
    assert!(!text.contains("sk-ant-api03-oldrotatedvaluezzzz"), "{text}");
    assert!(!text.contains("sk-ant-api03-abcdefghijklmnop"), "{text}");
}

/// A Path entry written with %VARIABLES% that points at the install folder
/// counts as already there.
#[test]
fn install_recognises_expanded_path_entry() {
    let mut h = home();
    fake_registry(&mut h);
    let dir = h.ctx.install_dir.clone();
    unsafe { std::env::set_var("EIGHT_TEST_INSTALL_PARENT", dir.parent().unwrap()) };
    let entry = format!("%EIGHT_TEST_INSTALL_PARENT%{}{}", std::path::MAIN_SEPARATOR, dir.file_name().unwrap().to_string_lossy());
    envreg::put(&h.ctx.registry, "Path", Some(&envreg::RegValue { data: format!("C:\\a;{entry}"), expand: true })).unwrap();
    let mut plan = Plan::default();
    ops::install(&mut plan, &h.ctx).unwrap();
    assert!(plan.is_empty(), "{:?}", plan.reg_changes);
}

/// The real registry ignores case too.
#[cfg(windows)]
#[test]
fn native_registry_names_ignore_case() {
    let mut h = home();
    h.ctx.registry = envreg::Backend::Native { user_key: r"Software\8control-test\Case\Environment".into() };
    let b = h.ctx.registry.clone();
    envreg::put(&b, "Eight_Case", Some(&envreg::RegValue { data: "old".into(), expand: false })).unwrap();
    apply(&h, |p, inv| {
        let v = inv.at("user-env", "EIGHT_CASE").expect("found regardless of case");
        ops::set(p, &v.loc, "EIGHT_CASE", "new", Some(&v.value))
    });
    let all = envreg::read(&b, envreg::RegScope::User).unwrap();
    let _ = std::process::Command::new("reg").args(["delete", r"HKCU\Software\8control-test\Case", "/f"]).output();
    assert_eq!(all, vec![("Eight_Case".to_string(), envreg::RegValue { data: "new".into(), expand: false })]);
}
