//! End-to-end tests against a fake home folder. Real files are never touched;
//! Keychain tests use the throwaway service `8control-test`.

use eightcontrol::ctx::Ctx;
use eightcontrol::discover::{Inventory, discover};
use eightcontrol::model::{EnvVar, Source, Value};
use eightcontrol::ops::{self, Plan};
use eightcontrol::{keychain, write};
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
    put(&h.join("Library/Application Support/Claude/claude_desktop_config.json"),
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
fn secure_and_unsecure_with_keychain() {
    // Only this test reads the variable, and it is set before any Keychain call.
    unsafe { std::env::set_var("EIGHTCONTROL_KEYCHAIN_SERVICE", "8control-test") };
    for k in ["GITHUB_TOKEN", "OPENAI_API_KEY"] {
        keychain::delete(k).unwrap();
    }
    let h = home();
    let cj = h.ctx.claude_json();
    let original = read_json(&cj);

    // MCP server: value moves to the Keychain and the command is wrapped.
    let inv = apply(&h, |p, inv| ops::secure(p, &h.ctx, find(inv, "GITHUB_TOKEN", "mcp:github")));
    let srv = &read_json(&cj)["mcpServers"]["github"];
    assert_eq!(srv["command"], "/opt/bin/8control");
    assert_eq!(srv["args"], json!(["exec", "--key", "GITHUB_TOKEN", "--", "npx", "-y", "server-github"]));
    assert_eq!(srv["env"], json!({}));
    assert_eq!(keychain::get("GITHUB_TOKEN").unwrap().as_deref(), Some("ghp_abcdefghijklmnopqrstuvwxyz"));
    let v = find(&inv, "GITHUB_TOKEN", "mcp:github");
    assert_eq!(v.value, Value::Keychain);
    assert_eq!(v.loc.source, Source::ClaudeMcp);

    // Shell: line reads from the Keychain.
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
    assert_eq!(keychain::get("OPENAI_API_KEY").unwrap().as_deref(), Some("sk-proj-rotated12345"));

    // exec puts the value in the child's environment.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_8control"))
        .env("EIGHTCONTROL_KEYCHAIN_SERVICE", "8control-test")
        .args(["exec", "--key", "GITHUB_TOKEN", "--", "/usr/bin/printenv", "GITHUB_TOKEN"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ghp_abcdefghijklmnopqrstuvwxyz");

    // Unsecure puts everything back and removes the Keychain items.
    apply(&h, |p, _| {
        ops::unsecure(p, &inv, find(&inv, "GITHUB_TOKEN", "mcp:github"))?;
        ops::unsecure(p, &inv, find(&inv, "OPENAI_API_KEY", "shell:.zshrc"))
    });
    assert_eq!(read_json(&cj), original);
    assert!(fs::read_to_string(h.ctx.home.join(".zshrc")).unwrap().contains("export OPENAI_API_KEY=sk-proj-rotated12345"));
    assert_eq!(keychain::get("GITHUB_TOKEN").unwrap(), None);
    assert_eq!(keychain::get("OPENAI_API_KEY").unwrap(), None);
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
    unsafe { std::env::set_var("EIGHTCONTROL_KEYCHAIN_SERVICE", "8control-test") };
    keychain::delete("LINEAR_API_KEY").unwrap();
    let h = home();
    let cfg = h.ctx.codex_config();

    let inv = apply(&h, |p, inv| ops::secure(p, &h.ctx, find(inv, "LINEAR_API_KEY", "codex:linear")));
    let got = fs::read_to_string(&cfg).unwrap();
    assert!(got.contains(r#"command = "/opt/bin/8control""#), "{got}");
    assert!(got.contains(r#"args = ["exec", "--key", "LINEAR_API_KEY", "--", "npx", "-y", "linear-mcp"]"#), "{got}");
    assert!(!got.contains("lin_api_"), "{got}");
    assert!(got.starts_with("# Codex settings\n") && got.contains("[projects.\"/tmp/x\"]"), "{got}");
    assert_eq!(keychain::get("LINEAR_API_KEY").unwrap().as_deref(), Some("lin_api_abcdefghijklmnopqrstuvwxyz"));
    assert_eq!(find(&inv, "LINEAR_API_KEY", "codex:linear").value, Value::Keychain);

    apply(&h, |p, inv| ops::unsecure(p, inv, find(inv, "LINEAR_API_KEY", "codex:linear")));
    let got = fs::read_to_string(&cfg).unwrap();
    assert!(got.contains(r#"command = "npx""#) && got.contains(r#"args = ["-y", "linear-mcp"]"#), "{got}");
    assert!(got.contains(r#"LINEAR_API_KEY = "lin_api_abcdefghijklmnopqrstuvwxyz""#), "{got}");
    assert_eq!(keychain::get("LINEAR_API_KEY").unwrap(), None);
}
