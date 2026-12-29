//! P5 link.upgrade/1: the direct Wi-Fi upgrade between two paired devices, with fake radios.
//! The radio side (LocalOnlyHotspot, Wi-Fi Direct, CoreWLAN) needs real devices; these tests
//! cover the election, the Control exchange, backoff, the trigger and the idle close over
//! loopback, where the "hosted" network is 127.0.0.1.

mod common;

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use ferry_core::node::{LocalLink, Node};
use ferry_core::upgrade::{BoxFuture, DirectLink, Hosted, Purpose, Reason, Role, Status};

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    decline: AtomicBool,
    fail_host: AtomicBool,
    creds: Mutex<Option<(String, String)>>,
    /// The "hosted network's" addresses: this node's own, so the session already has a path.
    ips: Mutex<Vec<IpAddr>>,
    /// Joining takes until a partial file here has this many bytes.
    join_after: Mutex<Option<(PathBuf, u64)>>,
    /// The network comes up, but the host can't be reached on it.
    dead_end: AtomicBool,
}

impl Fake {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn count(&self, what: &str) -> usize {
        self.calls().iter().filter(|c| c.starts_with(what)).count()
    }
}

impl DirectLink for Fake {
    fn host<'a>(
        &'a self,
        ssid: &'a str,
        passphrase: &'a str,
        peer_platform: &'a str,
    ) -> BoxFuture<'a, Result<Hosted>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("host {ssid} for {peer_platform}"));
            *self.creds.lock().unwrap() = Some((ssid.into(), passphrase.into()));
            anyhow::ensure!(!self.fail_host.load(Ordering::Relaxed), "no hotspot");
            let mut ips = self.ips.lock().unwrap().clone();
            ips.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
            if self.dead_end.load(Ordering::Relaxed) {
                ips = vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1))]; // documentation range
            }
            Ok(Hosted {
                channel_mhz: 2437,
                ips,
            })
        })
    }
    fn stop_host(&self) {
        self.calls.lock().unwrap().push("stop_host".into());
    }
    fn allow_join<'a>(
        &'a self,
        _peer_id: &'a str,
        peer_name: &'a str,
        bytes: u64,
        purpose: Purpose,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("allow {peer_name} {bytes} {purpose:?}"));
            !self.decline.load(Ordering::Relaxed)
        })
    }
    fn join<'a>(
        &'a self,
        ssid: &'a str,
        passphrase: &'a str,
        channel_mhz: u32,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("join {ssid} {channel_mhz}"));
            *self.creds.lock().unwrap() = Some((ssid.into(), passphrase.into()));
            let after = self.join_after.lock().unwrap().clone();
            if let Some((dir, bytes)) = after {
                until("part of the file arrived", || {
                    std::fs::read_dir(&dir).is_ok_and(|d| {
                        // the file's own size: Windows lists a file that is still open at
                        // the size it had when last closed
                        d.flatten()
                            .any(|e| std::fs::metadata(e.path()).is_ok_and(|m| m.len() >= bytes))
                    })
                })
                .await;
            }
            Ok(())
        })
    }
    fn leave(&self) {
        self.calls.lock().unwrap().push("leave".into());
    }
}

