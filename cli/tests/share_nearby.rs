//! P13.3: sharing with devices that aren't paired, from a Ferry app and from a browser.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferry_core::drop::{DropEvent, DropOffer, Via};
use ferry_core::node::Node;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The receiver's answer and what it was asked.
#[derive(Default)]
struct Person {
    yes: Mutex<bool>,
    asked: Mutex<Vec<DropOffer>>,
    events: Mutex<Vec<DropEvent>>,
}

fn listen(node: &Node, p: &Arc<Person>) {
    let (a, e) = (p.clone(), p.clone());
    node.set_drop_handler(
        Arc::new(move |offer| {
            a.asked.lock().unwrap().push(offer);
            let yes = *a.yes.lock().unwrap();
            Box::pin(async move { yes })
        }),
        Arc::new(move |ev| e.events.lock().unwrap().push(ev)),
    );
}

#[tokio::test]
async fn an_unpaired_app_sends_after_a_yes() {
    let dir = tempfile::tempdir().unwrap();
    let laptop = Node::start(common::config(dir.path(), "laptop"))
        .await
        .unwrap();
    let phone = Node::start(common::config(dir.path(), "stranger"))
        .await
        .unwrap();
    let person = Arc::new(Person::default());
    listen(&laptop, &person);
    let file = dir.path().join("photo.jpg");
    std::fs::write(&file, vec![7u8; 300_000]).unwrap();
    let addrs: Vec<_> = laptop
        .local_addrs()
        .into_iter()
        .map(|a| std::net::SocketAddr::new("127.0.0.1".parse().unwrap(), a.port()))
        .collect();

    // not receiving: refused before anything is asked
    let e = phone
        .send_drop(
            &laptop.device_id(),
            addrs.clone(),
            std::slice::from_ref(&file),
        )
        .await
        .unwrap_err();
    assert!(person.asked.lock().unwrap().is_empty(), "{e:#}");

    // receiving, but the person says no
    let w = laptop.open_drop().await.unwrap();
    assert!(w.until_unix_ms > 0);
    let e = phone
        .send_drop(
            &laptop.device_id(),
            addrs.clone(),
            std::slice::from_ref(&file),
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("said no"), "{e:#}");
    let asked = person.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].from, "stranger");
    assert_eq!(asked[0].via, Via::App);
    assert_eq!(asked[0].total, 300_000);
    let downloads = laptop.files().dest_dir().to_path_buf();
    assert!(!downloads.join("photo.jpg").exists());

    // yes: saved, never over an existing file
    *person.yes.lock().unwrap() = true;
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join("photo.jpg"), b"mine").unwrap();
    let saved = phone
        .send_drop(
            &laptop.device_id(),
            addrs.clone(),
            std::slice::from_ref(&file),
        )
        .await
        .unwrap();
    assert_eq!(saved, ["photo (1).jpg"]);
    assert_eq!(std::fs::read(downloads.join("photo.jpg")).unwrap(), b"mine");
    assert_eq!(
        std::fs::read(downloads.join("photo (1).jpg"))
            .unwrap()
            .len(),
        300_000
    );
    assert!(
        person
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, DropEvent::Saved { .. }))
    );
    // the stranger didn't become a paired device either way
    assert!(laptop.peers().is_empty());

    // closed again: refused
    laptop.close_drop();
    assert!(laptop.drop_window().is_none());
    assert!(
        phone
            .send_drop(&laptop.device_id(), addrs, std::slice::from_ref(&file))
            .await
            .is_err()
    );
}

async fn http(port: u16, req: &[u8]) -> (u16, Vec<u8>) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(req).await.unwrap();
    let mut out = vec![];
    tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut out))
        .await
        .unwrap()
        .unwrap();
    let head_end = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let status: u16 = String::from_utf8_lossy(&out[9..12]).parse().unwrap();
    (status, out[head_end + 4..].to_vec())
}

