//! P10.1: the phone's adb daemon reached through the Ferry session.

mod common;

use std::time::Duration;

use ferry_core::node::Node;
use ferry_core::tunnel::AdbTunnel;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A stand-in for adbd: echoes every byte back.
async fn fake_adbd() -> std::net::SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut b = [0u8; 4096];
                while let Ok(n) = s.read(&mut b).await {
                    if n == 0 || s.write_all(&b[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

async fn roundtrip(port: u16) -> std::io::Result<Vec<u8>> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await?;
    s.write_all(b"host:version").await?;
    let mut got = vec![0u8; 12];
    tokio::time::timeout(Duration::from_secs(5), s.read_exact(&mut got))
        .await
        .map_err(|_| std::io::Error::other("timeout"))??;
    Ok(got)
}

#[tokio::test]
async fn adb_reaches_the_phone_through_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Node::start(common::config(dir.path(), "phone"))
        .await
        .unwrap();
    let laptop = Node::start(common::config(dir.path(), "laptop"))
        .await
        .unwrap();
    common::pair(&phone, &laptop).await;
    phone.set_adb_target(Some(fake_adbd().await));

    // off by default for every computer
    let t = AdbTunnel::open(&laptop, &phone.device_id()).await.unwrap();
    assert!(
        roundtrip(t.port).await.is_err() || roundtrip(t.port).await.unwrap() != b"host:version"
    );

    phone.set_remote_phone_peers(vec![laptop.device_id()]);
    assert_eq!(roundtrip(t.port).await.unwrap(), b"host:version");
    // several adb connections at once
    let (a, b) = tokio::join!(roundtrip(t.port), roundtrip(t.port));
    assert_eq!(
        (a.unwrap(), b.unwrap()),
        (b"host:version".to_vec(), b"host:version".to_vec())
    );

    // turned off again: new connections fail
    phone.set_remote_phone_peers(vec![]);
    assert!(roundtrip(t.port).await.is_err());
}
