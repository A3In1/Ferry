//! P1 protocol groundwork: feature negotiation in Hello, Control messages and LinkInfo,
//! ordered events ahead of file data, Ferry's port and the subnet probe.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferry_core::capabilities::{CONTROL_V2, EVENTS_ORDERED, SUPPORTED};
use ferry_core::node::{DeviceInfo, LocalLink, Node, NodeConfig};
use ferry_core::proto::{Event, PeerSettings, Radio, event::Kind};
use tokio::sync::mpsc;

type Rx = mpsc::UnboundedReceiver<(String, Event, Instant)>;

async fn node(root: &Path, name: &str, device: DeviceInfo) -> (Arc<Node>, Rx) {
    // parallel tests can't all have Ferry's port: any free one unless a test picked its own
    let port = if device.port == ferry_core::node::DEFAULT_PORT {
        0
    } else {
        device.port
    };
    let device = DeviceInfo { port, ..device };
    let (tx, rx) = mpsc::unbounded_channel();
    let node = Node::start(NodeConfig {
        on_event: Arc::new(move |peer, ev| {
            let _ = tx.send((peer, ev, Instant::now()));
        }),
        device,
        ..common::config(root, name)
    })
    .await
    .unwrap();
    (node, rx)
}

fn features(f: &[&str]) -> DeviceInfo {
    DeviceInfo {
        features: Some(f.iter().map(|s| s.to_string()).collect()),
        ..Default::default()
    }
}

