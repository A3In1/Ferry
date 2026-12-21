//! P13.2: the numbers in docs/benchmark.md that can be measured without devices, on loopback.
//! `cargo test -p ferry-cli --release --test benchmark -- --ignored --nocapture` prints them.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferry_core::camera::{CameraFeed, CameraSource, CameraStart};
use ferry_core::media::{Frame, Record};
use ferry_core::node::Node;

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() - 1) as f64 * p).round() as usize]
}

/// A camera that pushes a 60 KB frame every 33 ms, stamped with its send time.
struct Clock(Mutex<Option<Arc<CameraFeed>>>);

impl CameraSource for Clock {
    fn start(&self, _p: &str, _r: &CameraStart, feed: Arc<CameraFeed>) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(feed.clone());
        let t0 = Instant::now();
        std::thread::spawn(move || {
            let mut n = 0u64;
            loop {
                let mut data = vec![0u8; 60_000];
                data[..8].copy_from_slice(&(t0.elapsed().as_micros() as u64).to_be_bytes());
                let flags = if n.is_multiple_of(60) { 1 } else { 0 };
                if !feed.frame(Frame {
                    pts_us: n,
                    flags,
                    data,
                }) {
                    break;
                }
                n += 1;
                std::thread::sleep(Duration::from_millis(33));
            }
        });
        Ok(())
    }
    fn stop(&self) {
        if let Some(f) = self.0.lock().unwrap().take() {
            f.close();
        }
    }
    fn keyframe(&self) {}
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "benchmark: run with --ignored --release"]
async fn loopback_benchmark() {
    let dir = tempfile::tempdir().unwrap();
    let a = Node::start(common::config(dir.path(), "a")).await.unwrap();
    let b = Node::start(common::config(dir.path(), "b")).await.unwrap();
    common::pair(&a, &b).await;

    // files: one 512 MiB file
    let f = dir.path().join("big.bin");
    {
        use std::io::Write;
        let mut w = std::io::BufWriter::new(std::fs::File::create(&f).unwrap());
        let block: Vec<u8> = (0..1 << 20).map(|i| (i * 7 % 251) as u8).collect();
        for _ in 0..512 {
            w.write_all(&block).unwrap();
        }
    }
    let t = Instant::now();
    a.send_files(&b.device_id(), std::slice::from_ref(&f))
        .await
        .unwrap();
    let secs = t.elapsed().as_secs_f64();
    println!("file_512mib_mb_per_s {:.0}", 512.0 * 1.048_576 / secs);

    // events: 500 clipboard events, each send waiting for its stream to be taken
    let mut rtts = vec![];
    for i in 0..500 {
        let t = Instant::now();
        a.send_event(&b.device_id(), &common::clip(&format!("{i}")))
            .await
            .unwrap();
        rtts.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    println!(
        "event_send_ms p50 {:.2} p99 {:.2}",
        pct(&mut rtts.clone(), 0.5),
        pct(&mut rtts, 0.99)
    );

    // camera: phone a → desktop b, 300 frames at 30 fps
    a.set_camera_source(Some(Arc::new(Clock(Mutex::default()))));
    a.set_camera_peers(vec![b.device_id()]);
    let t0 = Instant::now();
    let lat: Arc<Mutex<Vec<f64>>> = Arc::default();
    let l2 = lat.clone();
    let s = b
        .open_camera(
            &a.device_id(),
            CameraStart::default(),
            move |r| {
                if let Record::Frame(f) = r {
                    let sent = u64::from_be_bytes(f.data[..8].try_into().unwrap());
                    let now = t0.elapsed().as_micros() as u64;
                    l2.lock()
                        .unwrap()
                        .push(now.saturating_sub(sent) as f64 / 1000.0);
                }
            },
            |_| {},
        )
        .await
        .unwrap();
    while lat.lock().unwrap().len() < 300 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    s.stop().await;
    let mut v = lat.lock().unwrap().clone();
    // the two clocks differ by the start offset: report spread above the smallest
    let min = v.iter().cloned().fold(f64::MAX, f64::min);
    v.iter_mut().for_each(|x| *x -= min);
    println!(
        "camera_frame_jitter_ms p50 {:.2} p99 {:.2}",
        pct(&mut v.clone(), 0.5),
        pct(&mut v, 0.99)
    );
}
