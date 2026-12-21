//! P3 attack and hardening tests across whole nodes: presence rekey on forget (S6, T19),
//! identity mismatches, the session gate, and keys kept out of files (S3, T20).

mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferry_core::keystore::{KeyStore, MemoryKeyStore};
use ferry_core::node::{Node, NodeConfig, Notice};
use ferry_core::pairing::Ticket;
use ferry_core::proto::Event;

async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Like common::pair, but waits for this particular peer (the shower may have others).
async fn pair(shower: &Node, scanner: &Node) {
    let mut t: Ticket = shower.new_pairing_ticket().unwrap().parse().unwrap();
    t.addrs = vec![SocketAddr::from(([127, 0, 0, 1], shower.port()))];
    scanner
        .pair_with_ticket(&t.to_string(), Arc::new(|_| Box::pin(async { true })))
        .await
        .unwrap();
    let id = scanner.device_id();
    until("the shower stores the pairing", || {
        shower.peers().iter().any(|p| p.id == id)
    })
    .await;
}

/// S6: after A forgets C, C no longer recognises A's adverts, and B (still paired) does,
/// both over a live session (Control) and after a fresh one (Hello).
#[tokio::test]
async fn forgetting_rekeys_presence() {
    let root = tempfile::tempdir().unwrap();
    let notices = Arc::new(Mutex::new(Vec::new()));
    let n = notices.clone();
    let a = Node::start(NodeConfig {
        notices: Arc::new(move |x| n.lock().unwrap().push(x)),
        ..common::config(root.path(), "a")
    })
    .await
    .unwrap();
    let b = Node::start(common::config(root.path(), "b")).await.unwrap();
    let c = Node::start(common::config(root.path(), "c")).await.unwrap();
    pair(&a, &b).await;
    pair(&a, &c).await;
    let (aid, cid) = (a.device_id(), c.device_id());
    let txt = a.presence_txt();
    assert_eq!(b.match_presence(&txt), Some(aid.clone()));
    assert_eq!(c.match_presence(&txt), Some(aid.clone()));

    // a live session with B, so the new key goes over Control
    b.send_event(&aid, &common::clip("hi")).await.unwrap();
    a.forget_peer(&cid).unwrap();
    assert_eq!(
        notices.lock().unwrap().as_slice(),
        &[Notice::PresenceChanged]
    );
    let txt = a.presence_txt();
    assert_eq!(
        c.match_presence(&txt),
        None,
        "the forgotten device can't see A"
    );
    until("B learns A's new presence key", || {
        b.match_presence(&a.presence_txt()) == Some(aid.clone())
    })
    .await;

    // and a device without a live session learns it from its next Hello
    let d = Node::start(common::config(root.path(), "d")).await.unwrap();
    pair(&a, &d).await;
    let e = Node::start(common::config(root.path(), "e")).await.unwrap();
    pair(&a, &e).await;
    a.forget_peer(&e.device_id()).unwrap();
    assert_eq!(
        d.match_presence(&a.presence_txt()),
        None,
        "D has the old key"
    );
    d.check_in(&aid).await.unwrap();
    until("D learns the new key from Hello", || {
        d.match_presence(&a.presence_txt()) == Some(aid.clone())
    })
    .await;
    for n in [a, b, c, d, e] {
        n.shutdown().await;
    }
}

/// A ticket that names one key but leads to another device's address never pairs: TLS pins
/// the key in the ticket. Nothing is stored on either side.
#[tokio::test]
async fn ticket_key_and_address_mismatch() {
    let root = tempfile::tempdir().unwrap();
    let mac = Node::start(common::config(root.path(), "mac"))
        .await
        .unwrap();
    let other = Node::start(common::config(root.path(), "other"))
        .await
        .unwrap();
    let phone = Node::start(common::config(root.path(), "phone"))
        .await
        .unwrap();
    let mut t: Ticket = mac.new_pairing_ticket().unwrap().parse().unwrap();
    other.new_pairing_ticket().unwrap();
    t.addrs = vec![SocketAddr::from(([127, 0, 0, 1], other.port()))];
    let r = tokio::time::timeout(
        Duration::from_secs(20),
        phone.pair_with_ticket(&t.to_string(), Arc::new(|_| Box::pin(async { true }))),
    )
    .await;
    assert!(!matches!(r, Ok(Ok(_))), "paired with the wrong device");
    assert!(mac.peers().is_empty() && other.peers().is_empty() && phone.peers().is_empty());
    for n in [mac, other, phone] {
        n.shutdown().await;
    }
}

