//! P11.1: a phone's camera on a desktop over the media channel.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferry_core::camera::{CameraFeed, CameraSource, CameraStart, Lens};
use ferry_core::media::{Codec, FLAG_CONFIG, FLAG_KEY, Frame, Header, Record};
use ferry_core::node::Node;
use tokio::sync::mpsc;

/// A stand-in camera: a header, a config frame, then a frame every 10 ms until stopped.
#[derive(Default)]
struct FakeCamera {
    started: Mutex<Vec<CameraStart>>,
    feed: Mutex<Option<Arc<CameraFeed>>>,
    keyframes: Mutex<u32>,
    stopped: Mutex<u32>,
}

impl CameraSource for FakeCamera {
    fn start(&self, _peer: &str, req: &CameraStart, feed: Arc<CameraFeed>) -> Result<(), String> {
        if req.lens == Lens::External {
            return Err("no external camera".into());
        }
        self.started.lock().unwrap().push(*req);
        *self.feed.lock().unwrap() = Some(feed.clone());
        let (w, h) = (req.width, req.height);
        std::thread::spawn(move || {
            feed.header(Header {
                codec: Codec::H264,
                width: w,
                height: h,
                fps: 30,
                rotation: 90,
            });
            let mut pts = 0u64;
            let mut flags = FLAG_CONFIG;
            loop {
                let f = Frame {
                    pts_us: pts,
                    flags,
                    data: vec![0, 0, 0, 1, 0x65, pts as u8],
                };
                if !feed.frame(f) {
                    break;
                }
                flags = if pts.is_multiple_of(300_000) {
                    FLAG_KEY
                } else {
                    0
                };
                pts += 33_000;
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Ok(())
    }

    fn stop(&self) {
        *self.stopped.lock().unwrap() += 1;
        if let Some(f) = self.feed.lock().unwrap().take() {
            f.close();
        }
    }

    fn keyframe(&self) {
        *self.keyframes.lock().unwrap() += 1;
    }
}

async fn wait(cond: impl Fn() -> bool) {
    for _ in 0..100 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out");
}

#[tokio::test]
async fn camera_frames_reach_the_desktop() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Node::start(common::config(dir.path(), "phone"))
        .await
        .unwrap();
    let laptop = Node::start(common::config(dir.path(), "laptop"))
        .await
        .unwrap();
    common::pair(&phone, &laptop).await;
    let cam = Arc::new(FakeCamera::default());
    phone.set_camera_source(Some(cam.clone()));
    let req = CameraStart {
        width: 1280,
        height: 720,
        ..Default::default()
    };
    let open = |req: CameraStart| {
        let (tx, rx) = mpsc::unbounded_channel::<Record>();
        let (etx, erx) = mpsc::unbounded_channel::<String>();
        let laptop = laptop.clone();
        let phone_id = phone.device_id();
        async move {
            let s = laptop
                .open_camera(
                    &phone_id,
                    req,
                    move |r| {
                        let _ = tx.send(r);
                    },
                    move |why| {
                        let _ = etx.send(why);
                    },
                )
                .await;
            (s, rx, erx)
        }
    };

    // off by default for every computer
    let (s, _, _) = open(req).await;
    let err = s.err().expect("refused").to_string();
    assert!(err.contains("isn't turned on"), "{err}");
    assert!(cam.started.lock().unwrap().is_empty());

    phone.set_camera_peers(vec![laptop.device_id()]);
    // the app's own refusal reaches the desktop
    let (s, _, _) = open(CameraStart {
        lens: Lens::External,
        ..req
    })
    .await;
    assert!(s.err().unwrap().to_string().contains("no external camera"));

    let (s, mut rx, mut ended) = open(req).await;
    let session = s.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        first,
        Record::Header(Header {
            codec: Codec::H264,
            width: 1280,
            height: 720,
            fps: 30,
            rotation: 90
        })
    );
    let mut frames = 0;
    while frames < 10 {
        if let Some(Record::Frame(_)) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
        {
            frames += 1;
        }
    }

    // one camera, one desktop at a time
    let (s, _, _) = open(req).await;
    assert!(s.err().unwrap().to_string().contains("already in use"));

    session.keyframe().await.unwrap();
    wait(|| *cam.keyframes.lock().unwrap() >= 1).await;

    // turning Camera off for this computer on the phone ends it, with a reason
    phone.set_camera_peers(vec![]);
    let why = tokio::time::timeout(Duration::from_secs(5), ended.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(why.contains("turned off"), "{why}");
    wait(|| *cam.stopped.lock().unwrap() >= 1).await;
    assert_eq!(session.ended().as_deref(), Some(why.as_str()));

    // turned on again: a new session works, and stopping from the desktop ends it on the phone
    phone.set_camera_peers(vec![laptop.device_id()]);
    let (s, mut rx, _) = open(req).await;
    let session = s.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .is_some()
    );
    session.stop().await;
    wait(|| *cam.stopped.lock().unwrap() >= 2).await;
    assert_eq!(cam.started.lock().unwrap().len(), 2);

    // the phone's camera is taken by another app: the desktop hears why, and can start again
    let (s, _rx, mut ended) = open(req).await;
    let _session = s.unwrap();
    let feed = cam.feed.lock().unwrap().clone().unwrap();
    feed.finish("another app took the camera");
    let why = tokio::time::timeout(Duration::from_secs(5), ended.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(why, "another app took the camera");
    wait(|| *cam.stopped.lock().unwrap() >= 3).await;
    let (s, _rx, _) = open(req).await;
    s.unwrap().stop().await;
}
