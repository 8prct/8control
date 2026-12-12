//! Audit: plaintext secrets, names defined in several places, and `.env`
//! files with secrets that git would commit.

use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::discover::Inventory;
use crate::model::{EnvVar, Source, Value};

#[derive(Serialize, Default)]
pub struct Report {
    /// (name, location id)
    pub plaintext_secrets: Vec<(String, String)>,
    /// Same name, different plaintext values: (name, location ids)
    pub conflicts: Vec<(String, Vec<String>)>,
    /// Same name and value in several places: (name, location ids)
    pub duplicates: Vec<(String, Vec<String>)>,
    /// `.env` files with secrets that are not git-ignored
    pub unignored_env_files: Vec<PathBuf>,
}

impl Report {
    pub fn is_clean(&self) -> bool {
        self.plaintext_secrets.is_empty() && self.conflicts.is_empty() && self.unignored_env_files.is_empty()
    }
}

pub fn scan(inv: &Inventory) -> Report {
    let mut r = Report::default();
    for v in inv.vars.iter().filter(|v| v.plaintext_secret()) {
        r.plaintext_secrets.push((v.name.clone(), v.loc.id.clone()));
    }
    let mut groups: BTreeMap<&str, Vec<&EnvVar>> = BTreeMap::new();
    // Lines like PATH="$HOME/bin:$PATH" build on each other on purpose.
    for v in inv.vars.iter().filter(|v| !matches!(v.value, Value::Expansion(_))) {
        groups.entry(&v.name).or_default().push(v);
    }
    for (name, vars) in groups.into_iter().filter(|(_, v)| v.len() > 1) {
        let ids: Vec<String> = vars.iter().map(|v| v.loc.id.clone()).collect();
        let mut plain: Vec<&str> = vars
            .iter()
            .filter_map(|v| match &v.value {
                Value::Plain(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        plain.sort();
        plain.dedup();
        if plain.len() > 1 {
            r.conflicts.push((name.into(), ids));
        } else {
            r.duplicates.push((name.into(), ids));
        }
    }
    let mut files: Vec<&Path> = inv
        .vars
        .iter()
        .filter(|v| v.loc.source == Source::Dotenv && v.plaintext_secret())
        .filter_map(|v| v.loc.target.file())
        .collect();
    files.dedup();
    for f in files {
        if !git_ignored(f) {
            r.unignored_env_files.push(f.to_path_buf());
        }
    }
    r
}

/// True when git ignores the file, or the folder is not a git repository.
fn git_ignored(file: &Path) -> bool {
    let Some(dir) = file.parent() else { return true };
    match Command::new("git").arg("-C").arg(dir).args(["check-ignore", "-q"]).arg(file).stderr(std::process::Stdio::null()).status() {
        Ok(s) => s.code() != Some(1),
        Err(_) => true,
    }
}
