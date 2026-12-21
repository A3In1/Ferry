//! P13.1: two devices reach each other only through the user's relay, pinned by certificate;
//! devices off the allow list, or with the wrong pin, get nowhere.

use std::net::SocketAddr;
use std::time::Duration;

use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, RelayMode, RelayUrl, SecretKey};

const ALPN: &[u8] = b"ferry/relay-test";

async fn endpoint(key: &SecretKey, url: &RelayUrl, pin: &str) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(key.clone())
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(RelayMode::Custom(url.clone().into()))
        .ca_tls_config(ferry_core::relay::pinned_tls(pin))
        .bind_addr(SocketAddr::from(([127, 0, 0, 1], 0)))
        .unwrap()
        .bind()
        .await
        .unwrap()
}

/// Dials `to` knowing only its relay (no IP address), sends a line and reads it back.
async fn echo_through_relay(
    from: &Endpoint,
    to: &Endpoint,
    url: &RelayUrl,
) -> anyhow::Result<Vec<u8>> {
    let addr = EndpointAddr::new(to.id()).with_relay_url(url.clone());
    let conn = from.connect(addr, ALPN).await?;
    let (mut s, mut r) = conn.open_bi().await?;
    s.write_all(b"hello over the relay").await?;
    s.finish()?;
    Ok(r.read_to_end(1024).await?)
}

#[tokio::test]
async fn devices_meet_only_through_the_users_relay() {
    let dir = tempfile::tempdir().unwrap();
    let (server, pin) = ferry_relay::serve(
        dir.path(),
        &["localhost".to_string()],
        "127.0.0.1:0".parse().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap();
    let port = server.https_addr().unwrap().port();
    let url: RelayUrl = format!("https://localhost:{port}").parse().unwrap();
    let (ka, kb, kc) = (
        SecretKey::from_bytes(&[1; 32]),
        SecretKey::from_bytes(&[2; 32]),
        SecretKey::from_bytes(&[3; 32]),
    );
    // only a and b are listed
    std::fs::write(
        dir.path().join(ferry_relay::ALLOWED),
        format!("# phone\n{}\n{}\n", ka.public(), kb.public()),
    )
    .unwrap();

    let a = endpoint(&ka, &url, &pin).await;
    let b = endpoint(&kb, &url, &pin).await;
    let accept = {
        let a = a.clone();
        tokio::spawn(async move {
            while let Some(inc) = a.accept().await {
                let Ok(conn) = inc.await else { continue };
                tokio::spawn(async move {
                    if let Ok((mut s, mut r)) = conn.accept_bi().await {
                        let got = r.read_to_end(1024).await.unwrap_or_default();
                        let _ = s.write_all(&got).await;
                        let _ = s.finish();
                        let _ = conn.closed().await;
                    }
                });
            }
        })
    };
    tokio::time::timeout(Duration::from_secs(20), a.online())
        .await
        .expect("a reaches its relay");
    let got = tokio::time::timeout(Duration::from_secs(20), echo_through_relay(&b, &a, &url))
        .await
        .expect("b reaches a in time")
        .unwrap();
    assert_eq!(got, b"hello over the relay");

    // a device that isn't listed can't use the relay
    let c = endpoint(&kc, &url, &pin).await;
    let r = tokio::time::timeout(Duration::from_secs(5), echo_through_relay(&c, &a, &url)).await;
    assert!(!matches!(r, Ok(Ok(_))), "an unlisted device got through");

    // a listed device with the wrong pin refuses the relay's certificate
    let wrong = endpoint(&kb, &url, &"0".repeat(64)).await;
    let r =
        tokio::time::timeout(Duration::from_secs(5), echo_through_relay(&wrong, &a, &url)).await;
    assert!(!matches!(r, Ok(Ok(_))), "a wrong pin got through");

    accept.abort();
    server.shutdown().await.unwrap();
}
