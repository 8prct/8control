use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value as J;
use std::path::{Path, PathBuf};

/// Where things live. Tests build one around a temporary home directory.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub home: PathBuf,
    pub cwd: PathBuf,
    /// Absolute path written into wrapped MCP server commands.
    pub exe: PathBuf,
    /// Codex's config folder: `$CODEX_HOME`, or `~/.codex`.
    pub codex_home: PathBuf,
    /// Where Windows environment variables are read and written.
    pub registry: crate::envreg::Backend,
    /// `exe` is an installed copy (not a download that may move).
    pub installed: bool,
    /// Where `8control install` puts the binary.
    pub install_dir: PathBuf,
    /// Claude Desktop's config file.
    desktop_config: PathBuf,
}

#[derive(Deserialize, Default)]
struct Config {
    /// Extra project folders to scan, besides the ones Claude Code knows about.
    #[serde(default)]
    extra_projects: Vec<PathBuf>,
    /// Extra `NAME=value` files to scan, added with `8control import`.
    #[serde(default)]
    extra_files: Vec<PathBuf>,
}

/// Env files that are templates or encrypted, not real values.
fn template(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["example", "sample", "template", "dist", "default", "schema", "vault"]
        .iter()
        .any(|w| n.contains(w))
}

fn is_small_file(p: &Path) -> bool {
    p.metadata().is_ok_and(|m| m.is_file() && m.len() <= 1 << 20)
}

fn files_in(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(&keep))
        .map(|e| e.path())
        .filter(|p| is_small_file(p))
        .collect();
    out.sort();
    out
}

impl Ctx {
    pub fn new(home: PathBuf, cwd: PathBuf, exe: PathBuf) -> Self {
        let codex_home = home.join(".codex");
        let install_dir = crate::platform::install_dir(&home);
        let desktop_config = home.join(crate::platform::desktop_config_rel());
        Self {
            home,
            cwd,
            exe,
            codex_home,
            registry: crate::envreg::Backend::None,
            installed: true,
            install_dir,
            desktop_config,
        }
    }

    pub fn from_env() -> Result<Self> {
        let home = dirs::home_dir().context("could not find your home directory")?;
        let cwd = std::env::current_dir()?;
        // On Windows, ask for the real AppData folders: they can be redirected
        // away from the home folder.
        let (install_dir, desktop_config) = if cfg!(windows) {
            (
                dirs::data_local_dir()
                    .map_or_else(|| crate::platform::install_dir(&home), |d| d.join("Programs").join("8control")),
                dirs::config_dir().map_or_else(
                    || home.join(crate::platform::desktop_config_rel()),
                    |d| d.join("Claude").join("claude_desktop_config.json"),
                ),
            )
        } else {
            (crate::platform::install_dir(&home), home.join(crate::platform::desktop_config_rel()))
        };
        // Prefer an installed copy so wrapped MCP commands keep working after
        // a download is moved or `target/` is cleaned.
        let found = crate::platform::installed_candidates(&home, &install_dir).into_iter().find(|p| p.exists());
        let installed = found.is_some();
        let exe = match found {
            Some(p) => p,
            None => std::env::current_exe()?,
        };
        let codex_home = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map_or_else(|| home.join(".codex"), PathBuf::from);
        let registry = if cfg!(windows) {
            crate::envreg::Backend::Native { user_key: "Environment".into() }
        } else {
            crate::envreg::Backend::None
        };
        Ok(Self { home, cwd, exe, codex_home, registry, installed, install_dir, desktop_config })
    }

