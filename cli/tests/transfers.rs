//! P2 reliable transfers over file.manifest/1: folders and packs, verified resume, refusals
//! (declined, no space, limits), pause and continue, and batches that survive being killed.

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferry_core::file::manifest::{Limits, Refused};
use ferry_core::file::{FileEvent, PARTIAL_DIR};
use ferry_core::node::{Node, NodeConfig};
use ferry_core::proto::manifest_reply::Refusal;

async fn node(root: &Path, name: &str, accept: bool) -> Arc<Node> {
    Node::start(NodeConfig {
        accept: Arc::new(move |o| vec![accept; o.items.len()]),
        ..common::config(root, name)
    })
    .await
    .unwrap()
}

fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn write(p: &Path, data: &[u8]) -> PathBuf {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, data).unwrap();
    p.to_path_buf()
}

/// Files under `dir` (relative path, contents), partials excluded.
fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    fn go(base: &Path, d: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            // `/` between folders on every system, as the names were sent
            let rel = (p.strip_prefix(base).unwrap().to_string_lossy()).replace('\\', "/");
            if rel.starts_with(PARTIAL_DIR) {
                continue;
            }
            if p.is_dir() {
                go(base, &p, out);
            } else {
                out.push((rel, std::fs::read(&p).unwrap()));
            }
        }
    }
    go(dir, dir, &mut out);
    out.sort();
    out
}