#[tokio::test]
async fn a_browser_sends_and_downloads() {
    let dir = tempfile::tempdir().unwrap();
    let laptop = Node::start(common::config(dir.path(), "laptop"))
        .await
        .unwrap();
    let person = Arc::new(Person::default());
    listen(&laptop, &person);
    let shared = dir.path().join("menu.pdf");
    std::fs::write(&shared, b"%PDF menu").unwrap();
    let w = laptop
        .share_files(std::slice::from_ref(&shared))
        .await
        .unwrap();
    let (port, key) = (w.port, w.key.clone());
    assert_eq!(key.len(), 32);
    assert_eq!(w.shared.len(), 1);

    // the page and its info need the key
    let (st, _) = http(port, b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await;
    assert_eq!(st, 404);
    let (st, page) = http(
        port,
        format!("GET /?k={key} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
    )
    .await;
    assert_eq!(st, 200);
    // the page's own script loads, asked for the way the page asks
    let page = String::from_utf8(page).unwrap();
    let src = page.split("<script src=\"").nth(1).unwrap();
    let src = src.split('"').next().unwrap();
    let (st, js) = http(
        port,
        format!("GET /{src} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes(),
    )
    .await;
    assert_eq!(st, 200, "{src}");
    assert!(String::from_utf8_lossy(&js).contains("async function info"));
    let (st, info) = http(
        port,
        format!("GET /api/info?k={key} HTTP/1.1\r\n\r\n").as_bytes(),
    )
    .await;
    assert_eq!(st, 200);
    let info: serde_json::Value = serde_json::from_slice(&info).unwrap();
    assert_eq!(info["name"], "laptop");
    assert_eq!(info["shared"][0]["name"], "menu.pdf");
    let (st, body) = http(
        port,
        format!("GET /api/file?k={key}&i=0 HTTP/1.1\r\n\r\n").as_bytes(),
    )
    .await;
    assert_eq!((st, body.as_slice()), (200, &b"%PDF menu"[..]));

    // an offer the person declines
    let offer = br#"{"from":"Sam","files":[{"name":"../note.txt","size":5}]}"#;
    let post = |o: &[u8]| {
        let mut r = format!(
            "POST /api/offer?k={key} HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            o.len()
        )
        .into_bytes();
        r.extend_from_slice(o);
        r
    };
    let (st, _) = http(port, &post(offer)).await;
    assert_eq!(st, 403);
    assert_eq!(person.asked.lock().unwrap()[0].from, "Sam");
    assert_eq!(person.asked.lock().unwrap()[0].via, Via::Browser);
    assert_eq!(person.asked.lock().unwrap()[0].files[0].name, "note.txt");

    // accepted: one upload per file, exactly its size
    *person.yes.lock().unwrap() = true;
    let (st, a) = http(port, &post(offer)).await;
    assert_eq!(st, 200);
    let id = serde_json::from_slice::<serde_json::Value>(&a).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let wrong =
        format!("PUT /api/upload?k={key}&o={id}&i=0 HTTP/1.1\r\nContent-Length: 6\r\n\r\nhello!");
    let (st, _) = http(port, wrong.as_bytes()).await;
    assert_eq!(st, 400, "a size other than the one accepted");
    // that attempt used the file's one upload
    let put =
        format!("PUT /api/upload?k={key}&o={id}&i=0 HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello");
    let (st, _) = http(port, put.as_bytes()).await;
    assert_eq!(st, 404);

    let (_, a) = http(port, &post(offer)).await;
    let id = serde_json::from_slice::<serde_json::Value>(&a).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let put =
        format!("PUT /api/upload?k={key}&o={id}&i=0 HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello");
    let (st, saved) = http(port, put.as_bytes()).await;
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&saved));
    let downloads = laptop.files().dest_dir().to_path_buf();
    assert_eq!(std::fs::read(downloads.join("note.txt")).unwrap(), b"hello");
    let (st, _) = http(port, put.as_bytes()).await;
    assert_eq!(st, 404, "no second upload into an accepted slot");
    // an offer id from elsewhere
    let (st, _) = http(
        port,
        format!("PUT /api/upload?k={key}&o=nope&i=0 HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello")
            .as_bytes(),
    )
    .await;
    assert_eq!(st, 404);
    // no chunked bodies
    let (st, _) = http(
        port,
        format!("POST /api/offer?k={key} HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n")
            .as_bytes(),
    )
    .await;
    assert_eq!(st, 411);

    // closed: the link stops working
    laptop.close_drop();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        TcpStream::connect(("127.0.0.1", port)).await.is_err() || {
            let (st, _) = http(
                port,
                format!("GET /api/info?k={key} HTTP/1.1\r\n\r\n").as_bytes(),
            )
            .await;
            st == 404
        }
    );
}

/// Turning receiving off ends what is under way: a prompt still open, an app's transfer and a
/// browser's upload, with nothing half-written left behind and the places free for the next one.
#[tokio::test]
async fn turning_it_off_ends_transfers_under_way() {
    let dir = tempfile::tempdir().unwrap();
    let laptop = Node::start(common::config(dir.path(), "laptop"))
        .await
        .unwrap();
    let person = Arc::new(Person::default());
    listen(&laptop, &person);
    *person.yes.lock().unwrap() = true;
    let downloads = laptop.files().dest_dir().to_path_buf();
    let partials = || {
        std::fs::read_dir(&downloads).map_or(0, |d| {
            d.flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".partial"))
                .count()
        })
    };
    // more than once: a slot lost each time would block the third
    for _ in 0..3 {
        let w = laptop.open_drop().await.unwrap();
        let body = br#"{"from":"Ana","files":[{"name":"a.bin","size":1000000}]}"#;
        let (status, answer) = http(
            w.port,
            &[
                format!(
                    "POST /api/offer?k={} HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n",
                    w.key,
                    body.len()
                )
                .as_bytes(),
                body,
            ]
            .concat(),
        )
        .await;
        assert_eq!(status, 200);
        let id = serde_json::from_slice::<serde_json::Value>(&answer).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let mut s = TcpStream::connect(("127.0.0.1", w.port)).await.unwrap();
        s.write_all(
            format!(
                "PUT /api/upload?k={}&o={id}&i=0 HTTP/1.1\r\nHost: x\r\nContent-Length: 1000000\r\n\r\nstart",
                w.key
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        for _ in 0..200 {
            if partials() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(partials(), 1, "the upload is under way");
        laptop.close_drop();
        let mut rest = vec![];
        let end = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut rest)).await;
        assert!(
            end.is_ok(),
            "the connection ends when receiving is turned off"
        );
        for _ in 0..200 {
            if partials() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(partials(), 0, "nothing half-written stays");
        assert!(!downloads.join("a.bin").exists());
    }
}