async fn next(rx: &mut Rx) -> Event {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("event arrives")
        .unwrap()
        .1
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(10), "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A peer built before negotiation (no features in Hello) and a P1 peer: pairing, files and
/// events still work both ways, and nothing optional is used.
#[tokio::test]
async fn before_negotiation_peer_still_pairs_and_transfers() {
    let root = tempfile::tempdir().unwrap();
    let (new, mut new_rx) = node(root.path(), "new", DeviceInfo::default()).await;
    let (old, mut old_rx) = node(root.path(), "old", features(&[])).await;
    common::pair(&new, &old).await;

    let f = root.path().join("hello.txt");
    std::fs::write(&f, b"from the new side").unwrap();
    new.send_files(&old.device_id(), std::slice::from_ref(&f))
        .await
        .unwrap();
    old.send_files(&new.device_id(), &[f]).await.unwrap();
    for n in ["old", "new"] {
        let got = std::fs::read(root.path().join(n).join("dl/hello.txt")).unwrap();
        assert_eq!(got, b"from the new side");
    }

    for i in 0..20 {
        new.send_event(&old.device_id(), &common::clip(&format!("n{i}")))
            .await
            .unwrap();
        old.send_event(&new.device_id(), &common::clip(&format!("o{i}")))
            .await
            .unwrap();
    }
    for i in 0..20 {
        assert_eq!(next(&mut old_rx).await, common::clip(&format!("n{i}")));
        assert_eq!(next(&mut new_rx).await, common::clip(&format!("o{i}")));
    }

    let seen_by_new = new.peer_session(&old.device_id()).expect("live session");
    assert!(
        seen_by_new.features.is_empty(),
        "{:?}",
        seen_by_new.features
    );
    assert_eq!(
        seen_by_new.platform,
        ferry_core::capabilities::this_platform()
    );
    let seen_by_old = old.peer_session(&new.device_id()).expect("live session");
    assert!(seen_by_old.features.is_empty());
    // the capability table only offers what both apps do
    let caps = new.capabilities(&old.device_id());
    assert!(caps.iter().find(|c| c.id == "files").unwrap().available);
    for n in [new, old] {
        n.shutdown().await;
    }
}

/// Each side uses exactly what both list, whichever side dials.
#[tokio::test]
async fn features_intersect_both_ways() {
    let root = tempfile::tempdir().unwrap();
    let (a, _) = node(
        root.path(),
        "a",
        features(&[CONTROL_V2, EVENTS_ORDERED, "future/1"]),
    )
    .await;
    let (b, mut b_rx) = node(
        root.path(),
        "b",
        features(&[EVENTS_ORDERED, "future/1", "other/1"]),
    )
    .await;
    common::pair(&a, &b).await;

    for dialer in [&a, &b] {
        a.close_sessions();
        b.close_sessions();
        let other = if Arc::ptr_eq(dialer, &a) { &b } else { &a };
        dialer.check_in(&other.device_id()).await.unwrap();
        until("both sides adopt the session", || {
            a.peer_session(&b.device_id()).is_some() && b.peer_session(&a.device_id()).is_some()
        })
        .await;
        let want = vec![EVENTS_ORDERED.to_string(), "future/1".to_string()];
        assert_eq!(a.peer_session(&b.device_id()).unwrap().features, want);
        assert_eq!(b.peer_session(&a.device_id()).unwrap().features, want);
    }
    // events.ordered/1 without control.v2/1 still carries events
    a.send_event(&b.device_id(), &common::clip("x"))
        .await
        .unwrap();
    assert_eq!(next(&mut b_rx).await, common::clip("x"));
    for n in [a, b] {
        n.shutdown().await;
    }
}

/// Control messages: settings and LinkInfo updates on the open session, and network tags that
/// match only on the same access point.
#[tokio::test]
async fn control_settings_and_link_updates() {
    let root = tempfile::tempdir().unwrap();
    let (mac, _) = node(root.path(), "mac", DeviceInfo::default()).await;
    let (phone, _) = node(root.path(), "phone", DeviceInfo::default()).await;
    common::pair(&mac, &phone).await;
    phone.check_in(&mac.device_id()).await.unwrap();
    until("session", || mac.peer_session(&phone.device_id()).is_some()).await;
    let shared = mac.peer_session(&phone.device_id()).unwrap().features;
    // without the app's radios a node doesn't offer the direct link (P5)
    let mut all: Vec<String> = SUPPORTED
        .iter()
        .filter(|s| **s != ferry_core::capabilities::LINK_UPGRADE)
        .map(|s| s.to_string())
        .collect();
    all.sort(); // what both speak comes back sorted
    assert_eq!(shared, all);

    let s = PeerSettings {
        auto_accept_files: true,
        allow_input: false,
        allow_camera: true,
    };
    mac.set_settings(s).await;
    until("settings arrive", || {
        phone
            .peer_session(&mac.device_id())
            .is_some_and(|p| p.settings == s)
    })
    .await;

    let home = LocalLink {
        radios: vec![Radio::Wifi5g, Radio::BtLe],
        bssid: Some(vec![0x02, 0x11, 0x22, 0x33, 0x44, 0x55]),
        channels_mhz: vec![5180],
        can_host: true,
        can_join: false,
    };
    let sessions_before = (mac.session_count(), phone.session_count());
    mac.network_changed(Some(home.clone())).await;
    phone.network_changed(Some(home.clone())).await;
    until("link updates arrive", || {
        phone
            .peer_session(&mac.device_id())
            .is_some_and(|p| p.link.can_host && p.same_network)
            && mac
                .peer_session(&phone.device_id())
                .is_some_and(|p| p.same_network)
    })
    .await;
    let l = phone.peer_session(&mac.device_id()).unwrap().link;
    assert_eq!(l.radios, vec![Radio::Wifi5g as i32, Radio::BtLe as i32]);
    assert_eq!(l.channels_mhz, vec![5180]);
    assert_eq!(l.network_tag.len(), 8);
    assert!(
        !l.network_tag
            .windows(6)
            .any(|w| w == &home.bssid.as_ref().unwrap()[..])
    );
    assert_eq!(
        (mac.session_count(), phone.session_count()),
        sessions_before,
        "a control.v2/1 session is updated in place, not replaced"
    );

    // another access point: tags differ
    let cafe = LocalLink {
        bssid: Some(vec![0x02, 0x99, 0x88, 0x77, 0x66, 0x55]),
        ..home
    };
    phone.network_changed(Some(cafe)).await;
    until("tags differ", || {
        mac.peer_session(&phone.device_id())
            .is_some_and(|p| !p.same_network)
    })
    .await;
    for n in [mac, phone] {
        n.shutdown().await;
    }
}

/// Events keep their order and stay fast while a large file is moving on the same session
/// (P1 exit: 1,000 events during a 1 GB transfer, none later than 100 ms, on loopback).
async fn events_during_transfer(file_mib: usize, events: usize, limit: Duration) {
    let root = tempfile::tempdir().unwrap();
    let (mac, _) = node(root.path(), "mac", DeviceInfo::default()).await;
    let (phone, mut phone_rx) = node(root.path(), "phone", DeviceInfo::default()).await;
    common::pair(&mac, &phone).await;

    let big = root.path().join("big.bin");
    {
        use std::io::Write;
        let mut f = std::io::BufWriter::new(std::fs::File::create(&big).unwrap());
        let mut chunk = vec![0u8; 1 << 20];
        for i in 0..file_mib {
            chunk
                .iter_mut()
                .enumerate()
                .for_each(|(j, b)| *b = (i * 31 + j * 7) as u8);
            f.write_all(&chunk).unwrap();
        }
    }
    let sent: Arc<Mutex<HashMap<usize, Instant>>> = Arc::default();
    let transfer = {
        let (mac, phone) = (mac.clone(), phone.device_id());
        tokio::spawn(async move { mac.send_files(&phone, &[big]).await })
    };
    // let the transfer get going first
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut during = 0;
    let started = Instant::now();
    for i in 0..events {
        sent.lock().unwrap().insert(i, Instant::now());
        mac.send_event(&phone.device_id(), &common::clip(&i.to_string()))
            .await
            .unwrap();
        if !transfer.is_finished() {
            during += 1;
        }
    }
    let mut worst = Duration::ZERO;
    for i in 0..events {
        let (_, ev, at) = tokio::time::timeout(Duration::from_secs(10), phone_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let Some(Kind::Clipboard(c)) = ev.kind else {
            panic!("{ev:?}")
        };
        assert_eq!(c.text, i.to_string(), "events arrive in order");
        worst = worst.max(at - sent.lock().unwrap()[&i]);
    }
    let report = transfer.await.unwrap().unwrap();
    assert_eq!(report.files_sent, 1, "{report:?}");
    eprintln!(
        "{events} events in {:?} ({during} during a {file_mib} MiB transfer of {:?}), worst delay {worst:?}",
        started.elapsed(),
        report.elapsed
    );
    assert!(
        during > events / 2,
        "most events went out while the file was moving ({during})"
    );
    assert!(worst < limit, "worst event delay {worst:?} over {limit:?}");
    for n in [mac, phone] {
        n.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn events_stay_ordered_and_fast_during_a_transfer() {
    // A smoke test that runs everywhere (CI runners are shared and noisy): order must hold and
    // delays stay well under a second. The 100 ms exit bound is the ignored test below.
    let limit = 1000;
    events_during_transfer(256, 300, Duration::from_millis(limit)).await;
}

/// The full P1 exit check: `cargo test --release -p ferry-cli --test negotiation -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "1 GB: run in release"]
async fn thousand_events_during_one_gigabyte() {
    events_during_transfer(1024, 1000, Duration::from_millis(100)).await;
}

#[tokio::test]
async fn ferry_port_then_random() {
    let root = tempfile::tempdir().unwrap();
    let port = free_udp_port();
    let dev = DeviceInfo {
        port,
        ..Default::default()
    };
    let (a, _) = node(root.path(), "a", dev.clone()).await;
    assert_eq!(a.port(), port);
    let (b, _) = node(root.path(), "b", dev).await;
    assert_ne!(b.port(), port, "taken: falls back to a random port");
    assert_ne!(b.port(), 0);
    for n in [a, b] {
        n.shutdown().await;
    }
}

/// With every remembered address gone (a network that blocks mDNS), the probe finds the peer
/// by knocking on its port across the local /24.
#[tokio::test]
async fn subnet_probe_finds_a_peer_without_addresses() {
    let root = tempfile::tempdir().unwrap();
    let port = free_udp_port();
    let (mac, _) = node(
        root.path(),
        "mac",
        DeviceInfo {
            port,
            ..Default::default()
        },
    )
    .await;
    let phone_dev = DeviceInfo {
        probe_port: port,
        ..Default::default()
    };
    let (phone, _) = node(root.path(), "phone", phone_dev.clone()).await;
    common::pair(&mac, &phone).await;
    mac.close_sessions();
    phone.forget_addrs(&mac.device_id()).unwrap();
    // restarted, so iroh holds no path to the Mac either: nothing to dial now
    phone.shutdown().await;
    drop(phone);
    let (phone, _) = node(root.path(), "phone", phone_dev).await;
    assert!(phone.check_in(&mac.device_id()).await.is_err());
    match phone.subnet_probe(&mac.device_id()).await {
        Ok(()) => assert!(phone.peer_session(&mac.device_id()).is_some()),
        // a CI runner without a private IPv4 address has nothing to probe
        Err(e) if e.to_string().contains("no IPv4 network") => eprintln!("skipped: {e}"),
        Err(e) => panic!("probe: {e:#}"),
    }
    for n in [mac, phone] {
        n.shutdown().await;
    }
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
