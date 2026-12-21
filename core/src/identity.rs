//! This device's long-term identity: an Ed25519 key (iroh `SecretKey`). The public key is
//! the Device ID. Also holds the 32-byte presence key we hand to peers at pairing.
//! Both live in a [`KeyStore`] (S3, T20); see [`crate::keystore`].

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use iroh::SecretKey;

use crate::keystore::{self, DEVICE_KEY, KeyStore, PRESENCE_KEY};

pub struct Identity {
    pub secret_key: SecretKey,
    pub presence_key: [u8; 32],
}

/// Loads (or creates) the device and presence keys from `store`. With `legacy_dir`, first
/// moves pre-P3 `identity.key` / `presence.key` files from it into the store, once.
pub fn load(store: &dyn KeyStore, legacy_dir: Option<&Path>) -> Result<Identity> {
    if let Some(dir) = legacy_dir {
        let n = keystore::migrate_dir(store, dir)?;
        if n > 0 {
            tracing::info!("moved {n} keys from files into the key store");
        }
    }
    let secret = keystore::get_or_create(store, DEVICE_KEY)?;
    let presence_key = keystore::get_or_create(store, PRESENCE_KEY)?;
    Ok(Identity {
        secret_key: SecretKey::from_bytes(&secret),
        presence_key,
    })
}

/// The pre-P3 layout: 0600 files in the data dir (the CLI's store).
pub fn load_or_create(data_dir: &Path) -> Result<Identity> {
    std::fs::create_dir_all(data_dir)?;
    load(&keystore::FileKeyStore::new(data_dir), None)
}

/// Device IDs are shown as z-base-32; hex is accepted too. (iroh's `FromStr` reads
/// *standard* base32, which would silently decode a z32 string to a different key.)
pub fn parse_device_id(s: &str) -> Result<iroh::EndpointId> {
    let s = s.trim();
    let id = if s.len() == 64 {
        s.parse().ok()
    } else {
        iroh::EndpointId::from_z32(s).ok()
    };
    id.with_context(|| format!("not a device id: {s}"))
}

/// Write via temp file + rename so a crash never leaves a half-written file; mode 0600.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts
        .open(&tmp)
        .with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_across_loads() {
        let dir = tempfile::tempdir().unwrap();
        let a = load_or_create(dir.path()).unwrap();
        let b = load_or_create(dir.path()).unwrap();
        assert_eq!(a.secret_key.public(), b.secret_key.public());
        assert_eq!(a.presence_key, b.presence_key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("identity.key"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let id = a.secret_key.public();
        assert_eq!(parse_device_id(&id.to_z32()).unwrap(), id);
        assert_eq!(parse_device_id(&id.to_string()).unwrap(), id);
        assert!(parse_device_id("nope").is_err());
        std::fs::write(dir.path().join("presence.key"), b"short").unwrap();
        assert!(load_or_create(dir.path()).is_err());
    }

    /// An app's first start with its own key store keeps the Device ID and leaves no key files.
    #[test]
    fn migrates_files_into_the_app_store() {
        let dir = tempfile::tempdir().unwrap();
        let before = load_or_create(dir.path()).unwrap();
        let store = crate::keystore::MemoryKeyStore::default();
        let after = load(&store, Some(dir.path())).unwrap();
        assert_eq!(after.secret_key.public(), before.secret_key.public());
        assert_eq!(after.presence_key, before.presence_key);
        assert!(!dir.path().join("identity.key").exists());
        assert!(!dir.path().join("presence.key").exists());
        assert_eq!(store.names(), ["identity", "presence"]);
        // later starts read the store only
        let again = load(&store, Some(dir.path())).unwrap();
        assert_eq!(again.secret_key.public(), before.secret_key.public());
    }
}
