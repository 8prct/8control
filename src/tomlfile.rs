//! TOML editing for Codex's `config.toml`. `toml_edit` keeps comments,
//! ordering and formatting of everything 8control does not touch.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value as J};
use std::path::Path;
use toml_edit::{Array, DocumentMut, InlineTable, Item, TableLike, Value as T};

/// Read a TOML file. A missing file is None; a broken one is an error.
pub fn read(file: &Path) -> Result<Option<DocumentMut>> {
    match std::fs::read_to_string(file) {
        Ok(s) => parse(&s).map(Some).with_context(|| format!("{} is not valid TOML", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("could not read {}", file.display())),
    }
}

pub fn parse(s: &str) -> Result<DocumentMut> {
    Ok(s.parse::<DocumentMut>()?)
}

/// The table at `path`, created along the way when `create` is set. New tables
/// below an existing table are written inline (`env = { … }`) so they stay
/// next to their server instead of moving to the end of the file.
pub fn table_mut<'a>(doc: &'a mut DocumentMut, path: &[String], create: bool) -> Result<&'a mut dyn TableLike> {
    let mut cur: &mut dyn TableLike = doc.as_table_mut();
    for (i, key) in path.iter().enumerate() {
        if !cur.contains_key(key) {
            if !create {
                bail!("`{}` not found", path.join("."));
            }
            let item = if i == 0 {
                let mut t = toml_edit::Table::new();
                t.set_implicit(true);
                Item::Table(t)
            } else {
                Item::Value(T::InlineTable(InlineTable::new()))
            };
            cur.insert(key, item);
        }
        cur = cur
            .get_mut(key)
            .and_then(Item::as_table_like_mut)
            .with_context(|| format!("`{}` is not a table", path[..=i].join(".")))?;
    }
    Ok(cur)
}

/// A value as text, the way it would be exported.
pub fn text(item: &Item) -> String {
    match item.as_value() {
        Some(T::String(s)) => s.value().clone(),
        Some(v) => v.clone().decorated("", "").to_string(),
        None => item.to_string().trim().to_string(),
    }
}

pub fn string(s: &str) -> Item {
    toml_edit::value(s)
}

/// Rename a key in place, keeping the order of the others.
pub fn rename(t: &mut dyn TableLike, old: &str, new: &str) {
    let keys: Vec<String> = t.iter().map(|(k, _)| k.to_string()).collect();
    let mut items: Vec<(String, Item)> = Vec::new();
    for k in keys {
        if let Some(v) = t.remove(&k) {
            items.push((if k == old { new.to_string() } else { k }, v));
        }
    }
    for (k, v) in items {
        t.insert(&k, v);
    }
}

/// Names in a server's `env_vars` list (variables passed through from the
/// environment Codex was started in).
pub fn env_vars(srv: &dyn TableLike) -> Vec<String> {
    srv.get("env_vars")
        .and_then(Item::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Drop `name` from a server's `env_vars` list. Returns whether it was there.
pub fn remove_env_var(srv: &mut dyn TableLike, name: &str) -> bool {
    let Some(a) = srv.get_mut("env_vars").and_then(Item::as_array_mut) else {
        return false;
    };
    let before = a.len();
    a.retain(|v| v.as_str() != Some(name));
    before != a.len()
}

/// Run `f` on the server's `command` and `args` as JSON (so the MCP wrapping
/// code is shared with the JSON configs), then write them back.
pub fn with_command(srv: &mut dyn TableLike, f: impl FnOnce(&mut Map<String, J>) -> Result<()>) -> Result<()> {
    let mut m = command_json(srv);
    let orig = m.clone();
    f(&mut m)?;
    if m == orig {
        return Ok(());
    }
    if let Some(J::String(c)) = m.get("command") {
        srv.insert("command", string(c));
    }
    if let Some(J::Array(args)) = m.get("args") {
        let arr: Array = args.iter().filter_map(J::as_str).collect();
        srv.insert("args", Item::Value(T::Array(arr)));
    }
    Ok(())
}

/// Command and args as JSON, for reading which keys a wrapped server uses.
pub fn command_json(srv: &dyn TableLike) -> Map<String, J> {
    let mut m = Map::new();
    if let Some(c) = srv.get("command").and_then(Item::as_str) {
        m.insert("command".into(), J::from(c));
    }
    if let Some(a) = srv.get("args").and_then(Item::as_array) {
        m.insert("args".into(), J::Array(a.iter().filter_map(|v| v.as_str().map(J::from)).collect()));
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_keep_the_rest_of_the_file() {
        let src = "# my config\nmodel = \"x\" # keep\n\n[mcp_servers.gh]\ncommand = \"npx\"\nargs = [\"-y\", \"gh\"]\n\n[mcp_servers.gh.env]\nA = \"1\" # note\nB = \"2\"\n\n[other]\nk = 1\n";
        let mut doc = parse(src).unwrap();
        let p: Vec<String> = ["mcp_servers", "gh", "env"].map(String::from).to_vec();
        table_mut(&mut doc, &p, false).unwrap().insert("C", string("3"));
        rename(table_mut(&mut doc, &p, false).unwrap(), "A", "AA");
        let out = doc.to_string();
        assert!(out.starts_with("# my config\nmodel = \"x\" # keep\n"), "{out}");
        assert!(out.contains("AA = \"1\" # note\nB = \"2\"\nC = \"3\"\n"), "{out}");
        assert!(out.ends_with("[other]\nk = 1\n"), "{out}");

        // A server without env gets an inline one, right where it is.
        let mut doc = parse("[mcp_servers.a]\ncommand = \"a\"\n\n[x]\n").unwrap();
        let p: Vec<String> = ["mcp_servers", "a", "env"].map(String::from).to_vec();
        table_mut(&mut doc, &p, true).unwrap().insert("K", string("v"));
        assert_eq!(doc.to_string(), "[mcp_servers.a]\ncommand = \"a\"\nenv = { K = \"v\" }\n\n[x]\n");
    }
}