/// A paired device that later calls itself by another paired device's name is still known by
/// its key: its record keeps the name from pairing and its events carry its own id.
#[tokio::test]
async fn name_in_hello_never_changes_who_is_talking() {
    let root = tempfile::tempdir().unwrap();
    let got: Arc<Mutex<Vec<(String, Event)>>> = Arc::default();
    let g = got.clone();
    let mac = Node::start(NodeConfig {
        on_event: Arc::new(move |p, e| g.lock().unwrap().push((p, e))),
        ..common::config(root.path(), "mac")
    })
    .await
    .unwrap();
    let phone = Node::start(common::config(root.path(), "phone"))
        .await
        .unwrap();
    let laptop = Node::start(common::config(root.path(), "laptop"))
        .await
        .unwrap();
    pair(&mac, &phone).await;
    pair(&mac, &laptop).await;
    let phone_id = phone.device_id();
    phone.shutdown().await;

    // same key and data dir, now claiming to be "laptop"
    let impostor = Node::start(NodeConfig {
        device_name: "laptop".into(),
        ..common::config(root.path(), "phone")
    })
    .await
    .unwrap();
    assert_eq!(impostor.device_id(), phone_id);
    impostor
        .send_event(&mac.device_id(), &common::clip("from the phone"))
        .await
        .unwrap();
    until("event arrives", || !got.lock().unwrap().is_empty()).await;
    assert_eq!(got.lock().unwrap()[0].0, phone_id);
    let rec = mac.peers().into_iter().find(|p| p.id == phone_id).unwrap();
    assert_eq!(rec.name, "phone");
    let names: Vec<String> = mac.peers().iter().map(|p| p.name.clone()).collect();
    assert_eq!(names.iter().filter(|n| *n == "laptop").count(), 1);
    for n in [mac, impostor, laptop] {
        n.shutdown().await;
    }
}

/// The gate: a device that isn't paired (here: one the Mac forgot, which still thinks it is)
/// is closed with 0x01 and none of its streams reach a parser.
#[tokio::test]
async fn unpaired_devices_are_closed_before_any_stream() {
    let root = tempfile::tempdir().unwrap();
    let got: Arc<Mutex<usize>> = Arc::default();
    let g = got.clone();
    let mac = Node::start(NodeConfig {
        on_event: Arc::new(move |_, _| *g.lock().unwrap() += 1),
        ..common::config(root.path(), "mac")
    })
    .await
    .unwrap();
    let stranger = Node::start(common::config(root.path(), "stranger"))
        .await
        .unwrap();
    common::pair(&mac, &stranger).await;
    mac.forget_peer(&stranger.device_id()).unwrap();
    let err = stranger
        .send_event(&mac.device_id(), &common::clip("x"))
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("refused"), "{err:#}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(*got.lock().unwrap(), 0);
    assert_eq!(mac.session_count(), 0);
    mac.shutdown().await;
    stranger.shutdown().await;
}

/// S3 exit check: with an app's key store, a pre-P3 data dir is migrated and afterwards no
/// key bytes are left in any file, while the Device ID and pairings stay.
#[tokio::test]
async fn no_key_bytes_in_files_after_migration() {
    let root = tempfile::tempdir().unwrap();
    let (mac_id, presence) = {
        let mac = Node::start(common::config(root.path(), "mac"))
            .await
            .unwrap();
        let phone = Node::start(common::config(root.path(), "phone"))
            .await
            .unwrap();
        common::pair(&mac, &phone).await;
        let r = (mac.device_id(), mac.presence_txt());
        mac.shutdown().await;
        phone.shutdown().await;
        r
    };
    let data = root.path().join("mac/data");
    let secret_bytes: Vec<Vec<u8>> = std::fs::read_dir(&data)
        .unwrap()
        .filter_map(|e| {
            let p = e.unwrap().path();
            (p.extension().is_some_and(|x| x == "key")).then(|| std::fs::read(p).unwrap())
        })
        .collect();
    assert!(
        secret_bytes.len() >= 3,
        "device, presence and peer keys as files before"
    );

    let store = Arc::new(MemoryKeyStore::default());
    let mac = Node::start(NodeConfig {
        key_store: Some(store.clone()),
        ..common::config(root.path(), "mac")
    })
    .await
    .unwrap();
    assert_eq!(mac.device_id(), mac_id, "same Device ID");
    assert_eq!(mac.peers().len(), 1, "pairing kept");
    let _ = presence;
    for e in walk(&data) {
        let bytes = std::fs::read(&e).unwrap();
        for k in &secret_bytes {
            assert!(
                !contains(&bytes, k) && !contains(&bytes, hex::encode(k).as_bytes()),
                "key bytes left in {}",
                e.display()
            );
        }
    }
    assert!(store.get("identity").unwrap().is_some());
    mac.shutdown().await;
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}
