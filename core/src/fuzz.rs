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
    if let Ok(h) = PairHello::decode(data)
        && let Ok(info) = crate::pairing::hello_info(&h)
        && let Ok(c) = crate::proto::PairConfirm::decode(data)
    {
        let _ = crate::pairing::peer_from(info, &c);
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

/// Paired peers' media and input streams: FSP2 (cursor and keyboard, and its motion
/// datagrams) as the target plays it, camera control, the media frame format and remote-phone
/// input. Coordinates that reach an injector must stay on the screen.
pub fn media(data: &[u8]) {
    use std::time::{Duration, Instant};

    let now = Instant::now();
    let mut target = crate::fsp2::Target::new(now);
    let mut dec = crate::fsp2::Decoder::default();
    dec.push(crate::fsp2::MAGIC);
    dec.push(data);
    let check = |actions: Vec<crate::fsp2::Action>| {
        for a in actions {
            if let crate::fsp2::Action::Enter { x, y } | crate::fsp2::Action::MoveTo { x, y } = a {
                assert!(
                    (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y),
                    "{a:?}"
                );
            }
        }
    };
    for i in 0..256u64 {
        match dec.next_msg() {
            Ok(Some(m)) => check(target.on_msg(m, now + Duration::from_millis(i))),
            _ => break,
        }
    }
    for dg in data.chunks(crate::fsp2::MOTION_LEN) {
        if let Some(m) = crate::fsp2::Motion::decode(dg) {
            check(target.on_motion(m, now));
        }
    }
    check(target.tick(now + Duration::from_secs(60)));

    let mut media = crate::media::Reader::default();
    media.push(crate::media::MAGIC);
    media.push(data);
    while let Ok(Some(_)) = media.next_record() {}

    if let Some((&t, p)) = data.split_first() {
        let _ = crate::camera::Msg::decode(t, p);
        let _ = crate::remote::Control::decode(t, p);
    }
    runtime().block_on(async {
        let mut r = data;
        for _ in 0..64 {
            match crate::camera::read_msg(&mut r).await {
                Ok(Some(_)) => {}
                _ => break,
            }
        }
    });
}

/// Text from outside: incoming SMS (anyone can send one) for one-time codes, and the contacts
/// and calendar an old phone hands over in new-phone mode.
pub fn text(data: &[u8]) {
    let s = String::from_utf8_lossy(data);
    if let Some(code) = crate::codes::extract(&s) {
        assert!((4..=8).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric()));
    }
    let _ = crate::migrate::cards::read_vcards(&s);
    let _ = crate::migrate::cards::read_ics(&s);
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime")
}

/// The targets above on random and mutated input, so `cargo test` covers them without a fuzzer
/// (`FERRY_FUZZ_ITERS` runs longer).
#[cfg(test)]
mod tests {
    use rand::RngExt;

    fn inputs(seeds: &[&[u8]]) -> impl Iterator<Item = Vec<u8>> {
        let n: usize = std::env::var("FERRY_FUZZ_ITERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3000);
        let seeds: Vec<Vec<u8>> = seeds.iter().map(|s| s.to_vec()).collect();
        let mut rng = rand::rng();
        (0..n).map(move |_| {
            let mut v = if seeds.is_empty() || rng.random_bool(0.3) {
                let len = rng.random_range(0..512);
                (0..len).map(|_| rng.random()).collect()
            } else {
                seeds[rng.random_range(0..seeds.len())].clone()
            };
            for _ in 0..rng.random_range(0..8) {
                if v.is_empty() {
                    v.push(rng.random());
                    continue;
                }
                let i = rng.random_range(0..v.len());
                match rng.random_range(0..4) {
                    0 => v[i] = rng.random(),
                    1 => v.insert(i, rng.random()),
                    2 => {
                        v.remove(i);
                    }
                    _ => v.extend_from_within(i..),
                }
            }
            v
        })
    }

    #[test]
    fn media_and_input_streams() {
        use crate::fsp2::{Edge, Motion, Msg};
        let mut seed = Vec::new();
        for m in [
            Msg::Cross {
                epoch: 1,
                edge: Edge::Left,
                fraction: 0.5,
            },
            Msg::Button {
                epoch: 1,
                motion_seq: 3,
                button: 1,
                down: true,
                dx: 0.25,
                dy: -2.0,
            },
            Msg::Scroll {
                epoch: 1,
                dx: 0.0,
                dy: 3.0,
                flags: 0,
            },
        ] {
            seed.extend(m.encode());
        }
        let motion = Motion {
            epoch: 1,
            seq: 9,
            dx: 4.0,
            dy: -1.0,
        }
        .encode();
        let cam = crate::camera::Msg::Refused("camera in use".into()).encode();
        let frame = crate::media::Record::Frame(crate::media::Frame {
            pts_us: 1,
            flags: 1,
            data: vec![0, 0, 0, 1, 0x65],
        })
        .encode();
        for v in inputs(&[&seed, &motion, &cam, &frame]) {
            super::media(&v);
        }
    }

    #[test]
    fn outside_text() {
        let sms = "Your verification code is 482913. Don't share it.".as_bytes();
        let vcard = b"BEGIN:VCARD\r\nVERSION:3.0\r\nN:Doe;Ann;;;\r\nFN:Ann Doe\r\nTEL;TYPE=CELL:+1 555\r\nEND:VCARD\r\n";
        let ics = b"BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1\r\nDTSTART:20261222T090000Z\r\nDTEND:20261222\r\nSUMMARY:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        for v in inputs(&[sms, vcard, ics]) {
            super::text(&v);
        }
    }

    #[test]
    fn earlier_targets() {
        for v in inputs(&[b"ferry://pair?v=1&id=x&s=00&n=a&a=1.2.3.4:5", b"FRY2"]) {
            super::hello(&v);
            super::framed(&v);
            super::manifest(&v);
            super::chunks(&v);
            super::event(&v);
            super::bridge(&v);
            super::pairing(&v);
        }
    }
}
