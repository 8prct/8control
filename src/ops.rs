//! Operations build a `Plan` (file edits plus Keychain steps) without touching
//! anything. The caller shows `preview()`, then calls `apply()`.

use anyhow::{Context, Result, bail};
use serde_json::Value as J;
use std::path::{Path, PathBuf};

use crate::ctx::Ctx;
use crate::discover::Inventory;
use crate::model::{EnvVar, LineStyle, Location, Source, Target, Value};
use crate::envreg::{self, Backend, RegValue};
use crate::write::{self, Change, RegChange};
use crate::platform::secrets::{self, STORE};
use crate::{detect, jsonfile, lines, mcp, tomlfile};
use toml_edit::DocumentMut;

#[derive(Default, Debug)]
pub struct Plan {
    pub changes: Vec<Change>,
    pub kc_set: Vec<(String, String)>,
    pub kc_delete: Vec<String>,
    /// Values hidden in the preview.
    pub sensitive: Vec<String>,
    pub summary: Vec<String>,
    /// Windows user environment variables to change.
    pub reg_changes: Vec<RegChange>,
    /// (location id, name) of Keychain-backed vars this plan removes.
    released: Vec<(String, String)>,
}

impl Plan {
    fn edit(&mut self, file: &Path, f: impl FnOnce(&str) -> Result<String>) -> Result<()> {
        let idx = match self.changes.iter().position(|c| c.file == file) {
            Some(i) => i,
            None => {
                let before = write::read_opt(file)?;
                let after = before.clone().unwrap_or_default();
                self.changes.push(Change { file: file.into(), before, after });
                self.changes.len() - 1
            }
        };
        let new = f(&self.changes[idx].after)?;
        self.changes[idx].after = new;
        Ok(())
    }

    fn edit_json(&mut self, file: &Path, f: impl FnOnce(&mut J) -> Result<()>) -> Result<()> {
        self.edit(file, |s| {
            let mut v: J = if s.trim().is_empty() {
                J::Object(Default::default())
            } else {
                serde_json::from_str(s).with_context(|| format!("{} is not valid JSON", file.display()))?
            };
            f(&mut v)?;
            Ok(jsonfile::render(&v, s))
        })
    }

    fn edit_toml(&mut self, file: &Path, f: impl FnOnce(&mut DocumentMut) -> Result<()>) -> Result<()> {
        self.edit(file, |s| {
            let mut doc = tomlfile::parse(s).with_context(|| format!("{} is not valid TOML", file.display()))?;
            f(&mut doc)?;
            Ok(doc.to_string())
        })
    }

    /// Change one Windows user variable. `f` gets the value it will have so
    /// far in this plan (or the registry's, on first touch).
    fn edit_reg(&mut self, b: &Backend, name: &str, f: impl FnOnce(Option<RegValue>) -> Option<RegValue>) -> Result<()> {
        let idx = match self.reg_changes.iter().position(|c| envreg::same_name(&c.name, name)) {
            Some(i) => i,
            None => {
                let before = envreg::get(b, name)?;
                self.reg_changes.push(RegChange { name: name.into(), after: before.clone(), before });
                self.reg_changes.len() - 1
            }
        };
        let cur = self.reg_changes[idx].after.clone();
        self.reg_changes[idx].after = f(cur);
        Ok(())
    }

    fn hide(&mut self, name: &str, value: &str) {
        if detect::looks_secret(name, value) {
            self.sensitive.push(value.into());
        }
    }

