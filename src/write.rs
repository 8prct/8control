//! Safe file writes: check nothing changed since the preview, back up, write
//! atomically, and undo from the last backup.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::ctx::Ctx;
use crate::detect;
use crate::envreg::{self, RegValue};

#[derive(Clone, Debug)]
pub struct Change {
    pub file: PathBuf,
    /// None when the file does not exist yet.
    pub before: Option<String>,
    pub after: String,
}

impl Change {
    pub fn is_noop(&self) -> bool {
        self.before.as_deref() == Some(self.after.as_str())
    }

    /// Unified diff, with the `mask` strings hidden.
    pub fn diff(&self, ctx: &Ctx, mask: &[String]) -> String {
        let name = ctx.tilde(&self.file);
        let before = self.before.as_deref().unwrap_or("");
        let old_name = if self.before.is_some() { name.clone() } else { "/dev/null".into() };
        let d = similar::TextDiff::from_lines(before, self.after.as_str());
        let text = d.unified_diff().context_radius(2).header(&old_name, &name).to_string();
        mask_text(text, mask)
    }
}

/// A change to one Windows user environment variable. `before` is what the
/// preview saw; None means the variable does not exist (before) or is deleted
/// (after).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegChange {
    pub name: String,
    pub before: Option<RegValue>,
    pub after: Option<RegValue>,
}

impl RegChange {
    pub fn is_noop(&self) -> bool {
        self.before == self.after
    }

    /// `user-env: NAME  old → new`, with the `mask` strings hidden.
    pub fn line(&self, mask: &[String]) -> String {
        let show = |v: &Option<RegValue>, none: &str| v.as_ref().map_or(none.to_string(), |v| v.data.clone());
        let text = format!("user-env: {}  {} → {}", self.name, show(&self.before, "(none)"), show(&self.after, "(deleted)"));
        mask_text(text, mask)
    }
}

pub fn mask_text(mut s: String, mask: &[String]) -> String {
    let mut m: Vec<&String> = mask.iter().filter(|m| m.len() >= 4).collect();
    m.sort_by_key(|x| std::cmp::Reverse(x.len()));
    for x in m {
        s = s.replace(x.as_str(), &detect::mask(x));
    }
    s
}

pub fn read_opt(p: &Path) -> Result<Option<String>> {
    match fs::read_to_string(p) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("could not read {}", p.display())),
    }
}

#[derive(Serialize, Deserialize)]
struct Entry {
    original: PathBuf,
    /// None when 8control created the file.
    backup: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    entries: Vec<Entry>,
    /// Windows variables, with their values before the change.
    #[serde(default)]
    registry: Vec<RegChange>,
}

/// Write the changes. Returns the backup folder, or None when nothing changed.
pub fn apply(ctx: &Ctx, changes: &[Change], reg: &[RegChange]) -> Result<Option<PathBuf>> {
    let changes: Vec<&Change> = changes.iter().filter(|c| !c.is_noop()).collect();
    let reg: Vec<RegChange> = reg.iter().filter(|c| !c.is_noop()).cloned().collect();
    if changes.is_empty() && reg.is_empty() {
        return Ok(None);
    }
    for r in &reg {
        if envreg::get(&ctx.registry, &r.name)? != r.before {
            bail!("user-env: {} changed after the preview, so nothing was written. Run the command again.", r.name);
        }
    }
    for c in &changes {
        if read_opt(&c.file)? != c.before {
            bail!(
                "{} changed on disk after the preview, so nothing was written. Run the command again.",
                ctx.tilde(&c.file)
            );
        }
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    let dir = ctx.backups_dir().join(stamp);
    fs::create_dir_all(&dir)?;
    set_mode(&dir, 0o700)?;
    let mut entries = Vec::new();
    for (i, c) in changes.iter().enumerate() {
        let backup = match &c.before {
            Some(b) => {
                let fname = c.file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let p = dir.join(format!("{i}-{fname}"));
                write_new(&p, b, 0o600)?;
                Some(p)
            }
            None => None,
        };
        entries.push(Entry { original: c.file.clone(), backup });
    }
    let manifest = Manifest { entries, registry: reg.clone() };
    write_new(&dir.join("manifest.json"), &serde_json::to_string_pretty(&manifest)?, 0o600)?;
    for c in &changes {
        atomic_write(&c.file, &c.after)?;
    }
    for r in &reg {
        envreg::put(&ctx.registry, &r.name, r.after.as_ref())?;
    }
    if !reg.is_empty() {
        envreg::broadcast(&ctx.registry);
    }
    Ok(Some(dir))
}

/// Open for writing, created with `mode` on Unix. Windows has no modes; files
/// under the user's profile are private to them already.
fn create(p: &Path, mode: u32) -> std::io::Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, mode);
    #[cfg(not(unix))]
    let _ = mode;
    o.open(p)
}

