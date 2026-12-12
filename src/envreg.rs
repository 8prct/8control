//! Windows environment variables in the registry: the user's own
//! (`HKEY_CURRENT_USER\Environment`, what `setx` and the "Edit environment
//! variables" dialog write) and the system's (read-only here).
//!
//! The backend lives in `Ctx`: the real registry on Windows, a JSON file in
//! tests (on every system), or none on macOS and Linux.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// A registry value. `expand` is `REG_EXPAND_SZ` (text such as
/// `%USERPROFILE%\bin` that Windows expands when a program starts), otherwise
/// `REG_SZ`. The text is kept exactly as stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegValue {
    pub data: String,
    pub expand: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RegScope {
    User,
    System,
}

impl RegScope {
    pub fn key_name(self) -> &'static str {
        match self {
            RegScope::User => r"HKEY_CURRENT_USER\Environment",
            RegScope::System => r"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    /// No registry (macOS, Linux).
    None,
    /// The real registry. `user_key` is under HKEY_CURRENT_USER: `Environment`,
    /// or a throwaway key in tests.
    Native { user_key: String },
    /// A JSON file `{"user": {NAME: RegValue}, "system": {…}}`, for tests.
    Fake(PathBuf),
}

impl Backend {
    pub fn is_none(&self) -> bool {
        *self == Backend::None
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
const SYSTEM_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

#[derive(Default, Serialize, Deserialize)]
struct FakeFile {
    #[serde(default)]
    user: BTreeMap<String, RegValue>,
    #[serde(default)]
    system: BTreeMap<String, RegValue>,
}

fn load_fake(f: &PathBuf) -> Result<FakeFile> {
    match std::fs::read_to_string(f) {
        Ok(s) => serde_json::from_str(&s).with_context(|| format!("{} is not a valid fake registry", f.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FakeFile::default()),
        Err(e) => Err(e.into()),
    }
}

/// Windows variable names ignore case: `Path` and `PATH` are one variable.
pub fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Every text value in a scope, sorted by name.
pub fn read(b: &Backend, scope: RegScope) -> Result<Vec<(String, RegValue)>> {
    match b {
        Backend::None => Ok(Vec::new()),
        Backend::Fake(f) => {
            let mut ff = load_fake(f)?;
            let m = match scope {
                RegScope::User => std::mem::take(&mut ff.user),
                RegScope::System => std::mem::take(&mut ff.system),
            };
            Ok(m.into_iter().collect())
        }
        Backend::Native { user_key } => native::read(user_key, scope),
    }
}

/// One of the user's values.
pub fn get(b: &Backend, name: &str) -> Result<Option<RegValue>> {
    match b {
        Backend::None => Ok(None),
        // Like the registry, the fake ignores the case of names.
        Backend::Fake(f) => Ok(load_fake(f)?.user.into_iter().find(|(k, _)| same_name(k, name)).map(|(_, v)| v)),
        Backend::Native { user_key } => native::get(user_key, name),
    }
}

/// Set (or with None, delete) one of the user's values.
pub fn put(b: &Backend, name: &str, v: Option<&RegValue>) -> Result<()> {
    match b {
        Backend::None => bail!("this system has no registry"),
        Backend::Fake(f) => {
            let mut ff = load_fake(f)?;
            // Like the registry: an existing value keeps its name's case.
            let key = ff.user.keys().find(|k| same_name(k, name)).cloned().unwrap_or_else(|| name.into());
            match v {
                Some(v) => ff.user.insert(key, v.clone()),
                None => ff.user.remove(&key),
            };
            std::fs::write(f, serde_json::to_string_pretty(&ff)?)?;
            Ok(())
        }
        Backend::Native { user_key } => native::put(user_key, name, v),
    }
}

/// Tell running programs the environment changed, so programs started from
/// now on (Explorer, Claude Desktop, new terminals) see it. Only for the real
/// `Environment` key; a failure is a warning.
pub fn broadcast(b: &Backend) {
    if let Backend::Native { user_key } = b
        && user_key == "Environment"
    {
        native::broadcast();
    }
}

#[cfg(windows)]
mod native {
    use super::{RegScope, RegValue, SYSTEM_KEY};
    use anyhow::{Context, Result};
    use std::borrow::Cow;
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_EXPAND_SZ, REG_SZ, RegType};

    fn open(user_key: &str, scope: RegScope, write: bool) -> std::io::Result<RegKey> {
        let (root, path) = match scope {
            RegScope::User => (HKEY_CURRENT_USER, user_key),
            RegScope::System => (HKEY_LOCAL_MACHINE, SYSTEM_KEY),
        };
        let root = RegKey::predef(root);
        if write {
            root.create_subkey_with_flags(path, KEY_READ | KEY_WRITE).map(|(k, _)| k)
        } else {
            root.open_subkey_with_flags(path, KEY_READ)
        }
    }

    fn text(bytes: &[u8]) -> String {
        let wide: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        String::from_utf16_lossy(&wide[..end])
    }

    fn convert(v: &winreg::RegValue) -> Option<RegValue> {
        let expand = match v.vtype {
            REG_SZ => false,
            REG_EXPAND_SZ => true,
            _ => return None,
        };
        Some(RegValue { data: text(&v.bytes), expand })
    }

    pub fn read(user_key: &str, scope: RegScope) -> Result<Vec<(String, RegValue)>> {
        let key = match open(user_key, scope, false) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("could not open {}", scope.key_name())),
        };
        let mut out = Vec::new();
        for item in key.enum_values() {
            let (name, v) = item.with_context(|| format!("could not read {}", scope.key_name()))?;
            if let Some(v) = convert(&v) {
                out.push((name, v));
            }
        }
        out.sort_by_key(|(name, _)| name.to_lowercase());
        Ok(out)
    }

