//! Windows Credential Manager and Linux Secret Service, through keyring-core.

use anyhow::{Context, Result, bail};
use keyring_core::{CredentialStore, Entry, Error};
use std::sync::{Arc, OnceLock};

use super::secrets::service;

fn store() -> Result<Arc<CredentialStore>> {
    static STORE: OnceLock<std::result::Result<Arc<CredentialStore>, String>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            #[cfg(windows)]
            let s = windows_native_keyring_store::Store::new().map(|s| s as Arc<CredentialStore>);
            #[cfg(target_os = "linux")]
            let s = zbus_secret_service_keyring_store::Store::new().map(|s| s as Arc<CredentialStore>);
            s.map_err(|e| unavailable(&e))
        })
        .clone()
        .map_err(anyhow::Error::msg)
}

fn unavailable(e: &Error) -> String {
    if cfg!(target_os = "linux") {
        format!("no Secret Service running; secure needs a desktop keyring ({e})")
    } else {
        format!("could not open Credential Manager: {e}")
    }
}

fn entry(account: &str) -> Result<Entry> {
    Entry::new_in_store(&store()?, &service(), account).with_context(|| format!("bad store entry for {account}"))
}

pub fn get(account: &str) -> Result<Option<String>> {
    match entry(account)?.get_password() {
        Ok(v) => Ok(Some(v)),
        Err(Error::NoEntry) => Ok(None),
        Err(e) => bail!("reading {account} from the store failed: {e}"),
    }
}

pub fn set(account: &str, value: &str) -> Result<()> {
    entry(account)?
        .set_password(value)
        .map_err(|e| anyhow::anyhow!("storing {account} failed: {e}"))?;
    if get(account)?.as_deref() != Some(value) {
        bail!("storing {account} could not be verified");
    }
    Ok(())
}

pub fn delete(account: &str) -> Result<()> {
    match entry(account)?.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(e) => bail!("deleting {account} from the store failed: {e}"),
    }
}
