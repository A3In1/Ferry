//! LAN presence: rotating presence tags in the `_ferry._udp` mDNS TXT record, so only
//! paired devices can recognise us. Resolved addresses feed iroh's MemoryLookup.
//!
//! TXT: `v=1`, `n=<hex 8-byte nonce>`, `t=<hex first 8 bytes of blake3_keyed(presence_key, nonce)>`.
//! Nothing else identifying: the instance and host names are random and rotate with the nonce.
//!
//! Pairing mode (typed code, T16): while a code is shown the device registers a second record
//! with TXT `v=1`, `p=1`, `i=<device id>`, `d=<device name>`, so a device without a camera can
//! list it. The record holds no part of the code; dialing it still checks the key in TLS.

use std::time::Duration;

use crate::trust::TrustedPeer;

/// How often the nonce (and with it tag and instance name) changes.
pub const ROTATE_EVERY: Duration = Duration::from_mins(15);

pub fn tag(presence_key: &[u8; 32], nonce: &[u8; 8]) -> [u8; 8] {
    let h = blake3::keyed_hash(presence_key, nonce);
    h.as_bytes()[..8].try_into().expect("8 bytes")
}

pub fn presence_txt(presence_key: &[u8; 32], nonce: &[u8; 8]) -> Vec<(String, String)> {
    vec![
        ("v".into(), "1".into()),
        ("n".into(), hex::encode(nonce)),
        ("t".into(), hex::encode(tag(presence_key, nonce))),
    ]
}

/// Which trusted peer (if any) produced `tag` for `nonce`.
pub fn match_tag(peers: &[TrustedPeer], nonce: &[u8; 8], tag_: &[u8; 8]) -> Option<String> {
    peers
        .iter()
        .find(|p| {
            let mut key = [0u8; 32];
            hex::decode_to_slice(&p.presence_key, &mut key).is_ok() && tag(&key, nonce) == *tag_
        })
        .map(|p| p.id.clone())
}

/// Fixed first 4 bytes of a Ferry Bluetooth service UUID: phones scan with this as a mask.
pub const BLE_PREFIX: [u8; 4] = [0xf3, 0x77, 0xe5, 0x01];

/// Bluetooth presence as a 128-bit service UUID (macOS adverts carry only UUIDs and a name):
/// prefix (4) + nonce (4) + tag (8). Only paired peers can match it; it rotates with the nonce.
pub fn ble_uuid(presence_key: &[u8; 32], nonce: &[u8; 8]) -> String {
    let mut n = [0u8; 8];
    n[..4].copy_from_slice(&nonce[..4]);
    let mut u = [0u8; 16];
    u[..4].copy_from_slice(&BLE_PREFIX);
    u[4..8].copy_from_slice(&nonce[..4]);
    u[8..].copy_from_slice(&tag(presence_key, &n));
    let h = hex::encode(u);
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// P7 inverted roles: a backgrounded iPhone can't read others' rotating UUIDs and may only
/// scan for fixed ones. So while an iPhone or iPad is paired, computers and Android phones also
/// advertise this fixed service (the same GATT service that holds the L2CAP PSM) and serve
/// [`PRESENCE_CHAR`] in it. Strangers learn that a Ferry device is near, not which.
pub const FERRY_SERVICE: &str = "f377e501-0000-1000-8000-00805f9b34fb";
/// Characteristic in [`FERRY_SERVICE`]: 16 bytes, nonce (8) || tag (8), as in the mDNS TXT.
pub const PRESENCE_CHAR: &str = "f377e502-0000-1000-8000-00805f9b34fb";

/// The [`PRESENCE_CHAR`] value: nonce || tag.
pub fn presence_char(presence_key: &[u8; 32], nonce: &[u8; 8]) -> [u8; 16] {
    let mut v = [0u8; 16];
    v[..8].copy_from_slice(nonce);
    v[8..].copy_from_slice(&tag(presence_key, nonce));
    v
}

/// Which paired peer (if any) serves this [`PRESENCE_CHAR`] value.
pub fn match_presence_char(peers: &[TrustedPeer], value: &[u8]) -> Option<String> {
    let v: &[u8; 16] = value.try_into().ok()?;
    let nonce: [u8; 8] = v[..8].try_into().ok()?;
    let t: [u8; 8] = v[8..].try_into().ok()?;
    match_tag(peers, &nonce, &t)
}

/// Which paired peer (if any) advertised this UUID (any case, with or without dashes).
pub fn match_ble_uuid(peers: &[TrustedPeer], uuid: &str) -> Option<String> {
    let mut u = [0u8; 16];
    hex::decode_to_slice(uuid.replace('-', ""), &mut u).ok()?;
    if u[..4] != BLE_PREFIX {
        return None;
    }
    let mut n = [0u8; 8];
    n[..4].copy_from_slice(&u[4..8]);
    match_tag(peers, &n, u[8..].try_into().ok()?)
}

/// [`match_tag`] on raw TXT values (from mdns-sd, Bonjour or NsdManager); junk → None.
pub fn match_txt<'a>(
    peers: &[TrustedPeer],
    get: impl Fn(&str) -> Option<&'a str>,
) -> Option<String> {
    if get("v")? != "1" {
        return None;
    }
    let (mut nonce, mut t) = ([0u8; 8], [0u8; 8]);
    hex::decode_to_slice(get("n")?, &mut nonce).ok()?;
    hex::decode_to_slice(get("t")?, &mut t).ok()?;
    match_tag(peers, &nonce, &t)
}

