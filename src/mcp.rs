//! Wrapping MCP server commands so they get secrets from the Keychain.
//!
//! A wrapped server looks like this:
//!
//! ```json
//! { "command": "/Users/me/.cargo/bin/8control",
//!   "args": ["exec", "--key", "GITHUB_TOKEN", "--", "npx", "-y", "server-github"] }
//! ```
//!
//! The `--key` list is the record of which variables come from the Keychain.

use anyhow::{Context, Result};
use serde_json::{Map, Value as J};
use std::path::Path;

pub fn is_8control(cmd: &str) -> bool {
    Path::new(cmd).file_name().is_some_and(|f| f == "8control")
}

/// Keychain-backed variable names, if the server is wrapped by 8control.
pub fn exec_keys(srv: &Map<String, J>) -> Option<Vec<String>> {
    if !is_8control(srv.get("command")?.as_str()?) {
        return None;
    }
    let args = srv.get("args")?.as_array()?;
    if args.first()?.as_str()? != "exec" {
        return None;
    }
    let mut keys = Vec::new();
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str()? {
            "--" => break,
            "--key" => keys.push(it.next()?.as_str()?.to_string()),
            _ => {}
        }
    }
    Some(keys)
}

fn args_mut(srv: &mut Map<String, J>) -> &mut Vec<J> {
    srv.get_mut("args").and_then(J::as_array_mut).expect("wrapped server has args")
}

fn dashdash(args: &[J]) -> Result<usize> {
    args.iter()
        .position(|a| a.as_str() == Some("--"))
        .context("8control exec arguments have no `--`")
}

/// Make the server read `key` from the Keychain.
pub fn wrap(srv: &mut Map<String, J>, exe: &Path, key: &str) -> Result<()> {
    if let Some(keys) = exec_keys(srv) {
        if !keys.iter().any(|k| k == key) {
            let args = args_mut(srv);
            let pos = dashdash(args)?;
            args.insert(pos, J::from(key));
            args.insert(pos, J::from("--key"));
        }
        return Ok(());
    }
    let cmd = srv
        .get("command")
        .and_then(J::as_str)
        .context("MCP server has no command")?
        .to_string();
    let orig: Vec<J> = srv.get("args").and_then(J::as_array).cloned().unwrap_or_default();
    let mut args = vec![J::from("exec"), J::from("--key"), J::from(key), J::from("--"), J::from(cmd)];
    args.extend(orig);
    srv.insert("command".into(), J::from(exe.to_string_lossy().as_ref()));
    srv.insert("args".into(), J::Array(args));
    Ok(())
}

/// Stop reading `key` from the Keychain. When no keys are left, the original
/// command is put back.
pub fn unwrap_key(srv: &mut Map<String, J>, key: &str) -> Result<()> {
    exec_keys(srv).context("this MCP server is not wrapped by 8control")?;
    let args = args_mut(srv);
    let dd = dashdash(args)?;
    if let Some(i) = (1..dd).find(|&i| {
        args[i].as_str() == Some("--key") && args.get(i + 1).and_then(J::as_str) == Some(key)
    }) {
        args.drain(i..i + 2);
    }
    if exec_keys(srv).is_some_and(|k| k.is_empty()) {
        let args = args_mut(srv);
        let dd = dashdash(args)?;
        let mut rest = args.split_off(dd + 1);
        anyhow::ensure!(!rest.is_empty(), "8control exec has no command after `--`");
        let cmd = rest.remove(0);
        srv.insert("command".into(), cmd);
        srv.insert("args".into(), J::Array(rest));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: J) -> Map<String, J> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn wrap_and_unwrap_round_trip() {
        let orig = obj(json!({"command": "npx", "args": ["-y", "srv"], "env": {}}));
        let mut s = orig.clone();
        let exe = Path::new("/bin/8control");
        wrap(&mut s, exe, "A").unwrap();
        wrap(&mut s, exe, "B").unwrap();
        wrap(&mut s, exe, "B").unwrap();
        assert_eq!(
            J::Object(s.clone()),
            json!({"command": "/bin/8control",
                   "args": ["exec", "--key", "A", "--key", "B", "--", "npx", "-y", "srv"], "env": {}})
        );
        assert_eq!(exec_keys(&s), Some(vec!["A".into(), "B".into()]));
        unwrap_key(&mut s, "A").unwrap();
        assert_eq!(exec_keys(&s), Some(vec!["B".into()]));
        unwrap_key(&mut s, "B").unwrap();
        assert_eq!(s, orig);
        assert_eq!(exec_keys(&s), None);
    }
}
