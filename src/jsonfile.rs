use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value as J};
use std::path::Path;

/// Read a JSON file. A missing file is None; a broken one is an error.
pub fn read(file: &Path) -> Result<Option<J>> {
    match std::fs::read_to_string(file) {
        Ok(s) if s.trim().is_empty() => Ok(Some(J::Object(Map::new()))),
        Ok(s) => serde_json::from_str(&s)
            .map(Some)
            .with_context(|| format!("{} is not valid JSON", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("could not read {}", file.display())),
    }
}

/// Pretty JSON with two-space indent (what Claude Code writes). Keeps the
/// original's trailing newline, or lack of one.
pub fn render(v: &J, orig: &str) -> String {
    let mut s = serde_json::to_string_pretty(v).expect("JSON values always serialize");
    if orig.is_empty() || orig.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// The object at `path`, created along the way when `create` is set.
pub fn obj_mut<'a>(root: &'a mut J, path: &[String], create: bool) -> Result<&'a mut Map<String, J>> {
    let mut cur = root;
    for key in path {
        let map = match cur {
            J::Object(m) => m,
            _ => bail!("expected a JSON object above `{key}`"),
        };
        if !map.contains_key(key) {
            if !create {
                bail!("`{}` not found", path.join("."));
            }
            map.insert(key.clone(), J::Object(Map::new()));
        }
        cur = map.get_mut(key).expect("just checked");
    }
    match cur {
        J::Object(m) => Ok(m),
        _ => Err(anyhow!("`{}` is not a JSON object", path.join("."))),
    }
}
