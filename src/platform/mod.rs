//! Everything that differs between macOS, Windows and Linux: the secret
//! store, the clipboard, checking for a running process, and where Claude
//! Desktop keeps its config.

mod clipboard;
pub mod exec;
#[cfg(any(windows, target_os = "linux"))]
mod keyring_store;
#[cfg(target_os = "macos")]
mod macos;

pub use clipboard::copy as copy_to_clipboard;

/// The secret store: macOS Keychain, Windows Credential Manager or Linux
/// Secret Service. Items use service `8control` and the variable name as
/// the account.
pub mod secrets {
    #[cfg(any(windows, target_os = "linux"))]
    pub use super::keyring_store::{delete, get, set};
    #[cfg(target_os = "macos")]
    pub use super::macos::{delete, get, set};

    pub const SERVICE: &str = "8control";

    /// Tests point this at a throwaway service.
    pub fn service() -> String {
        std::env::var("EIGHTCONTROL_KEYCHAIN_SERVICE").unwrap_or_else(|_| SERVICE.into())
    }

    /// What the store is called on this system, for messages.
    pub const STORE: &str = if cfg!(target_os = "macos") {
        "Keychain"
    } else if cfg!(windows) {
        "Credential Manager"
    } else {
        "Secret Service"
    };

    pub fn store_name() -> &'static str {
        STORE
    }
}

/// Is a process with this name running? (`claude` matches `claude.exe` on Windows.)
pub fn process_running(name: &str) -> bool {
    if cfg!(windows) {
        let image = format!("{name}.exe");
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("IMAGENAME eq {image}"), "/NH"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).to_lowercase().contains(&image))
    } else {
        std::process::Command::new("pgrep")
            .args(["-x", name])
            .output()
            .is_ok_and(|o| o.status.success())
    }
}

/// Where `8control install` puts the binary, for a home folder laid out the
/// usual way. On Windows, `Ctx::from_env` asks the system for
/// `%LOCALAPPDATA%` instead (it can be redirected).
pub fn install_dir(home: &std::path::Path) -> std::path::PathBuf {
    if cfg!(windows) {
        home.join(r"AppData\Local\Programs\8control")
    } else {
        home.join(".local/bin")
    }
}

/// The binary's file name on this system.
pub const EXE_NAME: &str = if cfg!(windows) { "8control.exe" } else { "8control" };

/// Installed copies, in order of preference. Wrapped MCP servers point at
/// one of these, so they keep working when a downloaded copy is moved.
pub fn installed_candidates(home: &std::path::Path, install_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if !cfg!(windows) {
        out.push(home.join(".cargo/bin").join(EXE_NAME));
    }
    out.push(install_dir.join(EXE_NAME));
    out
}

/// Claude Desktop's config file, relative to the home folder.
pub fn desktop_config_rel() -> &'static str {
    if cfg!(target_os = "macos") {
        "Library/Application Support/Claude/claude_desktop_config.json"
    } else if cfg!(windows) {
        r"AppData\Roaming\Claude\claude_desktop_config.json"
    } else {
        ".config/Claude/claude_desktop_config.json"
    }
}
