//! macOS Keychain access through the `security` tool.
//!
//! Using `security` for every read and write (instead of a library linked into
//! 8control) keeps the item's access list on `/usr/bin/security`, so the shell
//! lines that read it at startup never trigger a permission prompt.

use anyhow::{Context, Result, bail};
use std::io::Write;
use std::process::{Command, Stdio};

/// Keychain service name. Items use the variable name as the account.
pub const SERVICE: &str = "8control";

/// Tests can point this at a throwaway service.
fn service() -> String {
    std::env::var("EIGHTCONTROL_KEYCHAIN_SERVICE").unwrap_or_else(|_| SERVICE.into())
}

const NOT_FOUND: i32 = 44;

pub fn get(account: &str) -> Result<Option<String>> {
    let out = Command::new("security")
        .args(["find-generic-password", "-s", &service(), "-a", account, "-w"])
        .output()
        .context("could not run `security`")?;
    if out.status.success() {
        let mut s = String::from_utf8(out.stdout).context("Keychain value is not UTF-8")?;
        if s.ends_with('\n') {
            s.pop();
        }
        return Ok(Some(s));
    }
    if out.status.code() == Some(NOT_FOUND) {
        return Ok(None);
    }
    bail!("Keychain read for {account} failed: {}", String::from_utf8_lossy(&out.stderr).trim())
}

/// Store a value. It goes to `security` on stdin as hex, so it never shows up
/// in the process list.
pub fn set(account: &str, value: &str) -> Result<()> {
    let hex: String = value.bytes().map(|b| format!("{b:02x}")).collect();
    let mut child = Command::new("security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not run `security`")?;
    {
        let mut stdin = child.stdin.take().expect("piped stdin");
        writeln!(stdin, "add-generic-password -U -s {} -a {account} -X {hex}", service())?;
    }
    let out = child.wait_with_output()?;
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() || !err.trim().is_empty() {
        bail!("Keychain write for {account} failed: {}", err.trim());
    }
    if get(account)?.as_deref() != Some(value) {
        bail!("Keychain write for {account} could not be verified");
    }
    Ok(())
}

pub fn delete(account: &str) -> Result<()> {
    let out = Command::new("security")
        .args(["delete-generic-password", "-s", &service(), "-a", account])
        .output()
        .context("could not run `security`")?;
    if out.status.success() || out.status.code() == Some(NOT_FOUND) {
        Ok(())
    } else {
        bail!("Keychain delete for {account} failed: {}", String::from_utf8_lossy(&out.stderr).trim())
    }
}
