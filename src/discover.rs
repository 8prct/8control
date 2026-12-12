//! Finding every variable, and every place a variable can be written.

use serde::Serialize;
use serde_json::Value as J;
use std::path::{Path, PathBuf};

use crate::ctx::Ctx;
use crate::model::{EnvVar, LineStyle, Location, Source, Target, Value};
use crate::envreg::{self, RegScope};
use crate::{detect, jsonfile, lines, mcp, tomlfile};

#[derive(Default, Debug, Serialize)]
pub struct Inventory {
    /// Sorted by name, then location.
    pub vars: Vec<EnvVar>,
    /// Every place a variable can be added, in discovery order.
    pub targets: Vec<Location>,
    /// Files that could not be read.
    pub warnings: Vec<String>,
}

impl Inventory {
    pub fn named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a EnvVar> {
        self.vars.iter().filter(move |v| v.name == name)
    }
    pub fn at(&self, loc_id: &str, name: &str) -> Option<&EnvVar> {
        self.vars.iter().find(|v| {
            v.loc.id == loc_id
                && match v.loc.target {
                    // Windows variable names ignore case.
                    Target::Registry { .. } => crate::envreg::same_name(&v.name, name),
                    _ => v.name == name,
                }
        })
    }
}

pub fn discover(ctx: &Ctx) -> Inventory {
    let mut inv = Inventory::default();
    let claude_json = read_json(&ctx.claude_json(), &mut inv.warnings);
    let projects = ctx.projects(claude_json.as_ref());
    let cwd_project = ctx.cwd_project();

    // Claude Code settings: user level always offered as a target, project
    // level when the file exists or the project is the current directory.
    for local in [false, true] {
        settings(&mut inv, ctx, &ctx.claude_dir().join(settings_file(local)), None, local, true);
    }
    for p in &projects {
        for local in [false, true] {
            let f = p.join(".claude").join(settings_file(local));
            settings(&mut inv, ctx, &f, Some(p), local, Some(p.as_path()) == cwd_project);
        }
    }

    // MCP servers in ~/.claude.json: user scope, then local (per-project) scope.
    if let Some(root) = &claude_json {
        if let Some(s) = root.get("mcpServers") {
            mcp_servers(&mut inv, ctx, s, &ctx.claude_json(), &["mcpServers"], Source::ClaudeMcp, None);
        }
        if let Some(J::Object(ps)) = root.get("projects") {
            for (p, pv) in ps {
                if let Some(s) = pv.get("mcpServers") {
                    let base = ["projects", p.as_str(), "mcpServers"];
                    mcp_servers(&mut inv, ctx, s, &ctx.claude_json(), &base, Source::ClaudeMcp, Some(Path::new(p)));
                }
            }
        }
    }
    for p in &projects {
        let f = p.join(".mcp.json");
        if let Some(s) = read_json(&f, &mut inv.warnings).as_ref().and_then(|r| r.get("mcpServers")) {
            mcp_servers(&mut inv, ctx, s, &f, &["mcpServers"], Source::ProjectMcp, Some(p));
        }
    }
    let desktop = ctx.desktop_config();
    if let Some(s) = read_json(&desktop, &mut inv.warnings).as_ref().and_then(|r| r.get("mcpServers")) {
        mcp_servers(&mut inv, ctx, s, &desktop, &["mcpServers"], Source::DesktopMcp, None);
    }

    // Codex: user config, then project configs that exist.
    codex(&mut inv, ctx, &ctx.codex_config(), None);
    for p in &projects {
        let f = p.join(".codex/config.toml");
        if f.exists() {
            codex(&mut inv, ctx, &f, Some(p));
        }
    }

    registry(&mut inv, ctx);

    for f in ctx.shell_files() {
        // Windows has no .zshrc by default; offer it only where it is the usual place.
        let always = !cfg!(windows) && f.file_name().is_some_and(|n| n == ".zshrc");
        line_file(&mut inv, ctx, &f, LineStyle::Shell, None, always);
    }
    let mut seen = Vec::new();
    for p in &projects {
        for f in ctx.project_env_files(p) {
            let always = f.file_name().is_some_and(|n| n == ".env") && Some(p.as_path()) == cwd_project;
            line_file(&mut inv, ctx, &f, LineStyle::Dotenv, Some(p), always);
            seen.push(f);
        }
    }
    // Key files outside projects, such as ~/.config/<tool>/env.
    for f in ctx.user_env_files() {
        if !seen.contains(&f) && !ctx.shell_files().contains(&f) {
            line_file(&mut inv, ctx, &f, LineStyle::Dotenv, None, false);
        }
    }

    inv.vars.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.loc.id.cmp(&b.loc.id)));
    inv
}