/// TXT of the pairing-mode record.
pub fn pairing_txt(id: &iroh::EndpointId, name: &str) -> Vec<(String, String)> {
    vec![
        ("v".into(), "1".into()),
        ("p".into(), "1".into()),
        ("i".into(), id.to_z32()),
        ("d".into(), crate::pairing::clean_name(name)),
    ]
}

/// (device id, name) of a pairing-mode record; anything else → None.
pub fn parse_pairing_txt<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
) -> Option<(iroh::EndpointId, String)> {
    if get("v")? != "1" || get("p")? != "1" {
        return None;
    }
    let id = crate::identity::parse_device_id(get("i")?).ok()?;
    Some((id, crate::pairing::clean_name(get("d").unwrap_or(""))))
}

/// (device id, name) of a record receiving from anyone (`r=1`, P13.3); anything else → None.
pub fn parse_drop_txt<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
) -> Option<(iroh::EndpointId, String)> {
    if get("v")? != "1" || get("r")? != "1" {
        return None;
    }
    let id = crate::identity::parse_device_id(get("i")?).ok()?;
    Some((id, crate::pairing::clean_name(get("d").unwrap_or(""))))
}

#[cfg(feature = "mdns")]
pub(crate) use mdns::Mdns;

#[cfg(feature = "mdns")]
mod mdns {
    use std::net::SocketAddr;
    use std::sync::Arc;

    use anyhow::Result;
    use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

    use super::{ROTATE_EVERY, match_txt, parse_drop_txt, parse_pairing_txt};
    use crate::MDNS_SERVICE;
    use crate::node::{Node, is_link_local_v6};

    pub(crate) struct Mdns {
        daemon: ServiceDaemon,
        task: tokio::task::JoinHandle<()>,
    }

    impl Mdns {
        /// Registers the pairing-mode record (`on`) or removes it; `current` is the fullname
        /// registered now, if any. Returns the new one.
        pub(crate) fn pairing(
            &self,
            node: &Node,
            on: bool,
            current: Option<String>,
        ) -> Option<String> {
            if let Some(old) = current {
                let _ = self.daemon.unregister(&old);
            }
            if !on {
                return None;
            }
            // The device name as the instance name: Android's device picker shows it (P4.1).
            // Pairing mode is public anyway; the presence record stays anonymous.
            let instance = instance_label(&node.device_name());
            let host = format!("{instance}.local.");
            let txt = node.pairing_txt();
            let info = ServiceInfo::new(MDNS_SERVICE, &instance, &host, (), node.port(), &txt[..])
                .ok()?
                .enable_addr_auto();
            let full = info.get_fullname().to_string();
            match self.daemon.register(info) {
                Ok(()) => Some(full),
                Err(e) => {
                    tracing::warn!("mDNS pairing record: {e:#}");
                    None
                }
            }
        }
    }

    impl Mdns {
        pub(crate) fn start(node: Arc<Node>) -> Result<Self> {
            let daemon = ServiceDaemon::new()?;
            let browse = daemon.browse(MDNS_SERVICE)?;
            let d = daemon.clone();
            let task = tokio::spawn(async move {
                // shortcut: rotation = unregister + re-register on a timer (brief gap in
                // visibility each 15 min); upgrade to an in-place TXT update if that gap matters.
                let mut timer = tokio::time::interval(ROTATE_EVERY);
                let mut ours: Option<String> = None;
                loop {
                    tokio::select! {
                        _ = timer.tick() => {
                            if let Some(old) = ours.take() {
                                let _ = d.unregister(&old);
                            }
                            node.rotate_presence();
                            match register(&d, &node) {
                                Ok(full) => ours = Some(full),
                                Err(e) => tracing::warn!("mDNS register failed: {e:#}"),
                            }
                        }
                        ev = browse.recv_async() => match ev {
                            Ok(ServiceEvent::ServiceResolved(s)) if Some(&s.fullname) != ours.as_ref() => {
                                let addrs: Vec<SocketAddr> = s
                                    .addresses
                                    .iter()
                                    .map(mdns_sd::ScopedIp::to_ip_addr)
                                    .filter(|&ip| !is_link_local_v6(ip))
                                    .map(|ip| SocketAddr::new(ip, s.port))
                                    .collect();
                                if addrs.is_empty() {
                                    continue;
                                }
                                let drop = parse_drop_txt(|k| s.get_property_val_str(k));
                                if let Some((id, name)) = &drop {
                                    node.saw_drop_target(*id, name.clone(), addrs.clone());
                                }
                                if let Some((id, name)) = parse_pairing_txt(|k| s.get_property_val_str(k)) {
                                    node.saw_pairing_device(id, name, addrs);
                                    continue;
                                }
                                if drop.is_some() {
                                    continue;
                                }
                                let Some(id) = match_txt(&node.peers(), |k| s.get_property_val_str(k)) else {
                                    continue;
                                };
                                tracing::debug!(peer = %id, ?addrs, "mDNS found paired peer");
                                if let Err(e) = node.add_peer_addrs(&id, addrs) {
                                    tracing::warn!("add mDNS addrs: {e:#}");
                                }
                            }
                            Ok(_) => {}
                            Err(_) => break,
                        },
                    }
                }
            });
            Ok(Self { daemon, task })
        }