    pub fn is_empty(&self) -> bool {
        self.kc_set.is_empty()
            && self.kc_delete.is_empty()
            && self.changes.iter().all(Change::is_noop)
            && self.reg_changes.iter().all(RegChange::is_noop)
    }

    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.changes.iter().filter(|c| !c.is_noop()).map(|c| c.file.as_path())
    }

    /// What will happen, with secrets masked.
    pub fn preview(&self, ctx: &Ctx) -> String {
        let mut out = String::new();
        for s in &self.summary {
            out += &format!("• {s}\n");
        }
        for c in self.changes.iter().filter(|c| !c.is_noop()) {
            out.push('\n');
            out += &c.diff(ctx, &self.sensitive);
        }
        let reg: Vec<&RegChange> = self.reg_changes.iter().filter(|c| !c.is_noop()).collect();
        if !reg.is_empty() {
            out.push('\n');
            for c in &reg {
                out += &format!("{}\n", c.line(&self.sensitive));
            }
        }
        let mut notes = Vec::new();
        if self.files().any(|f| f == ctx.claude_json()) && claude_running() {
            notes.push("Claude Code is running and rewrites ~/.claude.json; restart its sessions after this so the change is not overwritten.");
        }
        if self.files().any(|f| f.extension().is_some_and(|e| e == "json")) || !self.kc_set.is_empty() {
            notes.push("Claude Code and Claude Desktop read these at startup: restart them to pick up the change.");
        }
        if self.files().any(|f| ctx.shell_files().iter().any(|s| s == f)) {
            notes.push("Shell files are read when a shell starts: open a new terminal (and restart Claude Code from it).");
        }
        if self.files().any(|f| f == ctx.codex_config() || f.ends_with(".codex/config.toml")) {
            notes.push("Codex reads config.toml at startup: restart it to pick up the change.");
        }
        if !reg.is_empty() {
            notes.push("Apps started from now on see this; restart Claude Desktop, Roblox Studio, Blender or terminals that were already open.");
        }
        for n in notes {
            out += &format!("\nNote: {n}");
        }
        out
    }

    /// Keychain writes first (so a value is stored before its plaintext is
    /// removed), then files, then Keychain deletes.
    pub fn apply(&self, ctx: &Ctx) -> Result<Option<PathBuf>> {
        for (account, value) in &self.kc_set {
            secrets::set(account, value)?;
        }
        let backup = write::apply(ctx, &self.changes, &self.reg_changes)?;
        for account in &self.kc_delete {
            secrets::delete(account)?;
        }
        Ok(backup)
    }
}

pub fn claude_running() -> bool {
    crate::platform::process_running("claude")
}

/// Writing system variables needs admin rights, which 8control never asks for.
fn writable(loc: &Location) -> Result<()> {
    if loc.source == Source::WinSystem {
        bail!("changing system variables needs admin rights; edit them in System Properties > Environment Variables");
    }
    Ok(())
}

fn check_name(name: &str) -> Result<()> {
    if !lines::valid_name(name) {
        bail!("`{name}` is not a valid variable name (letters, digits and _, not starting with a digit)");
    }
    Ok(())
}

fn server_path(path: &[String]) -> Vec<String> {
    path[..path.len() - 1].to_vec()
}

/// Add or update `name` at `loc`. `existing` is the value there now, if any.
pub fn set(plan: &mut Plan, loc: &Location, name: &str, value: &str, existing: Option<&Value>) -> Result<()> {
    writable(loc)?;
    // Existing names are kept as they are, even unusual registry ones (`My Var`).
    if existing.is_none() {
        check_name(name)?;
    }
    plan.hide(name, value);
    if let Some(Value::Plain(old)) = existing {
        plan.hide(name, old);
    }
    if matches!(existing, Some(Value::Keychain)) {
        if !plan.kc_set.iter().any(|(a, _)| a == name) {
            plan.kc_set.push((name.into(), value.into()));
            plan.summary.push(format!("update {STORE} item {name} (used by every place that reads it)"));
        }
        return Ok(());
    }
    let verb = if existing.is_some() { "update" } else { "add" };
    plan.summary.push(format!("{verb} {name} in {}", loc.id));
    match &loc.target {
        Target::Registry { backend, .. } => plan.edit_reg(backend, name, |cur| {
            // Keep the value's type; a new one with %VAR% in it expands.
            let expand = cur.map_or(value.contains('%'), |c| c.expand);
            Some(RegValue { data: value.into(), expand })
        }),
        Target::Json { file, path } => plan.edit_json(file, |root| {
            jsonfile::obj_mut(root, path, true)?.insert(name.into(), J::from(value));
            Ok(())
        }),
        Target::Toml { file, path } => plan.edit_toml(file, |doc| {
            tomlfile::table_mut(doc, path, true)?.insert(name, tomlfile::string(value));
            // A literal value replaces passing it through from the environment.
            if let Some(srv) = codex_server(doc, path) {
                tomlfile::remove_env_var(srv, name);
            }
            Ok(())
        }),
        Target::Lines { file, style } => {
            let style = *style;
            // Shell lines that expand other variables are edited as written.
            let rhs = if style == LineStyle::Shell && matches!(existing, Some(Value::Expansion(_))) {
                value.to_string()
            } else {
                lines::quote(value, style)
            };
            plan.edit(file, |s| Ok(lines::set(s, style, name, &rhs)))
        }
    }
}

