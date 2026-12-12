//! Copying text to the system clipboard.

use anyhow::{Context, Result};

pub fn copy(text: &str) -> Result<()> {
    let mut cb = arboard::Clipboard::new().context("could not open the clipboard")?;
    cb.set_text(text).context("could not copy to the clipboard")
}