    pub fn get(user_key: &str, name: &str) -> Result<Option<RegValue>> {
        let key = match open(user_key, RegScope::User, false) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        match key.get_raw_value(name) {
            Ok(v) => Ok(convert(&v)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("could not read {name}")),
        }
    }

    pub fn put(user_key: &str, name: &str, v: Option<&RegValue>) -> Result<()> {
        let key = open(user_key, RegScope::User, true).context("could not open your environment for writing")?;
        match v {
            Some(v) => {
                let mut bytes: Vec<u8> = v.data.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
                bytes.shrink_to_fit();
                let vtype: RegType = if v.expand { REG_EXPAND_SZ } else { REG_SZ };
                key.set_raw_value(name, &winreg::RegValue { bytes: Cow::Owned(bytes), vtype })
                    .with_context(|| format!("could not write {name}"))
            }
            None => match key.delete_value(name) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e).with_context(|| format!("could not delete {name}")),
            },
        }
    }

    /// WM_SETTINGCHANGE with "Environment", as the System Properties dialog
    /// sends it, so Explorer and new programs pick up the change.
    pub fn broadcast() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
        };
        let what: Vec<u16> = "Environment".encode_utf16().chain([0]).collect();
        let mut result = 0usize;
        // SAFETY: `what` is a NUL-terminated UTF-16 string that outlives the call.
        let ok = unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                what.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                5000,
                &mut result,
            )
        };
        if ok == 0 {
            eprintln!("warning: could not tell running programs about the change; sign out and in if one does not see it");
        }
    }
}

#[cfg(not(windows))]
mod native {
    use super::{RegScope, RegValue};
    use anyhow::{Result, bail};

    pub fn read(_: &str, _: RegScope) -> Result<Vec<(String, RegValue)>> {
        bail!("the Windows registry is only available on Windows")
    }
    pub fn get(_: &str, _: &str) -> Result<Option<RegValue>> {
        bail!("the Windows registry is only available on Windows")
    }
    pub fn put(_: &str, _: &str, _: Option<&RegValue>) -> Result<()> {
        bail!("the Windows registry is only available on Windows")
    }
    pub fn broadcast() {}
}