/// Remove a variable from its location.
pub fn delete(plan: &mut Plan, inv: &Inventory, var: &EnvVar) -> Result<()> {
    writable(&var.loc)?;
    plan.summary.push(format!("remove {} from {}", var.name, var.loc.id));
    if let Value::Plain(v) = &var.value {
        plan.hide(&var.name, v);
    }
    let name = var.name.as_str();
    match (&var.loc.target, &var.value) {
        (Target::Registry { backend, .. }, _) => plan.edit_reg(backend, name, |_| None)?,
        (Target::Json { file, path }, Value::Keychain) => {
            let sp = server_path(path);
            plan.edit_json(file, |root| mcp::unwrap_key(jsonfile::obj_mut(root, &sp, false)?, name))?;
            release_keychain(plan, inv, var);
        }
        (Target::Json { file, path }, _) => plan.edit_json(file, |root| {
            jsonfile::obj_mut(root, path, false)?.shift_remove(name);
            Ok(())
        })?,
        (Target::Toml { file, path }, Value::Keychain) => {
            let sp = server_path(path);
            plan.edit_toml(file, |doc| {
                tomlfile::with_command(tomlfile::table_mut(doc, &sp, false)?, |srv| mcp::unwrap_key(srv, name))
            })?;
            release_keychain(plan, inv, var);
        }
        (Target::Toml { file, path }, _) => plan.edit_toml(file, |doc| {
            let mut found = tomlfile::table_mut(doc, path, false).is_ok_and(|t| t.remove(name).is_some());
            if let Some(srv) = codex_server(doc, path) {
                found |= tomlfile::remove_env_var(srv, name);
            }
            anyhow::ensure!(found, "{name} not found in {}", path.join("."));
            Ok(())
        })?,
        (Target::Lines { file, style }, v) => {
            let style = *style;
            plan.edit(file, |s| Ok(lines::delete(s, style, name)))?;
            if *v == Value::Keychain {
                release_keychain(plan, inv, var);
            }
        }
    }
    Ok(())
}

/// Delete the Keychain item once nothing else reads it.
fn release_keychain(plan: &mut Plan, inv: &Inventory, var: &EnvVar) {
    plan.released.push((var.loc.id.clone(), var.name.clone()));
    let still_used = inv
        .named(&var.name)
        .filter(|v| v.value == Value::Keychain)
        .filter(|v| !plan.released.contains(&(v.loc.id.clone(), v.name.clone())))
        .count();
    if still_used == 0 {
        plan.kc_delete.push(var.name.clone());
        plan.summary.push(format!("delete {STORE} item {}", var.name));
    } else {
        plan.summary.push(format!("keep {STORE} item {} (still used in {still_used} other place(s))", var.name));
    }
}