fn settings_file(local: bool) -> &'static str {
    if local { "settings.local.json" } else { "settings.json" }
}

fn scoped(ctx: &Ctx, base: String, scope: Option<&Path>) -> String {
    match scope {
        Some(p) => format!("{base}@{}", ctx.tilde(p)),
        None => base,
    }
}

fn read_json(file: &Path, warnings: &mut Vec<String>) -> Option<J> {
    jsonfile::read(file).unwrap_or_else(|e| {
        warnings.push(format!("{e:#}"));
        None
    })
}

fn json_value(v: &J) -> Value {
    match v {
        J::String(s) => text_value(s),
        other => text_value(&other.to_string()),
    }
}

fn push(inv: &mut Inventory, name: &str, value: Value, loc: &Location) {
    let secret = match &value {
        Value::Plain(s) => detect::looks_secret(name, s),
        Value::Keychain => true,
        Value::Expansion(_) => false,
    };
    inv.vars.push(EnvVar { name: name.into(), value, secret, loc: loc.clone() });
}

fn settings(inv: &mut Inventory, ctx: &Ctx, file: &Path, scope: Option<&Path>, local: bool, always: bool) {
    let root = read_json(file, &mut inv.warnings);
    if root.is_none() && (!always || file.exists()) {
        return; // missing and not offered, or unreadable
    }
    let base = if local { "settings.local" } else { "settings" };
    let loc = Location {
        id: scoped(ctx, base.into(), scope),
        source: Source::ClaudeSettings,
        scope: scope.map(Path::to_path_buf),
        server: None,
        target: Target::Json { file: file.into(), path: vec!["env".into()] },
    };
    if let Some(J::Object(env)) = root.as_ref().and_then(|r| r.get("env")) {
        for (k, v) in env {
            push(inv, k, json_value(v), &loc);
        }
    }
    inv.targets.push(loc);
}

fn mcp_servers(
    inv: &mut Inventory,
    ctx: &Ctx,
    servers: &J,
    file: &Path,
    base: &[&str],
    source: Source,
    scope: Option<&Path>,
) {
    let J::Object(map) = servers else { return };
    let prefix = source.label();
    for (name, srv) in map {
        // Only stdio servers (with a command) take env vars.
        let J::Object(srv) = srv else { continue };
        if !srv.contains_key("command") {
            continue;
        }
        let mut path: Vec<String> = base.iter().map(|s| s.to_string()).collect();
        path.push(name.clone());
        path.push("env".into());
        let loc = Location {
            id: scoped(ctx, format!("{prefix}:{name}"), scope),
            source,
            scope: scope.map(Path::to_path_buf),
            server: Some(name.clone()),
            target: Target::Json { file: file.into(), path },
        };
        if let Some(J::Object(env)) = srv.get("env") {
            for (k, v) in env {
                push(inv, k, json_value(v), &loc);
            }
        }
        for k in mcp::exec_keys(srv).unwrap_or_default() {
            push(inv, &k, Value::Keychain, &loc);
        }
        inv.targets.push(loc);
    }
}

