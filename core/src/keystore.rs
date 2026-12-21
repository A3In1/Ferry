//! Where key bytes live (S3, T20). The core never writes a key to a file itself: it calls a
//! [`KeyStore`] that each app implements over its OS key store (Keychain on Apple devices,
//! Android Keystore, DPAPI on Windows, Secret Service on Linux).
//!
//! Entries (32 bytes each):
//! - [`DEVICE_KEY`]: the Ed25519 seed; its public key is the Device ID.
//! - [`PRESENCE_KEY`]: this device's presence key (mDNS and Bluetooth tags).
//! - `peer.<device id>.presence`: a paired device's presence key ([`peer_presence`]).
//!
//! Before P3 the device and presence keys were 0600 files in the data dir, and paired
//! devices' presence keys sat in `peers.json`. [`migrate_file`] moves a file into the store
//! once (store, read back, then delete); `TrustStore` does the same for `peers.json`.
//!
//! [`FileKeyStore`] keeps entries as 0600 files: the CLI's store, and the fallback where no
//! OS store exists. Its file names for the two device keys are the old ones, so a CLI data
//! dir needs no migration.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, ensure};

pub const DEVICE_KEY: &str = "identity";
pub const PRESENCE_KEY: &str = "presence";

/// Entry name of a paired device's presence key.
pub fn peer_presence(peer_id: &str) -> String {
    format!("peer.{peer_id}.presence")
}

/// Key storage the app provides. Called from Rust worker threads, never the main thread.
/// `get` of a missing entry is `Ok(None)`; `delete` of a missing entry is `Ok(())`.
pub trait KeyStore: Send + Sync {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>>;
    fn put(&self, name: &str, value: &[u8]) -> Result<()>;
    fn delete(&self, name: &str) -> Result<()>;
}

/// Entry names are short ASCII (`[a-z0-9.]`, device ids are z-base-32), so every store can
/// use them as account names or file names unchanged.
pub fn check_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 96
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.'),
        "bad key name {name:?}"
    );
    Ok(())
}

/// A 32-byte entry; created with random bytes when missing.
pub fn get_or_create(store: &dyn KeyStore, name: &str) -> Result<[u8; 32]> {
    if let Some(k) = get32(store, name)? {
        return Ok(k);
    }
    let key: [u8; 32] = rand::random();
    store.put(name, &key)?;
    // never hand out a key the store did not keep: the Device ID would change next start
    ensure!(
        get32(store, name)? == Some(key),
        "the key store did not keep {name}"
    );
    Ok(key)
}

/// A 32-byte entry, or an error if it exists with another length (never silently replaced:
/// a new device key would change the Device ID and lose every pairing).
pub fn get32(store: &dyn KeyStore, name: &str) -> Result<Option<[u8; 32]>> {
    match store
        .get(name)
        .with_context(|| format!("read {name} from the key store"))?
    {
        None => Ok(None),
        Some(v) => <[u8; 32]>::try_from(v.as_slice())
            .map(Some)
            .map_err(|_| anyhow!("{name} in the key store is corrupt ({} bytes)", v.len())),
    }
}

/// Moves a pre-P3 key file into `store` under `name`, once. Returns whether it moved one.
/// The file is deleted only after the store returns the same bytes. When the store already
/// holds the entry (a migration that stopped after storing), the file is just deleted.
pub fn migrate_file(store: &dyn KeyStore, name: &str, file: &Path) -> Result<bool> {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    let key = <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| {
        anyhow!(
            "{} is corrupt ({} bytes, want 32)",
            file.display(),
            bytes.len()
        )
    })?;
    match get32(store, name)? {
        Some(k) if k == key => {}
        Some(_) => {
            // Two different keys: keep both and refuse to pick one. Never reached unless a
            // store was restored from elsewhere; a person has to decide.
            anyhow::bail!(
                "{} and the key store's {name} differ; not migrating",
                file.display()
            )
        }
        None => {
            store.put(name, &key)?;
            ensure!(
                get32(store, name)? == Some(key),
                "the key store did not keep {name}"
            );
        }
    }
    std::fs::remove_file(file).with_context(|| format!("delete {}", file.display()))?;
    Ok(true)
}

/// Moves every pre-P3 `<name>.key` file in `dir` (device, presence and, from a CLI data
/// dir, paired devices' presence keys) into `store`. Returns how many moved.
pub fn migrate_dir(store: &dyn KeyStore, dir: &Path) -> Result<usize> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e).with_context(|| format!("list {}", dir.display())),
    };
    let mut moved = 0;
    for e in entries {
        let path = e?.path();
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".key"))
        else {
            continue;
        };
        if check_name(name).is_ok() && migrate_file(store, name, &path)? {
            moved += 1;
        }
    }
    Ok(moved)
}