fn set_mode(p: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(p, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (p, mode);
        Ok(())
    }
}

fn write_new(p: &Path, content: &str, mode: u32) -> Result<()> {
    let mut f = create(p, mode)?;
    f.write_all(content.as_bytes())?;
    Ok(())
}

/// Replace a file in one step. Symlinks (dotfile managers) are followed, so the
/// link stays and its target is updated.
pub fn atomic_write(path: &Path, content: &str) -> Result<()> {
    let real = if path.is_symlink() { fs::canonicalize(path)? } else { path.to_path_buf() };
    let parent = real.parent().context("file has no parent folder")?;
    fs::create_dir_all(parent)?;
    let fname = real.file_name().context("no file name")?.to_string_lossy().into_owned();
    let perms = fs::metadata(&real).ok().map(|m| m.permissions());
    let tmp = parent.join(format!(".{fname}.8control-tmp"));
    {
        let mut f = create(&tmp, 0o600)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    match perms {
        Some(p) => fs::set_permissions(&tmp, p)?,
        // New .env files hold secrets: owner only. Others get the usual mode.
        None if fname.starts_with(".env") => set_mode(&tmp, 0o600)?,
        None => set_mode(&tmp, 0o644)?,
    }
    fs::rename(&tmp, &real).with_context(|| format!("could not write {}", real.display()))?;
    Ok(())
}

/// The newest backup that has not been undone yet.
fn latest_backup(ctx: &Ctx) -> Result<Option<PathBuf>> {
    let dir = ctx.backups_dir();
    if !dir.exists() {
        return Ok(None);
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(&dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && !p.to_string_lossy().ends_with(".undone"))
        .collect();
    dirs.sort();
    Ok(dirs.pop())
}

/// Files the next `undo` would restore (and whether each will be deleted).
/// What the next `undo` restores.
pub struct UndoPreview {
    pub dir: PathBuf,
    /// Each file, and whether undo deletes it (8control created it).
    pub files: Vec<(PathBuf, bool)>,
    /// Windows user variables that get their old values back.
    pub registry: Vec<String>,
}

pub fn undo_preview(ctx: &Ctx) -> Result<Option<UndoPreview>> {
    let Some(dir) = latest_backup(ctx)? else { return Ok(None) };
    let m: Manifest = serde_json::from_str(&fs::read_to_string(dir.join("manifest.json"))?)?;
    Ok(Some(UndoPreview {
        dir,
        files: m.entries.into_iter().map(|e| (e.original, e.backup.is_none())).collect(),
        registry: m.registry.into_iter().map(|r| r.name).collect(),
    }))
}

/// Put back the files and Windows variables from the newest backup. Files
/// 8control created are removed. Returns the places restored.
pub fn undo(ctx: &Ctx) -> Result<Vec<String>> {
    let Some(dir) = latest_backup(ctx)? else { bail!("There is nothing to undo.") };
    let m: Manifest = serde_json::from_str(&fs::read_to_string(dir.join("manifest.json"))?)?;
    let mut done = Vec::new();
    for e in m.entries {
        match &e.backup {
            Some(b) => atomic_write(&e.original, &fs::read_to_string(b)?)?,
            None => match fs::remove_file(&e.original) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
                _ => {}
            },
        }
        done.push(ctx.tilde(&e.original));
    }
    for r in m.registry.iter().rev() {
        envreg::put(&ctx.registry, &r.name, r.before.as_ref())?;
    }
    if !m.registry.is_empty() {
        envreg::broadcast(&ctx.registry);
        done.push("user-env".into());
    }
    let mut undone = dir.clone().into_os_string();
    undone.push(".undone");
    fs::rename(&dir, undone)?;
    Ok(done)
}