fn partials(dl: &Path) -> usize {
    std::fs::read_dir(dl.join(PARTIAL_DIR)).map_or(0, |r| r.count())
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_with_small_and_large_files_arrives_whole() {
    let root = tempfile::tempdir().unwrap();
    let (mac, phone) = (
        node(root.path(), "mac", true).await,
        node(root.path(), "phone", true).await,
    );
    common::pair(&mac, &phone).await;
    let src = root.path().join("src/Trip");
    let mut want = Vec::new();
    for i in 0..300 {
        let data = bytes(i, (i as usize * 997) % 200_000); // packs, including empty files
        write(&src.join(format!("day {}/{i:03}.jpg", i % 3)), &data);
        want.push((format!("Trip/day {}/{i:03}.jpg", i % 3), data));
    }
    let big = bytes(7, (5 << 20) + 12345); // several chunks, ragged end
    write(&src.join("video.mov"), &big);
    want.push(("Trip/video.mov".into(), big));
    want.sort();

    let r = phone.send_files(&mac.device_id(), &[src]).await.unwrap();
    assert_eq!(r.files_sent, 301, "{:?}", r.failed);
    assert!(r.failed.is_empty());
    let dl = root.path().join("mac/dl");
    assert_eq!(tree(&dl), want);
    assert_eq!(partials(&dl), 0, "nothing left in {PARTIAL_DIR}");

    // the same folder again lands beside the first, never mixed in
    phone
        .send_files(&mac.device_id(), &[root.path().join("src/Trip")])
        .await
        .unwrap();
    assert!(dl.join("Trip (1)/video.mov").exists());
    for n in [mac, phone] {
        n.shutdown().await;
    }
}

#[tokio::test]
async fn resumes_from_the_last_whole_chunk_and_rejects_bad_partials() {
    let root = tempfile::tempdir().unwrap();
    let (mac, phone) = (
        node(root.path(), "mac", true).await,
        node(root.path(), "phone", true).await,
    );
    common::pair(&mac, &phone).await;
    let data = bytes(42, (8 << 20) + 100);
    let f = write(&root.path().join("src/movie.bin"), &data);
    let key = format!(
        "v2-{}-{}",
        hex::encode(&blake3::hash(&data).as_bytes()[..16]),
        data.len()
    );
    let parts = root.path().join("mac/dl").join(PARTIAL_DIR);

    // 3.5 MiB already here: resume from 3 MiB (the half chunk isn't trusted)
    write(&parts.join(&key), &data[..(3 << 20) + (512 << 10)]);
    let r = phone
        .send_files(&mac.device_id(), std::slice::from_ref(&f))
        .await
        .unwrap();
    assert_eq!(r.bytes_sent, data.len() as u64 - (3 << 20));
    assert_eq!(
        std::fs::read(root.path().join("mac/dl/movie.bin")).unwrap(),
        data
    );

    // a partial with damage inside its "verified" part: the whole-file check catches it, the
    // file is reported, not saved, and the next try starts clean
    let mut bad = data[..4 << 20].to_vec();
    bad[123] ^= 1;
    write(&parts.join(&key), &bad);
    let r = phone
        .send_files(&mac.device_id(), std::slice::from_ref(&f))
        .await
        .unwrap();
    assert_eq!(r.files_sent, 0);
    assert!(r.failed[0].1.contains("damaged"), "{:?}", r.failed);
    let r = phone.send_files(&mac.device_id(), &[f]).await.unwrap();
    assert_eq!((r.files_sent, r.bytes_sent), (1, data.len() as u64));
    assert_eq!(
        std::fs::read(root.path().join("mac/dl/movie (1).bin")).unwrap(),
        data
    );
    for n in [mac, phone] {
        n.shutdown().await;
    }
}

#[tokio::test]
async fn refusals_declined_no_space_and_limits() {
    let root = tempfile::tempdir().unwrap();
    let (mac, phone) = (
        node(root.path(), "mac", false).await,
        node(root.path(), "phone", true).await,
    );
    common::pair(&mac, &phone).await;
    let files: Vec<PathBuf> = (0..3)
        .map(|i| write(&root.path().join(format!("src/{i}.txt")), b"hello"))
        .collect();
    let refusal = |r: anyhow::Result<_>| r.unwrap_err().downcast_ref::<Refused>().map(|r| r.0);

    // the Mac's user says no
    assert_eq!(
        refusal(phone.send_files(&mac.device_id(), &files).await),
        Some(Refusal::Declined)
    );

    // per-device auto-accept skips the question
    mac.files().set_auto_accept(&phone.device_id(), true);
    assert_eq!(
        phone
            .send_files(&mac.device_id(), &files)
            .await
            .unwrap()
            .files_sent,
        3
    );

    // limits for this sender
    let mut per = std::collections::HashMap::new();
    per.insert(
        phone.device_id(),
        Limits {
            max_files: 2,
            max_bytes: 1 << 30,
        },
    );
    mac.files().set_limits(Limits::default(), per);
    assert_eq!(
        refusal(phone.send_files(&mac.device_id(), &files).await),
        Some(Refusal::Limit)
    );
    mac.files()
        .set_limits(Limits::default(), Default::default());

    // a full disk
    mac.files().set_free_space(Arc::new(|_| Some(1 << 20)));
    assert_eq!(
        refusal(phone.send_files(&mac.device_id(), &files).await),
        Some(Refusal::NoSpace)
    );
    mac.files().set_free_space(Arc::new(|_| None));
    assert_eq!(
        phone
            .send_files(&mac.device_id(), &files)
            .await
            .unwrap()
            .files_sent,
        3
    );
    for n in [mac, phone] {
        n.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_stops_new_files_and_continue_finishes() {
    let root = tempfile::tempdir().unwrap();
    let saved = Arc::new(Mutex::new(0usize));
    let s2 = saved.clone();
    let mac = Node::start(NodeConfig {
        events: Arc::new(move |e| {
            if matches!(e, FileEvent::Saved { .. }) {
                *s2.lock().unwrap() += 1;
            }
        }),
        ..common::config(root.path(), "mac")
    })
    .await
    .unwrap();
    let phone = node(root.path(), "phone", true).await;
    common::pair(&mac, &phone).await;
    let files: Vec<PathBuf> = (0..40)
        .map(|i| {
            write(
                &root.path().join(format!("src/{i}.bin")),
                &bytes(i, 2 << 20),
            )
        })
        .collect();
    let tid: [u8; 16] = rand::random();
    let send = {
        let (phone, mac_id) = (phone.clone(), mac.device_id());
        let files: Vec<_> = files.iter().map(|p| (p.clone(), None)).collect();
        tokio::spawn(async move { phone.send_named(&mac_id, &files, Some(tid)).await })
    };
    // pause as soon as the send exists (while it is still hashing)
    let t = Instant::now();
    while !phone.pause_transfer(&tid, true) {
        assert!(t.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let while_paused = *saved.lock().unwrap();
    assert!(
        while_paused <= 8,
        "at most the streams already open finish ({while_paused})"
    );
    assert!(!send.is_finished());
    assert!(phone.pause_transfer(&tid, false));
    let r = send.await.unwrap().unwrap();
    assert_eq!(r.files_sent, 40);
    for n in [mac, phone] {
        n.shutdown().await;
    }
}

/// P2 exit: sender or receiver killed 20 times at random points; the batch still completes with
/// identical files and nothing partial in Downloads.
#[tokio::test(flavor = "multi_thread")]
async fn batch_survives_twenty_kills() {
    let root = tempfile::tempdir().unwrap();
    let mut mac = node(root.path(), "mac", true).await;
    let phone = node(root.path(), "phone", true).await;
    common::pair(&mac, &phone).await;
    let mut want = Vec::new();
    let mut files = Vec::new();
    for i in 0..12u64 {
        let len = if i % 3 == 0 {
            (3 << 20) + i as usize * 1000
        } else {
            50_000 + i as usize
        };
        let data = bytes(100 + i, len);
        files.push(write(&root.path().join(format!("src/f{i}.bin")), &data));
        want.push(data);
    }
    let mut rng = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    for kill in 0..20 {
        let send = {
            let (phone, mac_id, files) = (phone.clone(), mac.device_id(), files.clone());
            tokio::spawn(async move { phone.send_files(&mac_id, &files).await })
        };
        tokio::time::sleep(Duration::from_millis(next() % 150)).await;
        if kill % 2 == 0 {
            // sender dies: its task is gone and no QUIC close reaches the Mac
            send.abort();
            phone.close_sessions();
        } else {
            // receiver dies and comes back with the same data
            mac.shutdown().await;
            drop(mac);
            mac = node(root.path(), "mac", true).await;
            let _ = send.await;
        }
    }
    // Like an app's retry: the first try after a kill may still be dialing a gone session.
    let mut tries = 0;
    let r = loop {
        tries += 1;
        match phone.send_files(&mac.device_id(), &files).await {
            Ok(r) => break r,
            Err(e) if tries < 5 => {
                eprintln!("retry after: {e:#}");
                phone.close_sessions();
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(e) => panic!("{e:#}"),
        }
    };
    assert!(r.failed.is_empty(), "{:?}", r.failed);
    let dl = root.path().join("mac/dl");
    // every file arrived intact at least once (killed attempts may have finished some)
    let got = tree(&dl);
    for (i, data) in want.iter().enumerate() {
        assert!(
            got.iter()
                .any(|(n, d)| n.starts_with(&format!("f{i}")) && d == data),
            "f{i} missing or damaged"
        );
    }
    assert!(
        got.iter()
            .all(|(n, d)| want.iter().any(|w| w == d) && n.ends_with(".bin")),
        "a partial file reached Downloads"
    );
    assert_eq!(partials(&dl), 0);
    for n in [mac, phone] {
        n.shutdown().await;
    }
}

/// P2 exit: 10,000 files of 50 KB at 60% or more of bulk throughput.
/// `cargo test --release -p ferry-cli --test transfers -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "throughput: run in release"]
async fn ten_thousand_small_files_vs_bulk() {
    let root = tempfile::tempdir().unwrap();
    let (mac, phone) = (
        node(root.path(), "mac", true).await,
        node(root.path(), "phone", true).await,
    );
    common::pair(&mac, &phone).await;
    let small_dir = root.path().join("src/small");
    for i in 0..10_000u64 {
        write(&small_dir.join(format!("{i:05}.bin")), &bytes(i, 50_000));
    }
    let big = write(&root.path().join("src/bulk.bin"), &bytes(1, 500_000_000));
    let rate = |r: &ferry_core::file::SendReport| r.bytes_sent as f64 / r.elapsed.as_secs_f64();
    let bulk = phone.send_files(&mac.device_id(), &[big]).await.unwrap();
    let small = phone
        .send_files(&mac.device_id(), &[small_dir])
        .await
        .unwrap();
    assert_eq!(small.files_sent, 10_000);
    let ratio = rate(&small) / rate(&bulk);
    eprintln!(
        "bulk {:.1} MiB/s, 10,000 × 50 KB {:.1} MiB/s = {:.0}%",
        rate(&bulk) / 1048576.0,
        rate(&small) / 1048576.0,
        ratio * 100.0
    );
    assert!(ratio >= 0.6, "small files at {:.0}% of bulk", ratio * 100.0);
    for n in [mac, phone] {
        n.shutdown().await;
    }
}