fn link(bssid: u8) -> LocalLink {
    LocalLink {
        bssid: Some(vec![bssid; 6]),
        can_host: true,
        can_join: true,
        ..Default::default()
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(30), "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Two paired nodes with fake radios on different Wi-Fi networks (or the same one), with a
/// live session whose LinkInfo both sides have seen.
async fn pair(
    root: &std::path::Path,
    same_wifi: bool,
) -> (Arc<Node>, Arc<Node>, Arc<Fake>, Arc<Fake>) {
    let a = Node::start(common::config(root, "a")).await.unwrap();
    let b = Node::start(common::config(root, "b")).await.unwrap();
    let (fa, fb) = (Arc::new(Fake::default()), Arc::new(Fake::default()));
    *fa.ips.lock().unwrap() = a.local_addrs().iter().map(|s| s.ip()).collect();
    *fb.ips.lock().unwrap() = b.local_addrs().iter().map(|s| s.ip()).collect();
    // whatever runs the tests: two Apple devices never use this link
    a.set_platform("linux", "");
    b.set_platform("linux", "");
    a.set_direct_link(Some(fa.clone()));
    b.set_direct_link(Some(fb.clone()));
    common::pair(&a, &b).await;
    a.network_changed(Some(link(1))).await;
    b.network_changed(Some(link(if same_wifi { 1 } else { 2 })))
        .await;
    a.check_in(&b.device_id()).await.unwrap();
    let (ai, bi) = (a.device_id(), b.device_id());
    until("both see the other's link", || {
        a.peer_session(&bi).is_some_and(|p| p.link.can_host)
            && b.peer_session(&ai).is_some_and(|p| p.link.can_host)
    })
    .await;
    (a, b, fa, fb)
}

/// Both say they run Linux, so the larger device id hosts (the spec's tie-break).
fn host_first<'a>(
    a: &'a Arc<Node>,
    b: &'a Arc<Node>,
    fa: &'a Arc<Fake>,
    fb: &'a Arc<Fake>,
) -> (&'a Arc<Node>, &'a Arc<Node>, &'a Arc<Fake>, &'a Arc<Fake>) {
    let ka = ferry_core::identity::parse_device_id(&a.device_id()).unwrap();
    let kb = ferry_core::identity::parse_device_id(&b.device_id()).unwrap();
    if ka.as_bytes() > kb.as_bytes() {
        (a, b, fa, fb)
    } else {
        (b, a, fb, fa)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_up_then_idle_close() {
    let root = tempfile::tempdir().unwrap();
    let (a, b, fa, fb) = pair(root.path(), false).await;
    let (host, joiner, fh, fj) = host_first(&a, &b, &fa, &fb);
    host.set_direct_idle(Duration::from_millis(600));
    joiner.set_direct_idle(Duration::from_millis(600));

    // the joiner asks (it has the big transfer)
    let r = joiner
        .request_direct_link(&host.device_id(), Purpose::Files, 8 << 20)
        .await;
    assert_eq!(r, Ok(()));
    assert_eq!(
        joiner.direct_link_status(&host.device_id()),
        Some(Status::Up(Role::Join))
    );
    until("host up", || {
        host.direct_link_status(&joiner.device_id()) == Some(Status::Up(Role::Host))
    })
    .await;
    assert_eq!(fh.count("host DIRECT-Fy-"), 1, "{:?}", fh.calls());
    assert!(fh.calls()[0].ends_with(" for linux"), "{:?}", fh.calls());
    assert_eq!(fj.count("join DIRECT-Fy-"), 1, "{:?}", fj.calls());
    // the joiner's user was asked with the size the joiner asked for
    assert!(
        fj.calls()
            .iter()
            .any(|c| c == &format!("allow {} {} Files", host.device_name(), 8 << 20)),
        "{:?}",
        fj.calls()
    );
    // both saw the same network name and passphrase; the name is fixed per pairing
    let (hs, hp) = fh.creds.lock().unwrap().clone().unwrap();
    let (js, jp) = fj.creds.lock().unwrap().clone().unwrap();
    assert_eq!((hs.as_str(), hp.as_str()), (js.as_str(), jp.as_str()));
    assert_eq!(hp.len(), 32);
    assert_eq!(hs.len(), "DIRECT-Fy-".len() + 6);

    // asking again while it is up is a no-op
    assert_eq!(
        joiner
            .request_direct_link(&host.device_id(), Purpose::Files, 8 << 20)
            .await,
        Ok(())
    );
    assert_eq!(fh.count("host"), 1);

    // nothing flows: the host closes after the idle time and the joiner leaves
    until("idle close", || {
        fh.count("stop_host") == 1 && fj.count("leave") == 1
    })
    .await;
    assert_eq!(host.direct_link_status(&joiner.device_id()), None);
    assert_eq!(joiner.direct_link_status(&host.device_id()), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_host_can_start_it_too() {
    let root = tempfile::tempdir().unwrap();
    let (a, b, fa, fb) = pair(root.path(), false).await;
    let (host, joiner, fh, fj) = host_first(&a, &b, &fa, &fb);
    let r = host
        .request_direct_link(&joiner.device_id(), Purpose::Screen, 0)
        .await;
    assert_eq!(r, Ok(()));
    assert_eq!(fh.count("host"), 1);
    // the offer carries what it is for, so the joiner can ask its user
    assert!(
        fj.calls().iter().any(|c| c.ends_with(" 0 Screen")),
        "{:?}",
        fj.calls()
    );
    until("joiner up", || {
        joiner.direct_link_status(&host.device_id()) == Some(Status::Up(Role::Join))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn declined_backs_off() {
    let root = tempfile::tempdir().unwrap();
    let (a, b, fa, fb) = pair(root.path(), false).await;
    let (host, joiner, fh, fj) = host_first(&a, &b, &fa, &fb);
    fj.decline.store(true, Ordering::Relaxed);
    let r = joiner
        .request_direct_link(&host.device_id(), Purpose::Files, 8 << 20)
        .await;
    assert_eq!(r, Err(Reason::UserDeclined));
    until("host stopped", || fh.count("stop_host") == 1).await;
    assert_eq!(fj.count("join"), 0);
    assert_eq!(host.direct_link_status(&joiner.device_id()), None);
    // 10 s backoff: an immediate retry doesn't ask again
    let r = joiner
        .request_direct_link(&host.device_id(), Purpose::Files, 8 << 20)
        .await;
    assert_eq!(r, Err(Reason::Busy));
    assert_eq!(fh.count("host"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn host_failure_is_reported() {
    let root = tempfile::tempdir().unwrap();
    let (a, b, fa, fb) = pair(root.path(), false).await;
    let (host, joiner, fh, fj) = host_first(&a, &b, &fa, &fb);
    fh.fail_host.store(true, Ordering::Relaxed);
    let r = joiner
        .request_direct_link(&host.device_id(), Purpose::Files, 8 << 20)
        .await;
    assert_eq!(r, Err(Reason::HostFailed));
    assert_eq!(fj.count("allow"), 0, "the joiner's user isn't asked");
}

#[tokio::test(flavor = "multi_thread")]
async fn not_when_it_cannot_help() {
    let root = tempfile::tempdir().unwrap();
    // same Wi-Fi: already as fast as it gets
    let (a, b, _, _) = pair(root.path(), true).await;
    let r = a
        .request_direct_link(&b.device_id(), Purpose::Files, 8 << 20)
        .await;
    assert_eq!(r, Err(Reason::SameNetwork));
    // unless it is huge: then it skips the router
    let r = a
        .request_direct_link(&b.device_id(), Purpose::Files, 1 << 30)
        .await;
    assert_eq!(r, Ok(()));
    let (a, b, fa, fb) = pair(&root.path().join("2"), true).await;
    // a small file never asks
    let r = a
        .request_direct_link(&b.device_id(), Purpose::Files, 1 << 20)
        .await;
    assert_eq!(r, Err(Reason::NotSupported));
    assert!(fa.calls().is_empty() && fb.calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn needs_both_apps_to_have_radios() {
    let root = tempfile::tempdir().unwrap();
    let a = Node::start(common::config(root.path(), "a")).await.unwrap();
    let b = Node::start(common::config(root.path(), "b")).await.unwrap();
    a.set_direct_link(Some(Arc::new(Fake::default())));
    common::pair(&a, &b).await;
    a.network_changed(Some(link(1))).await;
    b.network_changed(Some(link(2))).await;
    a.check_in(&b.device_id()).await.unwrap();
    until("session", || a.peer_session(&b.device_id()).is_some()).await;
    let r = a
        .request_direct_link(&b.device_id(), Purpose::Files, 8 << 20)
        .await;
    assert_eq!(r, Err(Reason::NotSupported));
    let caps = a.capabilities(&b.device_id());
    let row = caps.iter().find(|c| c.id == "direct_link").unwrap();
    assert!(!row.available);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_big_send_upgrades_on_its_own() {
    let root = tempfile::tempdir().unwrap();
    let (a, b, fa, fb) = pair(root.path(), false).await;
    let file = root.path().join("big.bin");
    std::fs::write(&file, vec![7u8; 6 << 20]).unwrap();
    a.send_files(&b.device_id(), &[file]).await.unwrap();
    until("upgrade started", || {
        fa.count("host") + fb.count("host") == 1
    })
    .await;
    // a small one doesn't
    let small = root.path().join("small.txt");
    std::fs::write(&small, b"hi").unwrap();
    let (a2, b2, fa2, fb2) = pair(&root.path().join("2"), false).await;
    a2.send_files(&b2.device_id(), &[small]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(fa2.calls().is_empty() && fb2.calls().is_empty());
}

/// Leaving the shared Wi-Fi kills the session it ran on: the joiner replaces it with one over
/// the direct network, and the send under way carries on there.
#[tokio::test(flavor = "multi_thread")]
async fn a_send_survives_the_move() {
    for joiner_sends in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let (a, b, fa, fb) = pair(root.path(), false).await;
        let (host, joiner, fh, fj) = host_first(&a, &b, &fa, &fb);
        host.set_direct_idle(Duration::from_millis(800));
        joiner.set_direct_idle(Duration::from_millis(800));
        joiner.set_direct_always_move();
        let (from, to) = if joiner_sends {
            (joiner, host)
        } else {
            (host, joiner)
        };
        let data: Vec<u8> = (0..48u32 << 18).flat_map(u32::to_le_bytes).collect();
        let file = root.path().join("big.bin");
        std::fs::write(&file, &data).unwrap();
        let dl = root.path().join(to.device_name()).join("dl");
        *fj.join_after.lock().unwrap() = Some((dl.join(".ferry-partial"), 4 << 20));
        let r = from.send_files(&to.device_id(), &[file]).await.unwrap();
        assert_eq!(r.files_sent, 1);
        assert!(r.bytes_sent <= (44 << 20), "resumed: {r:?}");
        assert!(std::fs::read(dl.join("big.bin")).unwrap() == data, "whole");
        until("moved", || fj.count("join") == 1).await;
        until("closed when idle", || {
            fh.count("stop_host") == 1 && fj.count("leave") == 1
        })
        .await;
        // and the two still reach each other
        let small = root.path().join("small.txt");
        std::fs::write(&small, b"hi").unwrap();
        from.send_files(&to.device_id(), &[small]).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_end_network_does_not_break_the_send() {
    let root = tempfile::tempdir().unwrap();
    let (a, b, fa, fb) = pair(root.path(), false).await;
    let (host, joiner, fh, fj) = host_first(&a, &b, &fa, &fb);
    fh.dead_end.store(true, Ordering::Relaxed);
    let dl = root.path().join(host.device_name()).join("dl");
    *fj.join_after.lock().unwrap() = Some((dl.join(".ferry-partial"), 4 << 20));
    let data = vec![7u8; 48 << 20];
    let file = root.path().join("big.bin");
    std::fs::write(&file, &data).unwrap();
    joiner.send_files(&host.device_id(), &[file]).await.unwrap();
    assert!(std::fs::read(dl.join("big.bin")).unwrap() == data);
    until("both gave the network up", || {
        fh.count("stop_host") == 1 && fj.count("leave") == 1
    })
    .await;
    assert_eq!(joiner.direct_link_status(&host.device_id()), None);
    assert_eq!(host.direct_link_status(&joiner.device_id()), None);
}
