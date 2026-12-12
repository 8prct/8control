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
}

#[derive(Deserialize, Default)]
struct Config {
    /// Extra project folders to scan, besides the ones Claude Code knows about.
    #[serde(default)]
    extra_projects: Vec<PathBuf>,
}

impl Ctx {
    pub fn new(home: PathBuf, cwd: PathBuf, exe: PathBuf) -> Self {
        let codex_home = home.join(".codex");
        Self { home, cwd, exe, codex_home }
    }

    pub fn from_env() -> Result<Self> {
        let home = dirs::home_dir().context("could not find your home directory")?;
        let cwd = std::env::current_dir()?;
        // Prefer the installed binary so wrapped MCP commands keep working after
        // `target/` is cleaned.
        let installed = home.join(".cargo/bin/8control");
        let exe = if installed.exists() {
            installed
        } else {
            std::env::current_exe()?
        };
        let codex_home = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map_or_else(|| home.join(".codex"), PathBuf::from);
        Ok(Self { home, cwd, exe, codex_home })
    }

    pub fn claude_dir(&self) -> PathBuf {
        self.home.join(".claude")
    }
    pub fn claude_json(&self) -> PathBuf {
        self.home.join(".claude.json")
    }
    pub fn desktop_config(&self) -> PathBuf {
        self.home
            .join("Library/Application Support/Claude/claude_desktop_config.json")
    }
    pub fn codex_config(&self) -> PathBuf {
        self.codex_home.join("config.toml")
    }
    pub fn config_dir(&self) -> PathBuf {
        self.home.join(".config/8control")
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
        let cfg: Config = std::fs::read_to_string(self.config_dir().join("config.toml"))
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default();
        out.extend(cfg.extra_projects.into_iter().map(|p| self.expand(&p)));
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

    fn expand(&self, p: &Path) -> PathBuf {
        match p.strip_prefix("~") {
            Ok(r) => self.home.join(r),
            Err(_) => p.to_path_buf(),
        }
    }
}