fn codex(inv: &mut Inventory, ctx: &Ctx, file: &Path, scope: Option<&Path>) {
    let doc = match tomlfile::read(file) {
        Ok(Some(d)) => d,
        Ok(None) => return,
        Err(e) => {
            inv.warnings.push(format!("{e:#}"));
            return;
        }
    };
    let loc = |id: String, source, server: Option<&str>, path: &[&str]| Location {
        id: scoped(ctx, id, scope),
        source,
        scope: scope.map(Path::to_path_buf),
        server: server.map(str::to_string),
        target: Target::Toml { file: file.into(), path: path.iter().map(|s| s.to_string()).collect() },
    };

    if let Some(servers) = doc.get("mcp_servers").and_then(|i| i.as_table_like()) {
        for (name, srv) in servers.iter() {
            // Only stdio servers (with a command) take env vars.
            let Some(srv) = srv.as_table_like() else { continue };
            if !srv.contains_key("command") {
                continue;
            }
            let l = loc(format!("codex:{name}"), Source::CodexMcp, Some(name), &["mcp_servers", name, "env"]);
            let mut seen = Vec::new();
            if let Some(env) = srv.get("env").and_then(|i| i.as_table_like()) {
                for (k, v) in env.iter() {
                    push(inv, k, text_value(&tomlfile::text(v)), &l);
                    seen.push(k.to_string());
                }
            }
            // `env_vars` passes a variable through from Codex's own environment.
            for k in tomlfile::env_vars(srv) {
                if !seen.contains(&k) {
                    push(inv, &k, Value::Expansion(format!("${{{k}}}")), &l);
                    seen.push(k);
                }
            }
            for k in mcp::exec_keys(&tomlfile::command_json(srv)).unwrap_or_default() {
                push(inv, &k, Value::Keychain, &l);
            }
            inv.targets.push(l);
        }
    }

    let l = loc("codex-shell".into(), Source::CodexShell, None, &["shell_environment_policy", "set"]);
    if let Some(set) = doc
        .get("shell_environment_policy")
        .and_then(|i| i.get("set"))
        .and_then(|i| i.as_table_like())
    {
        for (k, v) in set.iter() {
            push(inv, k, text_value(&tomlfile::text(v)), &l);
        }
    }
    inv.targets.push(l);
}

/// Windows user and system environment variables.
fn registry(inv: &mut Inventory, ctx: &Ctx) {
    if ctx.registry.is_none() {
        return;
    }
    for (scope, id, source) in [
        (RegScope::User, "user-env", Source::WinUser),
        (RegScope::System, "system-env", Source::WinSystem),
    ] {
        let loc = Location {
            id: id.into(),
            source,
            scope: None,
            server: None,
            target: Target::Registry { scope, backend: ctx.registry.clone() },
        };
        match envreg::read(&ctx.registry, scope) {
            Ok(vals) => {
                for (name, v) in vals {
                    let value = if v.expand && v.data.contains('%') {
                        Value::Expansion(v.data)
                    } else {
                        Value::Plain(v.data)
                    };
                    push(inv, &name, value, &loc);
                }
            }
            Err(e) => inv.warnings.push(format!("{e:#}")),
        }
        inv.targets.push(loc);
    }
}

fn text_value(s: &str) -> Value {
    if s.contains("${") { Value::Expansion(s.into()) } else { Value::Plain(s.into()) }
}

fn line_file(inv: &mut Inventory, ctx: &Ctx, file: &Path, style: LineStyle, scope: Option<&Path>, always: bool) {
    let content = match std::fs::read_to_string(file) {
        Ok(c) => Some(c),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            inv.warnings.push(format!("could not read {}: {e}", file.display()));
            return;
        }
    };
    if content.is_none() && !always {
        return;
    }
    let fname = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (base, source) = match (style, scope) {
        (LineStyle::Shell, _) => (format!("shell:{fname}"), Source::Shell),
        (LineStyle::Dotenv, Some(_)) => (format!("dotenv:{fname}"), Source::Dotenv),
        // Outside a project the file's path is the id: dotenv:~/.config/tool/env
        (LineStyle::Dotenv, None) => (format!("dotenv:{}", ctx.tilde(file)), Source::Dotenv),
    };
    let loc = Location {
        id: scoped(ctx, base, scope),
        source,
        scope: scope.map(PathBuf::from),
        server: None,
        target: Target::Lines { file: file.into(), style },
    };
    if let Some(c) = content {
        for p in lines::parse(&c, style) {
            push(inv, &p.name, p.value, &loc);
        }
    }
    inv.targets.push(loc);
}