pub fn rename(plan: &mut Plan, inv: &Inventory, var: &EnvVar, new: &str) -> Result<()> {
    writable(&var.loc)?;
    check_name(new)?;
    if var.value == Value::Keychain {
        bail!("{} is in the {STORE}; move it back with unsecure first, then rename it", var.name);
    }
    if matches!(var.loc.target, Target::Registry { .. }) && envreg::same_name(&var.name, new) {
        bail!("Windows variable names ignore case, so {} and {new} are the same variable; nothing to rename", var.name);
    }
    if inv.at(&var.loc.id, new).is_some() {
        bail!("{new} already exists in {}", var.loc.id);
    }
    plan.summary.push(format!("rename {} to {new} in {}", var.name, var.loc.id));
    let old = var.name.as_str();
    match &var.loc.target {
        Target::Registry { backend, .. } => {
            let mut moved = None;
            plan.edit_reg(backend, old, |cur| {
                moved = cur;
                None
            })?;
            let moved = moved.with_context(|| format!("{old} not found"))?;
            plan.edit_reg(backend, new, |_| Some(moved))
        }
        Target::Json { file, path } => plan.edit_json(file, |root| {
            let env = jsonfile::obj_mut(root, path, false)?;
            *env = std::mem::take(env)
                .into_iter()
                .map(|(k, v)| if k == old { (new.to_string(), v) } else { (k, v) })
                .collect();
            Ok(())
        }),
        Target::Toml { file, path } => plan.edit_toml(file, |doc| {
            if let Ok(t) = tomlfile::table_mut(doc, path, false)
                && t.contains_key(old)
            {
                tomlfile::rename(t, old, new);
                return Ok(());
            }
            let srv = codex_server(doc, path).with_context(|| format!("{old} not found"))?;
            let a = srv.get_mut("env_vars").and_then(toml_edit::Item::as_array_mut).context("no env_vars list")?;
            let i = a.iter().position(|v| v.as_str() == Some(old)).with_context(|| format!("{old} not found"))?;
            a.replace(i, new);
            Ok(())
        }),
        Target::Lines { file, style } => {
            let style = *style;
            plan.edit(file, |s| Ok(lines::rename(s, style, old, new)))
        }
    }
}

/// The Codex MCP server table that owns an `env` path, if it is one.
fn codex_server<'a>(doc: &'a mut DocumentMut, path: &[String]) -> Option<&'a mut dyn toml_edit::TableLike> {
    if path.len() != 3 || path[0] != "mcp_servers" {
        return None;
    }
    tomlfile::table_mut(doc, &server_path(path), false).ok()
}

/// Move a plaintext value into the Keychain and point its location at it.
pub fn secure(plan: &mut Plan, ctx: &Ctx, var: &EnvVar) -> Result<()> {
    let Value::Plain(value) = &var.value else {
        bail!("{} in {} is not a plaintext value", var.name, var.loc.id);
    };
    match var.loc.source {
        Source::ClaudeSettings => bail!(
            "Claude Code's settings.json `env` only accepts literal values, so it cannot read from the {STORE}.\n\
             Move it into the MCP servers that need it: 8control secure {n} --into <server>  (server ids: `8control targets`)",
            n = var.name
        ),
        Source::Dotenv => bail!(".env files are read directly by apps, so they cannot read from the {STORE}"),
        Source::WinUser | Source::WinSystem => bail!(
            "Windows variables only hold plain text, so they cannot read from the {STORE}.\n\
             Move it into the MCP servers that need it: 8control secure {n} --into <server>  (server ids: `8control targets`)",
            n = var.name
        ),
        #[cfg(not(target_os = "macos"))]
        Source::Shell => bail!(
            "securing shell lines works on macOS only for now; on this system use `8control secure {} --into <server>` to move it into an MCP server",
            var.name
        ),
        Source::CodexShell => bail!(
            "Codex's `shell_environment_policy.set` only accepts literal values, so it cannot read from the {STORE}.\n\
             Move it into the MCP servers that need it: 8control secure {n} --into <server>  (server ids: `8control targets`)",
            n = var.name
        ),
        _ => {}
    }
    if matches!(var.loc.target, Target::Json { .. } | Target::Toml { .. }) {
        ensure_installed(ctx)?;
    }
    check_store(&var.name, value)?;
    store_value(plan, &var.name, value);
    let name = var.name.as_str();
    match &var.loc.target {
        Target::Registry { .. } => unreachable!("refused above"),
        Target::Lines { file, style } => {
            plan.summary.push(format!("read it from the {STORE} in {}", var.loc.id));
            let style = *style;
            plan.edit(file, |s| Ok(lines::set(s, style, name, &lines::keychain_rhs(name))))
        }
        Target::Toml { .. } | Target::Json { .. } => wrap_into(plan, ctx, &var.loc, name),
    }
}

