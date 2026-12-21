//! Entry points for cargo-fuzz (`fuzz/`), built only with the `fuzzing` feature (P3.6).
//!
//! Each takes arbitrary bytes from a peer we haven't authenticated yet, or from a paired
//! peer, and runs them through the same parser and checks the node uses. A target must
//! never panic, hang or allocate without bound; the asserts below state what must hold for
//! anything that parses.

use std::net::SocketAddr;
use std::str::FromStr;

use prost::Message;

use crate::proto::{Control, Event, Hello, Manifest, PairHello, PakeMsg};

/// Session Hello, as the gate's first parse after TLS.
pub fn hello(data: &[u8]) {
    let Ok(h) = Hello::decode(data) else { return };
    let ours: Vec<String> = (crate::capabilities::SUPPORTED.iter())
        .map(|s| s.to_string())
        .collect();
    let feats = crate::capabilities::intersect(&ours, &h.features);
    assert!(feats.len() <= crate::capabilities::SUPPORTED.len());
    let _: Vec<SocketAddr> = (h.addrs.iter().take(16))
        .filter_map(|a| a.parse().ok())
        .collect();
    let _ = <[u8; 32]>::try_from(h.presence_key.as_slice());
    let _ = crate::pairing::clean_name(&h.device_name);
}

/// Length-delimited messages as read from any stream (the 1 MiB cap included).
pub fn framed(data: &[u8]) {
    let rt = runtime();
    rt.block_on(async {
        let mut r = data;
        for _ in 0..64 {
            match crate::channel::read_msg::<_, Control>(&mut r).await {
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });
}

/// file.manifest/1: the manifest checks and the names a received entry would be saved under.
pub fn manifest(data: &[u8]) {
    let Ok(m) = Manifest::decode(data) else {
        return;
    };
    if crate::file::manifest::check_manifest(&m).is_err() {
        return;
    }
    for e in &m.entries {
        let rel = crate::file::manifest::relative_dest(e);
        assert!(rel.is_relative(), "{rel:?}");
        for c in rel.components() {
            assert!(
                matches!(c, std::path::Component::Normal(_)),
                "{rel:?} escapes the download folder"
            );
        }
    }
}

/// file.manifest/1 data frames (u32 length, bytes, BLAKE3).
pub fn chunks(data: &[u8]) {
    runtime().block_on(async {
        let mut r = data;
        let mut buf = Vec::new();
        while crate::file::manifest::read_chunk(&mut r, &mut buf, 1 << 20)
            .await
            .is_ok()
        {}
    });
}

/// Events channel.
pub fn event(data: &[u8]) {
    let _ = Event::decode(data);
}

/// Stream bridge v2 hello, then its frames.
pub fn bridge(data: &[u8]) {
    let ours = iroh::SecretKey::from_bytes(&[7; 32]).public();
    let _ = crate::usb::parse_hello(data, ours, 1_800_000_000);
    runtime().block_on(async {
        let mut r = data;
        let mut buf = vec![0u8; crate::usb::MAX_DATAGRAM];
        while let Ok(Some(n)) = crate::usb::read_frame(&mut r, &mut buf).await {
            assert!(n > 0 && n <= crate::usb::MAX_DATAGRAM);
        }
    });
}

/// Pairing: tickets from a camera or a link, PairHello, SPAKE2 messages, discovery TXT.
pub fn pairing(data: &[u8]) {
    if let Ok(s) = std::str::from_utf8(data) {
        if let Ok(t) = crate::pairing::Ticket::from_str(s) {
            assert!(t.addrs.len() <= 16);
            let again: crate::pairing::Ticket = t.to_string().parse().expect("round trip");
            assert_eq!(again, t);
        }
        let _ = crate::pairing::normalize_code(s);
        let kv: Vec<(&str, &str)> = s.split('\n').filter_map(|l| l.split_once('=')).collect();
        let get = |k: &str| kv.iter().find(|(kk, _)| *kk == k).map(|(_, v)| *v);
        let _ = crate::discovery::parse_pairing_txt(get);
        let _ = crate::discovery::match_txt(&[], get);
        let _ = crate::discovery::match_ble_uuid(&[], s);
    }
    if let Ok(h) = PairHello::decode(data) {
        let _ = crate::pairing::peer_from(&h);
    }
    if let Ok(m) = PakeMsg::decode(data) {
        use spake2::{Ed25519Group, Identity, Password, Spake2};
        let (s, _) = Spake2::<Ed25519Group>::start_b(
            &Password::new(b"12345678"),
            &Identity::new(b"a"),
            &Identity::new(b"b"),
        );
        let _ = s.finish(&m.spake2);
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime")
}
