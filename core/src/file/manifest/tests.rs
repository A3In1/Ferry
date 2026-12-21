use std::time::{Duration, SystemTime};

use super::*;

#[tokio::test]
async fn chunk_frames_round_trip_and_reject_damage() {
    let frame = |data: &[u8], hash: [u8; 32]| {
        let mut v = (data.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(data);
        v.extend_from_slice(&hash);
        v
    };
    let good = frame(b"hello", *blake3::hash(b"hello").as_bytes());
    let mut buf = Vec::new();
    assert_eq!(read_chunk(&mut &good[..], &mut buf, 100).await.unwrap(), 5);
    assert_eq!(buf, b"hello");

    let bad = frame(b"hellp", *blake3::hash(b"hello").as_bytes());
    let e = read_chunk(&mut &bad[..], &mut buf, 100).await.unwrap_err();
    assert_eq!(error_code(&e), ErrorCode::HashMismatch);
    // longer than what is left of the file, or than a chunk: refused before allocating
    assert!(read_chunk(&mut &good[..], &mut buf, 4).await.is_err());
    let huge = (u32::MAX).to_be_bytes();
    assert!(
        read_chunk(&mut &huge[..], &mut buf, u64::MAX)
            .await
            .is_err()
    );
    // truncated
    assert!(
        read_chunk(&mut &good[..good.len() - 1], &mut buf, 100)
            .await
            .is_err()
    );
}

/// Random bytes never panic the frame reader (a cheap stand-in for the fuzz target).
#[tokio::test]
async fn chunk_reader_survives_garbage() {
    let mut buf = Vec::new();
    for seed in 0..20_000u32 {
        let len = (seed % 64) as usize;
        let junk: Vec<u8> = (0..len)
            .map(|i| (seed.wrapping_mul(2_654_435_761).wrapping_add(i as u32 * 97) >> 7) as u8)
            .collect();
        let _ = read_chunk(&mut &junk[..], &mut buf, CHUNK).await;
    }
}

#[test]
fn full_disk_is_no_space() {
    let e = anyhow::Error::from(std::io::Error::from_raw_os_error(28)).context("write");
    assert_eq!(error_code(&e), ErrorCode::NoSpace);
    let e = anyhow::Error::from(std::io::Error::other("x"));
    assert_eq!(error_code(&e), ErrorCode::Io);
}

#[test]
fn sources_walk_folders_in_order_and_skip_hidden() {
    let d = tempfile::tempdir().unwrap();
    let top = d.path().join("Trip");
    fs::create_dir_all(top.join("day 2")).unwrap();
    fs::write(top.join("b.jpg"), b"b").unwrap();
    fs::write(top.join("a.jpg"), b"a").unwrap();
    fs::write(top.join(".DS_Store"), b"x").unwrap();
    fs::write(top.join("day 2/c.jpg"), b"c").unwrap();
    let one = d.path().join("one.txt");
    fs::write(&one, b"1").unwrap();
    let s = sources(&[(top, None), (one, Some("Notes/renamed.txt".into()))]).unwrap();
    let got: Vec<(String, String)> = s.into_iter().map(|s| (s.folder, s.name)).collect();
    assert_eq!(
        got,
        [
            ("Trip", "a.jpg"),
            ("Trip", "b.jpg"),
            ("Trip/day 2", "c.jpg"),
            ("Notes", "renamed.txt")
        ]
        .map(|(a, b)| (a.to_string(), b.to_string()))
    );
}

#[test]
fn old_partials_are_cleaned_up() {
    let d = tempfile::tempdir().unwrap();
    let rx = Receiver::new(
        d.path().to_path_buf(),
        Arc::new(|o| vec![true; o.items.len()]),
        Arc::new(|_| {}),
    );
    let parts = d.path().join(PARTIAL_DIR);
    fs::create_dir_all(&parts).unwrap();
    let (old, fresh) = (parts.join("v2-old-1"), parts.join("v2-new-1"));
    fs::write(&old, b"x").unwrap();
    fs::write(&fresh, b"y").unwrap();
    let eight_days = SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
    fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(eight_days)
        .unwrap();
    assert_eq!(rx.clean_partials(PARTIAL_MAX_AGE), 1);
    assert!(!old.exists() && fresh.exists());
}

#[test]
fn free_space_reads_the_volume() {
    let d = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    assert!(free_space(&d.path().join("not/yet/made")).is_some_and(|f| f > 0));
}
