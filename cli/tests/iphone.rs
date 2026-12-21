//! P7 inverted roles: others learn that an iPhone is paired (from its Hello, kept in the trust
//! store) and serve a presence characteristic the iPhone can match to a paired device.

mod common;

use std::time::{Duration, Instant};

use ferry_core::node::Node;

#[tokio::test(flavor = "multi_thread")]
async fn others_know_an_iphone_is_paired() {
    let root = tempfile::tempdir().unwrap();
    let mac = Node::start(common::config(root.path(), "mac"))
        .await
        .unwrap();
    let phone = Node::start(common::config(root.path(), "phone"))
        .await
        .unwrap();
    phone.set_platform("ios", "26.0");
    common::pair(&mac, &phone).await;
    assert!(!mac.apple_phone_paired(), "nothing known before a session");
    phone.check_in(&mac.device_id()).await.unwrap();
    let t = Instant::now();
    while !mac.apple_phone_paired() {
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "platform not remembered"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // kept across restarts (it's in peers.json)
    let id = phone.device_id();
    mac.shutdown().await;
    drop(mac);
    let mac = Node::start(common::config(root.path(), "mac"))
        .await
        .unwrap();
    assert!(mac.apple_phone_paired());
    assert_eq!(
        mac.peers().iter().find(|p| p.id == id).unwrap().platform,
        "ios"
    );

    // the iPhone reads the Mac's presence characteristic and knows which paired device it is
    let v = mac.presence_char_value();
    assert_eq!(v.len(), 16);
    assert_eq!(phone.match_presence_char(&v), Some(mac.device_id()));
    // a stranger's value matches nobody
    let other = Node::start(common::config(root.path(), "other"))
        .await
        .unwrap();
    assert_eq!(
        phone.match_presence_char(&other.presence_char_value()),
        None
    );
    // and the Mac isn't an Apple phone to the iPhone
    assert!(!phone.apple_phone_paired());
}