/// Add `dir` to the end of the user's `Path` (Windows), unless it is there.
/// The binary itself is copied by the caller once the plan is confirmed.
pub fn install(plan: &mut Plan, ctx: &Ctx) -> Result<()> {
    let dir = ctx.install_dir.clone();
    plan.summary.push(format!("copy 8control to {}", dir.display()));
    if ctx.registry.is_none() {
        return Ok(());
    }
    let d = dir.display().to_string();
    let norm = |e: &str| expand_vars(e).trim_end_matches(['\\', '/']).to_lowercase();
    let same = |e: &str| norm(e) == norm(&d);
    let cur = envreg::get(&ctx.registry, "Path")?;
    if cur.as_ref().is_some_and(|v| v.data.split(';').any(same)) {
        return Ok(());
    }
    plan.summary.push(format!("add {d} to the end of your Path"));
    let b = ctx.registry.clone();
    plan.edit_reg(&b, "Path", |cur| match cur {
        Some(v) if v.data.is_empty() => Some(RegValue { data: d.clone(), expand: v.expand }),
        Some(v) => Some(RegValue { data: format!("{};{d}", v.data.trim_end_matches(';')), expand: v.expand }),
        None => Some(RegValue { data: d.clone(), expand: false }),
    })
}

/// `%NAME%` replaced by the variable's value, for comparing Path entries
/// only: values are always written back as they were.
fn expand_vars(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out += &rest[..i];
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) if j > 0 => match std::env::var(&after[..j]) {
                Ok(v) => {
                    out += &v;
                    rest = &after[j + 1..];
                }
                Err(_) => {
                    out.push('%');
                    rest = after;
                }
            },
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

/// A hint when `dir` is not on `path_var` (split on `sep`).
pub fn path_hint(path_var: &str, dir: &Path, sep: char) -> Option<String> {
    let d = dir.display().to_string();
    if path_var.split(sep).any(|e| e.trim_end_matches(['/', '\\']) == d.trim_end_matches(['/', '\\'])) {
        return None;
    }
    Some(format!(
        "{d} is not on your PATH. Add this line to your shell's rc file, then open a new terminal:\n  export PATH=\"{d}:$PATH\""
    ))
}

/// Wrapped servers run 8control by its full path: refuse to write one that
/// points at a download that may be moved or deleted.
fn ensure_installed(ctx: &Ctx) -> Result<()> {
    if !ctx.installed {
        bail!(
            "run `8control install` first, so MCP servers keep working after you move or delete this copy ({})",
            ctx.exe.display()
        );
    }
    Ok(())
}

/// Refuse when the store already holds a different value under this name.
fn check_store(name: &str, value: &str) -> Result<()> {
    if let Some(existing) = secrets::get(name)?
        && existing != value
    {
        bail!(
            "The {STORE} already has a different value for {name}. Update it first (8control set {name} on a {STORE}-backed place) or remove the old item."
        );
    }
    Ok(())
}

fn store_value(plan: &mut Plan, name: &str, value: &str) {
    plan.hide(name, value);
    plan.sensitive.push(value.into());
    if !plan.kc_set.iter().any(|(a, _)| a == name) {
        plan.kc_set.push((name.into(), value.into()));
    }
    plan.summary.push(format!("store {name} in the {STORE} (service {}, account {name})", secrets::SERVICE));
}

