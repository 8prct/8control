use serde::Serialize;
use std::path::{Path, PathBuf};

use crate::ctx::Ctx;
use crate::detect;
use crate::envreg::RegScope;

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// `env` in a Claude Code settings.json
    ClaudeSettings,
    /// MCP server in `~/.claude.json` (user or local scope)
    ClaudeMcp,
    /// MCP server in a project's `.mcp.json`
    ProjectMcp,
    /// MCP server in Claude Desktop's config
    DesktopMcp,
    /// MCP server in Codex's `config.toml`
    CodexMcp,
    /// `[shell_environment_policy] set` in Codex's `config.toml`
    CodexShell,
    Shell,
    Dotenv,
    /// Windows user environment variables (HKEY_CURRENT_USER\Environment)
    WinUser,
    /// Windows system environment variables (read-only)
    WinSystem,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::ClaudeSettings => "settings",
            Source::ClaudeMcp => "mcp",
            Source::ProjectMcp => "project-mcp",
            Source::DesktopMcp => "desktop",
            Source::CodexMcp => "codex",
            Source::CodexShell => "codex-shell",
            Source::Shell => "shell",
            Source::Dotenv => "dotenv",
            Source::WinUser => "user-env",
            Source::WinSystem => "system-env",
        }
    }
    pub fn is_mcp(self) -> bool {
        matches!(self, Source::ClaudeMcp | Source::ProjectMcp | Source::DesktopMcp | Source::CodexMcp)
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum LineStyle {
    Shell,
    Dotenv,
}

/// The place in a file where variables are stored.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "format", rename_all = "kebab-case")]
pub enum Target {
    /// A JSON object reached through `path` (for example `["env"]` or
    /// `["mcpServers", "github", "env"]`).
    Json { file: PathBuf, path: Vec<String> },
    /// A TOML table reached through `path` (Codex's `config.toml`).
    Toml { file: PathBuf, path: Vec<String> },
    /// `NAME=value` lines.
    Lines { file: PathBuf, style: LineStyle },
    /// Windows environment variables in the registry.
    Registry {
        scope: RegScope,
        /// Where to read and write it (from `Ctx`).
        #[serde(skip)]
        backend: crate::envreg::Backend,
    },
}

impl Target {
    /// The file this lives in; None for the registry.
    pub fn file(&self) -> Option<&Path> {
        match self {
            Target::Json { file, .. } | Target::Toml { file, .. } | Target::Lines { file, .. } => Some(file),
            Target::Registry { .. } => None,
        }
    }

    /// Where it lives, for display: `~/…` or the registry key.
    pub fn place(&self, ctx: &Ctx) -> String {
        match self {
            Target::Registry { scope, .. } => scope.key_name().into(),
            other => ctx.tilde(other.file().expect("file targets have a file")),
        }
    }

    /// A file target whose file does not exist yet.
    pub fn is_new_file(&self) -> bool {
        self.file().is_some_and(|f| !f.exists())
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Location {
    /// Short id used by `--target`, such as `settings`, `mcp:github` or
    /// `dotenv:.env@~/code/app`.
    pub id: String,
    pub source: Source,
    /// Project folder, or None for user-level places.
    pub scope: Option<PathBuf>,
    pub server: Option<String>,
    pub target: Target,
}

impl Location {
    /// Does a `--target` spec name this location? Specs without `@scope` match
    /// user-level places and places in the current project.
    pub fn matches(&self, spec: &str, cwd: &Path) -> bool {
        if spec == self.id {
            return true;
        }
        let base = match &self.scope {
            Some(_) => self.id.rsplit_once('@').map_or(self.id.as_str(), |(b, _)| b),
            None => self.id.as_str(),
        };
        if !self.scope.as_deref().is_none_or(|s| s == cwd) {
            return false;
        }
        spec == base
            || (spec == "shell" && base == "shell:.zshrc")
            || (spec == "dotenv" && base == "dotenv:.env")
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
pub enum Value {
    Plain(String),
    /// Stored in the macOS Keychain, under service `8control` and the var's name.
    Keychain,
    /// Refers to other variables, such as `${HOME}/bin` (kept as written).
    Expansion(String),
}

#[derive(Clone, Debug, Serialize)]
pub struct EnvVar {
    pub name: String,
    pub value: Value,
    /// Name or value looks like a credential.
    pub secret: bool,
    #[serde(rename = "location")]
    pub loc: Location,
}

impl EnvVar {
    pub fn plaintext_secret(&self) -> bool {
        self.secret && matches!(self.value, Value::Plain(_))
    }

    pub fn display(&self, reveal: bool) -> String {
        match &self.value {
            Value::Keychain => "[keychain]".into(),
            Value::Expansion(raw) => raw.clone(),
            Value::Plain(v) if self.secret && !reveal => detect::mask(v),
            Value::Plain(v) => v.clone(),
        }
    }
}