    pub fn claude_dir(&self) -> PathBuf {
        self.home.join(".claude")
    }
    pub fn claude_json(&self) -> PathBuf {
        self.home.join(".claude.json")
    }
    pub fn desktop_config(&self) -> PathBuf {
        self.desktop_config.clone()
    }
    pub fn codex_config(&self) -> PathBuf {
        self.codex_home.join("config.toml")
    }
    pub fn config_dir(&self) -> PathBuf {
        self.home.join(".config/8control")
    }
    pub fn config_file(&self) -> PathBuf {
        self.config_dir().join("config.toml")
    }
    fn config(&self) -> Config {
        std::fs::read_to_string(self.config_file())
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// `NAME=value` files outside projects: `~/.env`, `~/.<tool>.env`, and
    /// `env`, `.env` or `*.env` in each `~/.config/<tool>/` folder (where CLI
    /// tools keep API keys), plus files added with `8control import`.
    pub fn user_env_files(&self) -> Vec<PathBuf> {
        let dotted = |n: &str| n == ".env" || (n.starts_with('.') && n.ends_with(".env") && !template(n));
        let mut out = files_in(&self.home, dotted);
        let cfg = self.home.join(".config");
        let mut tools: Vec<PathBuf> = std::fs::read_dir(&cfg)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && *p != self.config_dir())
            .collect();
        tools.sort();
        for t in tools {
            out.extend(files_in(&t, |n| (n == "env" || n == ".env" || n.ends_with(".env")) && !template(n)));
        }
        out.extend(self.config().extra_files.iter().map(|p| self.expand(p)).filter(|p| is_small_file(p)));
        let mut seen = Vec::new();
        out.retain(|p| {
            let keep = !seen.contains(p);
            seen.push(p.clone());
            keep
        });
        out
    }

    /// `.env` files in a project folder: `.env`, `.env.local`, and the others
    /// that exist (`.env.development`, `.env.production.local`, …), but not
    /// templates such as `.env.example`.
    pub fn project_env_files(&self, project: &Path) -> Vec<PathBuf> {
        let mut out = vec![project.join(".env"), project.join(".env.local")];
        for f in files_in(project, |n| n.starts_with(".env.") && !template(n)) {
            if !out.contains(&f) {
                out.push(f);
            }
        }
        out
    }

    /// Imported entries (files and folders) as written in the config, with `~` expanded.
    pub fn imported(&self) -> Vec<PathBuf> {
        let c = self.config();
        c.extra_files.iter().chain(&c.extra_projects).map(|p| self.expand(p)).collect()
    }
    pub fn backups_dir(&self) -> PathBuf {
        self.config_dir().join("backups")
    }
    pub fn shell_files(&self) -> Vec<PathBuf> {
        [".zshrc", ".zprofile", ".zshenv", ".bash_profile", ".bashrc"]
            .iter()
            .map(|f| self.home.join(f))
            .collect()
    }

    /// The project folder for the current directory, unless that is home itself.
    pub fn cwd_project(&self) -> Option<&Path> {
        (self.cwd != self.home).then_some(self.cwd.as_path())
    }

    /// `~/…` form of a path, for display and ids.
    pub fn tilde(&self, p: &Path) -> String {
        match p.strip_prefix(&self.home) {
            Ok(r) if r.as_os_str().is_empty() => "~".into(),
            // Always `/` (Windows too), so ids such as `dotenv:.env@~/code/app`
            // read the same on every system.
            Ok(r) if cfg!(windows) => format!("~/{}", r.to_string_lossy().replace('\\', "/")),
            Ok(r) => format!("~/{}", r.display()),
            Err(_) => p.display().to_string(),
        }
    }

    /// Project folders to scan: those in `~/.claude.json`, extra ones from the
    /// config file, and the current directory. Home itself is left out because
    /// its `.claude/settings.json` is the user settings file.
    pub fn projects(&self, claude_json: Option<&J>) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        if let Some(J::Object(ps)) = claude_json.and_then(|r| r.get("projects")) {
            out.extend(ps.keys().map(PathBuf::from));
        }
        out.extend(self.config().extra_projects.into_iter().map(|p| self.expand(&p)));
        out.extend(self.cwd_project().map(Path::to_path_buf));
        let mut seen = Vec::new();
        out.retain(|p| {
            let keep = p.is_dir() && *p != self.home && !seen.contains(p);
            if keep {
                seen.push(p.clone());
            }
            keep
        });
        out
    }

    /// Expand a leading `~`.
    pub fn expand(&self, p: &Path) -> PathBuf {
        match p.strip_prefix("~") {
            Ok(r) => self.home.join(r),
            Err(_) => p.to_path_buf(),
        }
    }
}