/// Start an MCP server through `8control exec` so it gets `name` from the
/// store, and drop any plaintext copy from its `env`.
fn wrap_into(plan: &mut Plan, ctx: &Ctx, server: &Location, name: &str) -> Result<()> {
    ensure_installed(ctx)?;
    plan.summary.push(format!("start {} through `8control exec` so it gets {name} from the {STORE}", server.id));
    let exe = ctx.exe.clone();
    // A plaintext copy in the server's env may differ from the value being
    // stored (an older key); it shows in the diff, so mask it too.
    let mut removed: Option<String> = None;
    let res = match &server.target {
        Target::Toml { file, path } => {
            let sp = server_path(path);
            plan.edit_toml(file, |doc| {
                if let Ok(env) = tomlfile::table_mut(doc, path, false)
                    && let Some(old) = env.remove(name)
                {
                    removed = old.as_str().map(String::from);
                }
                tomlfile::with_command(tomlfile::table_mut(doc, &sp, false)?, |srv| mcp::wrap(srv, &exe, name))
            })
        }
        Target::Json { file, path } => {
            let sp = server_path(path);
            plan.edit_json(file, |root| {
                if let Ok(env) = jsonfile::obj_mut(root, path, false)
                    && let Some(old) = env.shift_remove(name)
                {
                    removed = old.as_str().map(String::from);
                }
                mcp::wrap(jsonfile::obj_mut(root, &sp, false)?, &exe, name)
            })
        }
        _ => bail!("{} is not an MCP server", server.id),
    };
    if let Some(v) = removed.filter(|v| !v.is_empty()) {
        plan.sensitive.push(v);
    }
    res
}

/// A plaintext value in a place that cannot read from the store itself, so
/// it has to move into MCP servers instead (`secure --into`).
pub fn movable(var: &EnvVar) -> bool {
    matches!(var.value, Value::Plain(_))
        && matches!(var.loc.source, Source::WinUser | Source::ClaudeSettings | Source::CodexShell)
}

/// Move a key into MCP servers: store it, start each server through
/// `8control exec` with it, and remove the plaintext original.
pub fn secure_into(plan: &mut Plan, ctx: &Ctx, inv: &Inventory, var: &EnvVar, servers: &[Location]) -> Result<()> {
    let Value::Plain(value) = &var.value else {
        bail!("{} in {} is not a plaintext value", var.name, var.loc.id);
    };
    if var.loc.source == Source::Dotenv {
        bail!(".env files are read directly by apps, so their values cannot move into the {STORE}");
    }
    if !movable(var) {
        bail!("{} can be secured where it is: 8control secure {} --target {}", var.loc.id, var.name, var.loc.id);
    }
    if servers.is_empty() {
        let ids: Vec<&str> = inv.targets.iter().filter(|t| t.source.is_mcp()).map(|t| t.id.as_str()).collect();
        if ids.is_empty() {
            bail!("no MCP servers found to move {} into", var.name);
        }
        bail!("say which MCP servers need {} with --into; servers here: {}", var.name, ids.join(", "));
    }
    if let Some(s) = servers.iter().find(|s| !s.source.is_mcp()) {
        bail!("{} is not an MCP server", s.id);
    }
    ensure_installed(ctx)?;
    check_store(&var.name, value)?;
    store_value(plan, &var.name, value);
    for s in servers {
        wrap_into(plan, ctx, s, &var.name)?;
    }
    delete(plan, inv, var)
}

