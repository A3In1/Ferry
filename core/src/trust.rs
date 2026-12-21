//! Paired devices, persisted as JSON in the data dir. Only peers in this store may open
//! a session (ALPN_SESSION). Their presence keys live in the [`KeyStore`], never in the
//! file (S3); a pre-P3 `peers.json` that still holds them is moved over on load.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::keystore::{self, KeyStore};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TrustedPeer {
    pub id: String, // iroh public key string
    pub name: String,
    /// Hex, 32 bytes: recognises the peer's presence tags. Kept in the key store; read from
    /// the file only to migrate it. Empty if the store lost it (presence then can't match).
    #[serde(default, skip_serializing)]
    pub presence_key: String,
    pub paired_at_unix: i64,
    pub last_addrs: Vec<std::net::SocketAddr>,
    /// What the peer said it runs in its last Hello (`android`, `ios`, `macos`, ...); empty
    /// until the first session. P7: while an iPhone or iPad is paired, others also advertise
    /// the fixed Ferry service so a backgrounded iPhone can find them.
    #[serde(default)]
    pub platform: String,
}

/// `<data_dir>/peers.json`. Every mutation is saved immediately (atomic replace).
pub struct TrustStore {
    path: PathBuf,
    peers: Vec<TrustedPeer>,
    keys: Arc<dyn KeyStore>,
}

impl TrustStore {
    /// A missing file is an empty store; a corrupt one is an error (never drop pairings silently).
    pub fn load(data_dir: &Path, keys: Arc<dyn KeyStore>) -> Result<Self> {
        let path = data_dir.join("peers.json");
        let mut peers: Vec<TrustedPeer> = match std::fs::read(&path) {
            Ok(b) => {
                serde_json::from_slice(&b).with_context(|| format!("parse {}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        let mut migrated = false;
        for p in &mut peers {
            let name = keystore::peer_presence(&p.id);
            if p.presence_key.is_empty() {
                p.presence_key = keystore::get32(&*keys, &name)?
                    .map(hex::encode)
                    .unwrap_or_default();
                if p.presence_key.is_empty() {
                    tracing::warn!(peer = %p.id, "no presence key in the key store");
                }
            } else {
                // pre-P3 file: move the key into the store, then rewrite the file without it
                put_presence(&*keys, &name, &p.presence_key)?;
                migrated = true;
            }
        }
        let store = Self { path, peers, keys };
        if migrated {
            store.save()?;
            tracing::info!("moved paired devices' presence keys into the key store");
        }
        Ok(store)
    }

    pub fn get(&self, id: &str) -> Option<&TrustedPeer> {
        self.peers.iter().find(|p| p.id == id)
    }

    pub fn list(&self) -> &[TrustedPeer] {
        &self.peers
    }

    /// Insert or replace by id (re-pairing a known key just updates its record).
    pub fn upsert(&mut self, peer: TrustedPeer) -> Result<()> {
        let old = self.peers.iter().position(|p| p.id == peer.id);
        let old_key = old.map(|i| self.peers[i].presence_key.as_str());
        if !peer.presence_key.is_empty() && old_key != Some(&peer.presence_key) {
            put_presence(
                &*self.keys,
                &keystore::peer_presence(&peer.id),
                &peer.presence_key,
            )?;
        }
        match old {
            Some(i) => self.peers[i] = peer,
            None => self.peers.push(peer),
        }
        self.save()
    }

    /// Returns whether the peer existed.
    pub fn remove(&mut self, id: &str) -> Result<bool> {
        let before = self.peers.len();
        self.peers.retain(|p| p.id != id);
        if self.peers.len() == before {
            return Ok(false);
        }
        self.save()?;
        self.keys.delete(&keystore::peer_presence(id))?;
        Ok(true)
    }

    fn save(&self) -> Result<()> {
        // presence_key is never serialized
        crate::identity::write_private_atomic(&self.path, &serde_json::to_vec_pretty(&self.peers)?)
    }
}

fn put_presence(keys: &dyn KeyStore, name: &str, hex_key: &str) -> Result<()> {
    let mut k = [0u8; 32];
    hex::decode_to_slice(hex_key, &mut k).context("bad presence key")?;
    keys.put(name, &k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persist_upsert_remove() {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(keystore::MemoryKeyStore::default());
        let mut s = TrustStore::load(dir.path(), keys.clone()).unwrap();
        assert!(s.list().is_empty());
        let mut p = TrustedPeer {
            id: "a".into(),
            name: "Phone".into(),
            presence_key: "00".repeat(32),
            paired_at_unix: 1,
            last_addrs: vec!["192.168.1.2:4000".parse().unwrap()],
            platform: String::new(),
        };
        s.upsert(p.clone()).unwrap();
        p.name = "Renamed".into();
        s.upsert(p.clone()).unwrap();
        let s2 = TrustStore::load(dir.path(), keys.clone()).unwrap();
        assert_eq!(s2.list(), &[p]);
        let file = std::fs::read_to_string(dir.path().join("peers.json")).unwrap();
        assert!(
            !file.contains("presence"),
            "no key bytes in the file: {file}"
        );
        assert_eq!(keys.names(), ["peer.a.presence"]);
        let mut s2 = s2;
        assert!(s2.remove("a").unwrap());
        assert!(!s2.remove("a").unwrap());
        assert!(keys.names().is_empty(), "key deleted with the pairing");
        assert!(
            TrustStore::load(dir.path(), keys)
                .unwrap()
                .list()
                .is_empty()
        );
    }

    /// A pre-P3 peers.json with presence keys in it.
    #[test]
    fn migrates_presence_keys_out_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let old = format!(
            r#"[{{"id":"b","name":"Mac","presence_key":"{}","paired_at_unix":2,"last_addrs":[]}}]"#,
            "ab".repeat(32)
        );
        std::fs::write(dir.path().join("peers.json"), old).unwrap();
        let keys = Arc::new(keystore::MemoryKeyStore::default());
        let s = TrustStore::load(dir.path(), keys.clone()).unwrap();
        assert_eq!(s.list()[0].presence_key, "ab".repeat(32));
        let file = std::fs::read_to_string(dir.path().join("peers.json")).unwrap();
        assert!(
            !file.contains("presence") && !file.contains("abab"),
            "{file}"
        );
        assert_eq!(
            keystore::get32(&*keys, "peer.b.presence").unwrap(),
            Some([0xab; 32])
        );
        let again = TrustStore::load(dir.path(), keys).unwrap();
        assert_eq!(again.list()[0].presence_key, "ab".repeat(32));
    }
}
