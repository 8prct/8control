//! Copying text to the macOS clipboard with `pbcopy`.

use anyhow::{Context, Result, ensure};
use std::io::Write;
use std::process::{Command, Stdio};

pub fn copy(text: &str) -> Result<()> {
    let mut child = Command::new("pbcopy")
        .stdin(Stdio::piped())
        .spawn()
        .context("could not run pbcopy")?;
    child.stdin.take().context("pbcopy has no stdin")?.write_all(text.as_bytes())?;
    ensure!(child.wait()?.success(), "pbcopy failed");
    Ok(())
}