/// Entries as 0600 files `<dir>/<name>.key`, written atomically.
pub struct FileKeyStore {
    dir: PathBuf,
}

impl FileKeyStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, name: &str) -> Result<PathBuf> {
        check_name(name)?;
        Ok(self.dir.join(format!("{name}.key")))
    }
}

impl KeyStore for FileKeyStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let p = self.path(name)?;
        match std::fs::read(&p) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
        }
    }

    fn put(&self, name: &str, value: &[u8]) -> Result<()> {
        let p = self.path(name)?;
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("create {}", self.dir.display()))?;
        crate::identity::write_private_atomic(&p, value)
    }

    fn delete(&self, name: &str) -> Result<()> {
        let p = self.path(name)?;
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("delete {}", p.display()))
            }
            _ => Ok(()),
        }
    }
}

/// In memory only: tests, and apps that want a throwaway identity.
#[derive(Default)]
pub struct MemoryKeyStore(Mutex<HashMap<String, Vec<u8>>>);

impl MemoryKeyStore {
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.0.lock().unwrap().keys().cloned().collect();
        v.sort();
        v
    }
}

impl KeyStore for MemoryKeyStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        check_name(name)?;
        Ok(self.0.lock().unwrap().get(name).cloned())
    }

    fn put(&self, name: &str, value: &[u8]) -> Result<()> {
        check_name(name)?;
        self.0.lock().unwrap().insert(name.into(), value.to_vec());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<()> {
        check_name(name)?;
        self.0.lock().unwrap().remove(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["identity", "presence", &peer_presence("yb8ahk3x")] {
            check_name(ok).unwrap();
        }
        for bad in [
            "",
            "../x",
            "a/b",
            ".hidden",
            "Upper",
            "sp ace",
            &"x".repeat(97),
        ] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn file_store_roundtrip_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileKeyStore::new(dir.path());
        assert_eq!(s.get("presence").unwrap(), None);
        let k = get_or_create(&s, "presence").unwrap();
        assert_eq!(get_or_create(&s, "presence").unwrap(), k);
        assert_eq!(std::fs::read(dir.path().join("presence.key")).unwrap(), k);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("presence.key"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        s.delete("presence").unwrap();
        s.delete("presence").unwrap();
        assert_eq!(s.get("presence").unwrap(), None);
        assert!(s.put("../escape", b"x").is_err());
    }

    #[test]
    fn migration_moves_once_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("identity.key");
        let store = MemoryKeyStore::default();
        assert!(!migrate_file(&store, DEVICE_KEY, &file).unwrap(), "no file");

        std::fs::write(&file, [5u8; 32]).unwrap();
        assert!(migrate_file(&store, DEVICE_KEY, &file).unwrap());
        assert!(!file.exists(), "file deleted after the move");
        assert_eq!(get32(&store, DEVICE_KEY).unwrap(), Some([5; 32]));

        // stopped after storing last time: same bytes, just delete the file
        std::fs::write(&file, [5u8; 32]).unwrap();
        assert!(migrate_file(&store, DEVICE_KEY, &file).unwrap());
        assert!(!file.exists());

        // a different key in both places: keep both, report it
        std::fs::write(&file, [6u8; 32]).unwrap();
        assert!(migrate_file(&store, DEVICE_KEY, &file).is_err());
        assert!(file.exists());
        assert_eq!(get32(&store, DEVICE_KEY).unwrap(), Some([5; 32]));

        // a damaged file is never stored
        std::fs::write(&file, b"short").unwrap();
        let fresh = MemoryKeyStore::default();
        assert!(migrate_file(&fresh, DEVICE_KEY, &file).is_err());
        assert!(fresh.names().is_empty());
    }

    /// A store that drops writes must not yield a key (the Device ID would change).
    #[test]
    fn store_that_forgets_is_an_error() {
        struct Forgetful;
        impl KeyStore for Forgetful {
            fn get(&self, _: &str) -> Result<Option<Vec<u8>>> {
                Ok(None)
            }
            fn put(&self, _: &str, _: &[u8]) -> Result<()> {
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<()> {
                Ok(())
            }
        }
        assert!(get_or_create(&Forgetful, DEVICE_KEY).is_err());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("identity.key");
        std::fs::write(&file, [1u8; 32]).unwrap();
        assert!(migrate_file(&Forgetful, DEVICE_KEY, &file).is_err());
        assert!(
            file.exists(),
            "file kept when the store did not keep the key"
        );
    }
}