        pub(crate) fn shutdown(&self) {
            self.task.abort();
            let _ = self.daemon.shutdown();
        }
    }

    /// A DNS-SD instance label: at most 63 bytes, cut on a character boundary.
    pub(crate) fn instance_label(name: &str) -> String {
        let mut out = String::new();
        for c in name.chars().filter(|c| !c.is_control() && *c != '.') {
            if out.len() + c.len_utf8() > 63 {
                break;
            }
            out.push(c);
        }
        if out.trim().is_empty() {
            "Ferry".into()
        } else {
            out
        }
    }

    /// Returns the registered fullname.
    fn register(d: &ServiceDaemon, node: &Node) -> Result<String> {
        let instance = format!("ferry-{}", hex::encode(rand::random::<[u8; 6]>()));
        let host = format!("{instance}.local.");
        let txt = node.presence_txt();
        let info = ServiceInfo::new(MDNS_SERVICE, &instance, &host, (), node.port(), &txt[..])?
            .enable_addr_auto();
        let full = info.get_fullname().to_string();
        d.register(info)?;
        Ok(full)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "mdns")]
    #[test]
    fn instance_labels_fit_dns() {
        use super::mdns::instance_label;
        assert_eq!(instance_label("Vara's MacBook Pro"), "Vara's MacBook Pro");
        assert_eq!(instance_label("a.b\nc"), "abc");
        assert_eq!(instance_label("  "), "Ferry");
        let long = instance_label(&"ü".repeat(40));
        assert!(long.len() <= 63 && long.chars().all(|c| c == 'ü'));
    }

    #[test]
    fn tags_match_only_the_right_peer() {
        let (k1, k2) = ([1u8; 32], [2u8; 32]);
        let peer = |id: &str, k: &[u8; 32]| TrustedPeer {
            id: id.into(),
            name: id.into(),
            presence_key: hex::encode(k),
            paired_at_unix: 0,
            last_addrs: vec![],
            platform: String::new(),
        };
        let peers = vec![peer("one", &k1), peer("two", &k2)];
        // P7: the characteristic a backgrounded iPhone reads
        let v = presence_char(&k2, &[3u8; 8]);
        assert_eq!(&v[..8], &[3u8; 8]);
        assert_eq!(match_presence_char(&peers, &v).as_deref(), Some("two"));
        assert_eq!(match_presence_char(&peers, &v[..15]), None);
        let mut forged = v;
        forged[15] ^= 1;
        assert_eq!(match_presence_char(&peers, &forged), None);
        // the fixed service also carries the PSM, so its prefix is Ferry's
        assert!(FERRY_SERVICE.starts_with(&hex::encode(BLE_PREFIX)));
        let nonce = [9u8; 8];
        let txt = presence_txt(&k2, &nonce);
        let get = |k: &str| txt.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.as_str());
        assert_eq!(match_txt(&peers, get), Some("two".into()));
        assert_eq!(match_tag(&peers, &[8u8; 8], &tag(&k2, &nonce)), None);
        assert_eq!(match_tag(&peers, &nonce, &tag(&[3u8; 32], &nonce)), None);
        assert_eq!(
            match_txt(&peers, |k| if k == "v" { Some("1") } else { Some("zz") }),
            None
        );

        // Bluetooth UUID: matches its peer in any case/format, never others or foreign UUIDs
        let u = ble_uuid(&k1, &nonce);
        assert_eq!(u.len(), 36);
        assert!(u.starts_with("f377e501-"));
        assert_eq!(match_ble_uuid(&peers, &u), Some("one".into()));
        assert_eq!(
            match_ble_uuid(&peers, &u.to_uppercase().replace('-', "")),
            Some("one".into())
        );
        assert_ne!(ble_uuid(&k1, &[7u8; 8]), u, "rotates with the nonce");
        assert_eq!(
            match_ble_uuid(&peers, "0000180f-0000-1000-8000-00805f9b34fb"),
            None
        );
        assert_eq!(match_ble_uuid(&peers, "not a uuid"), None);
    }
}