/// Put a Keychain-backed value back into its location as plaintext.
pub fn unsecure(plan: &mut Plan, inv: &Inventory, var: &EnvVar) -> Result<()> {
    if var.value != Value::Keychain {
        bail!("{} in {} is not stored in the {STORE}", var.name, var.loc.id);
    }
    let value = secrets::get(&var.name)?.with_context(|| format!("the {STORE} has no item for {}", var.name))?;
    plan.sensitive.push(value.clone());
    plan.summary.push(format!("write {} back as plaintext in {}", var.name, var.loc.id));
    let name = var.name.as_str();
    match &var.loc.target {
        Target::Registry { .. } => unreachable!("refused above"),
        Target::Lines { file, style } => {
            let style = *style;
            let rhs = lines::quote(&value, style);
            plan.edit(file, |s| Ok(lines::set(s, style, name, &rhs)))?;
        }
        Target::Json { file, path } => {
            let sp = server_path(path);
            plan.edit_json(file, |root| {
                mcp::unwrap_key(jsonfile::obj_mut(root, &sp, false)?, name)?;
                jsonfile::obj_mut(root, path, true)?.insert(name.into(), J::from(value.as_str()));
                Ok(())
            })?;
        }
        Target::Toml { file, path } => {
            let sp = server_path(path);
            plan.edit_toml(file, |doc| {
                tomlfile::with_command(tomlfile::table_mut(doc, &sp, false)?, |srv| mcp::unwrap_key(srv, name))?;
                tomlfile::table_mut(doc, path, true)?.insert(name, tomlfile::string(&value));
                Ok(())
            })?;
        }
    }
    release_keychain(plan, inv, var);
    Ok(())
}

/// Start scanning a file (`NAME=value` lines) or a project folder that
/// discovery does not find on its own. Recorded in 8control's config.toml.
pub fn import(plan: &mut Plan, ctx: &Ctx, inv: &Inventory, path: &Path) -> Result<()> {
    let path = ctx.expand(path);
    let path = path.canonicalize().with_context(|| format!("{} not found", path.display()))?;
    let shown = ctx.tilde(&path);
    let key = if path.is_dir() {
        if path == ctx.home {
            bail!("your home folder is already scanned");
        }
        if inv.targets.iter().any(|t| t.scope.as_deref() == Some(path.as_path())) {
            bail!("{shown} is already scanned as a project");
        }
        plan.summary.push(format!("scan the project folder {shown} (.env files, .claude, .mcp.json, .codex)"));
        "extra_projects"
    } else {
        if let Some(t) = inv.targets.iter().find(|t| t.target.file() == Some(path.as_path())) {
            bail!("{shown} is already scanned, as {}", t.id);
        }
        let text = std::fs::read_to_string(&path).with_context(|| format!("could not read {shown} as text"))?;
        let found = lines::parse(&text, LineStyle::Dotenv);
        if found.is_empty() {
            bail!("{shown} has no NAME=value lines");
        }
        let names: Vec<&str> = found.iter().map(|p| p.name.as_str()).collect();
        plan.summary.push(format!("scan {shown} ({} variable(s): {})", names.len(), names.join(", ")));
        "extra_files"
    };
    plan.edit_toml(&ctx.config_file(), |doc| {
        let item = doc.entry(key).or_insert(toml_edit::value(toml_edit::Array::new()));
        let arr = item.as_array_mut().with_context(|| format!("`{key}` in config.toml is not a list"))?;
        arr.push(shown.as_str());
        Ok(())
    })
}

/// Stop scanning a file or folder added with `import`.
pub fn forget(plan: &mut Plan, ctx: &Ctx, path: &Path) -> Result<()> {
    let want = ctx.expand(path);
    let want = want.canonicalize().unwrap_or(want);
    let same = |v: &toml_edit::Value| {
        v.as_str().is_some_and(|s| {
            let p = ctx.expand(Path::new(s));
            p.canonicalize().unwrap_or(p) == want
        })
    };
    plan.summary.push(format!("stop scanning {}", ctx.tilde(&want)));
    plan.edit_toml(&ctx.config_file(), |doc| {
        let mut found = false;
        for key in ["extra_files", "extra_projects"] {
            if let Some(a) = doc.get_mut(key).and_then(toml_edit::Item::as_array_mut) {
                let n = a.len();
                a.retain(|v| !same(v));
                found |= a.len() != n;
            }
        }
        anyhow::ensure!(found, "{} was not imported (see `8control imported`)", ctx.tilde(&want));
        Ok(())
    })
}
