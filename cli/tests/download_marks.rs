//! S8 (T28 to T30): received files carry the OS download mark naming the sending device.
//! Linux here (user.xdg.origin.url); the Windows CI job checks Mark of the Web the same way.

mod common;

#[cfg(any(windows, target_os = "linux"))]
#[tokio::test(flavor = "multi_thread")]
async fn received_files_are_marked() {
    use ferry_core::node::Node;

    let root = tempfile::tempdir().unwrap();
    let a = Node::start(common::config(root.path(), "a")).await.unwrap();
    let b = Node::start(common::config(root.path(), "b")).await.unwrap();
    b.files()
        .set_download_mark(Some(ferry_core::marks::mark_fn()));
    common::pair(&a, &b).await;
    let src = root.path().join("hello.txt");
    std::fs::write(&src, b"hello").unwrap();
    a.send_files(&b.device_id(), &[src]).await.unwrap();
    let got = root.path().join("b").join("dl").join("hello.txt");
    assert_eq!(std::fs::read(&got).unwrap(), b"hello");
    // tmpfs without user xattrs can't hold the mark; anything else must
    let probe = root.path().join("probe");
    std::fs::write(&probe, b"").unwrap();
    let marks_work = ferry_core::marks::mark(
        &probe,
        &ferry_core::file::manifest::DownloadOrigin {
            peer_id: "x".into(),
            origin: ferry_core::proto::manifest::Origin::User,
        },
    )
    .is_ok();
    if marks_work {
        let m = ferry_core::marks::read(&got).expect("marked");
        assert!(
            m.contains(&format!("ferry://device/{}", a.device_id())),
            "{m}"
        );
    } else {
        eprintln!("this file system has no extended attributes; mark not checked");
    }
}
