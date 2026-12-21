//! Key store (P6.3): Windows Credential Manager (DPAPI-protected, per user) and the Secret
//! Service on Linux (GNOME Keyring, KWallet), through the `keyring` crate.
//!
//! A Linux session with no Secret Service (a bare window manager, a headless box) falls back to
//! the core's 0600 files in the data folder, and says so in the log.

use std::sync::Arc;

use anyhow::Result;
use ferry_core::keystore::KeyStore;

const SERVICE: &str = "dev.ferry.desktop";

/// The OS key store.
pub struct OsKeyStore;

fn entry(name: &str) -> Result<keyring::Entry> {
    Ok(keyring::Entry::new(SERVICE, name)?)
}

impl KeyStore for OsKeyStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        match entry(name)?.get_secret() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn put(&self, name: &str, value: &[u8]) -> Result<()> {
        Ok(entry(name)?.set_secret(value)?)
    }

    fn delete(&self, name: &str) -> Result<()> {
        match entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

impl OsKeyStore {
    /// Writes, reads back and deletes a probe entry.
    pub fn probe() -> Result<Self> {
        let s = OsKeyStore;
        let v: [u8; 8] = rand::random();
        s.put("probe", &v)?;
        let back = s.get("probe")?;
        s.delete("probe")?;
        anyhow::ensure!(
            back.as_deref() == Some(&v[..]),
            "key store read back something else"
        );
        Ok(s)
    }
}

/// The store to give the core: the OS's, or `None` (the core's own files) without one.
pub fn store() -> Option<Arc<dyn KeyStore>> {
    match OsKeyStore::probe() {
        Ok(s) => Some(Arc::new(s)),
        Err(e) => {
            tracing::warn!("no OS key store ({e:#}); keys stay in 0600 files in the data folder");
            None
        }
    }
}
