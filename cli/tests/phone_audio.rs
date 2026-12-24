//! Phone audio on a computer (`media.audio/1`) between two nodes.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferry_core::audio::{AudioFeed, AudioSource, AudioStart, Chunk, Format, PCM_S16LE, Record};
use ferry_core::node::Node;
use tokio::sync::mpsc;

/// A stand-in capture: the format, then 10 ms of silence every 10 ms until stopped.
#[derive(Default)]
struct FakeCapture {
    started: Mutex<Vec<AudioStart>>,
    feed: Mutex<Option<Arc<AudioFeed>>>,
    stopped: Mutex<u32>,
    /// The person said no to the phone's prompt.
    decline: Mutex<bool>,
}

impl AudioSource for FakeCapture {
    fn start(&self, _peer: &str, req: &AudioStart, feed: Arc<AudioFeed>) -> Result<(), String> {
        if *self.decline.lock().unwrap() {
            return Err("Sharing the phone's sound wasn't allowed on the phone".into());
        }
        self.started.lock().unwrap().push(*req);
        *self.feed.lock().unwrap() = Some(feed.clone());
        let (rate, ch) = (req.sample_rate, req.channels);
        std::thread::spawn(move || {
            feed.format(Format {
                sample_rate: rate,
                channels: ch,
                encoding: PCM_S16LE,
            });
            let per_10ms = (rate as usize / 100) * ch as usize * 2;
            let mut pts = 0u64;
            while feed.chunk(Chunk {
                pts_us: pts,
                data: vec![0; per_10ms],
            }) {
                pts += 10_000;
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
async fn phone_sound_plays_on_the_computer() {
    let dir = tempfile::tempdir().unwrap();
    let phone = Node::start(common::config(dir.path(), "phone"))
        .await
        .unwrap();
    let laptop = Node::start(common::config(dir.path(), "laptop"))
        .await
        .unwrap();
    common::pair(&phone, &laptop).await;
    let cap = Arc::new(FakeCapture::default());
    phone.set_audio_source(Some(cap.clone()));
    let open = || {
        let (tx, rx) = mpsc::unbounded_channel::<Record>();
        let (etx, erx) = mpsc::unbounded_channel::<String>();
        let laptop = laptop.clone();
        let phone_id = phone.device_id();
        async move {
            let s = laptop
                .open_audio(
                    &phone_id,
                    AudioStart::default(),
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
    let (s, _, _) = open().await;
    let err = s.err().expect("refused").to_string();
    assert!(err.contains("isn't turned on"), "{err}");
    assert!(cap.started.lock().unwrap().is_empty());

    // the person says no to the phone's prompt
    phone.set_audio_peers(vec![laptop.device_id()]);
    *cap.decline.lock().unwrap() = true;
    let (s, _, _) = open().await;
    assert!(s.err().unwrap().to_string().contains("wasn't allowed"));
    *cap.decline.lock().unwrap() = false;

    let (s, mut rx, mut ended) = open().await;
    let session = s.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        first,
        Record::Format(Format {
            sample_rate: 48_000,
            channels: 2,
            encoding: PCM_S16LE
        })
    );
    let mut chunks = 0;
    while chunks < 10 {
        if let Some(Record::Chunk(c)) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
        {
            assert_eq!(c.data.len(), 1920);
            chunks += 1;
        }
    }

    // one computer at a time
    let (s, _, _) = open().await;
    assert!(s.err().unwrap().to_string().contains("already playing"));

    // turning Sound off for this computer on the phone ends it, with a reason
    phone.set_audio_peers(vec![]);
    let why = tokio::time::timeout(Duration::from_secs(5), ended.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(why.contains("turned off"), "{why}");
    wait(|| *cap.stopped.lock().unwrap() >= 1).await;
    drop(session);

    // on again: a new session works, and stopping on the computer ends it on the phone
    phone.set_audio_peers(vec![laptop.device_id()]);
    let (s, mut rx, _) = open().await;
    let session = s.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .is_some()
    );
    session.stop().await;
    wait(|| *cap.stopped.lock().unwrap() >= 2).await;
    assert_eq!(cap.started.lock().unwrap().len(), 2);

    // the phone's app stops on its own (the person ended sharing): the computer hears why
    let (s, _rx, mut ended) = open().await;
    let _session = s.unwrap();
    wait(|| cap.feed.lock().unwrap().is_some()).await;
    let feed = cap.feed.lock().unwrap().clone().unwrap();
    feed.close();
    let why = tokio::time::timeout(Duration::from_secs(5), ended.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(why.contains("stopped sharing"), "{why}");
}
