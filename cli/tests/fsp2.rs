//! P9: cursor and keyboard over datagrams between two computers (FSP2 over a real session).

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferry_core::fsp2::{self, Action, Edge, Injector, SourceEvent, SourceLink};
use ferry_core::node::Node;
use tokio::sync::mpsc;

/// Records what the target would inject.
#[derive(Default)]
struct Recorder(Mutex<Vec<Action>>);

impl Injector for Recorder {
    fn size(&self) -> (u32, u32) {
        (1000, 500)
    }
    fn act(&self, a: &Action) {
        self.0.lock().unwrap().push(a.clone());
    }
}

impl Recorder {
    async fn wait_for(&self, what: &str, f: impl Fn(&[Action]) -> bool) {
        for _ in 0..300 {
            if f(&self.0.lock().unwrap()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}: {:?}", self.0.lock().unwrap());
    }
}

async fn two(allowed: bool) -> (tempfile::TempDir, Arc<Node>, Arc<Node>, Arc<Recorder>) {
    let dir = tempfile::tempdir().unwrap();
    let rec = Arc::new(Recorder::default());
    let mut cfg = common::config(dir.path(), "target");
    let r = rec.clone();
    cfg.on_screen = Arc::new(move |_peer, screen| {
        let r = r.clone();
        tokio::spawn(async move {
            if screen.version == fsp2::CHANNEL_VERSION {
                let _ = fsp2::serve_target(screen, r, allowed).await;
            }
        });
    });
    let target = Node::start(cfg).await.unwrap();
    let source = Node::start(common::config(dir.path(), "source"))
        .await
        .unwrap();
    common::pair(&target, &source).await;
    (dir, source, target, rec)
}

#[tokio::test]
async fn cross_move_click_type_and_come_back() {
    let (_dir, source, target, rec) = two(true).await;
    let (tx, mut events) = mpsc::unbounded_channel();
    let link = SourceLink::connect(&source, &target.device_id(), tx)
        .await
        .unwrap();
    assert_eq!(link.target_size, (1000, 500));

    // our right edge → its left edge, halfway down
    link.cross(Edge::Left, 0.5);
    assert_eq!(
        events.recv().await,
        Some(SourceEvent::CrossAcked { epoch: 1 })
    );
    rec.wait_for("enter", |a| a.contains(&Action::Enter { x: 0.0, y: 0.5 }))
        .await;

    for _ in 0..10 {
        link.motion(20.0, 5.0); // 200 px right, 50 px down in total
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
    rec.wait_for("the last move", |a| {
        a.iter()
            .any(|m| matches!(m, Action::MoveTo { x, y } if near(*x, 0.2) && near(*y, 0.6)))
    })
    .await;
    link.button(1, true);
    link.button(1, false);
    link.key(0x04, true, 0);
    link.key(0x04, false, 0);
    rec.wait_for("click and key", |a| {
        a.ends_with(&[
            Action::Button {
                button: 1,
                down: false,
            },
            Action::Key {
                hid_usage: 0x04,
                down: true,
                modifiers: 0,
            },
            Action::Key {
                hid_usage: 0x04,
                down: false,
                modifiers: 0,
            },
        ])
    })
    .await;
    let clicks: Vec<_> = rec
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|a| matches!(a, Action::Button { .. }))
        .cloned()
        .collect();
    assert_eq!(clicks.len(), 2);

    // back out through the left edge: the pointer is ours again, on our right edge
    link.motion(-400.0, 0.0);
    let back = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap();
    let Some(SourceEvent::Returned { edge, fraction }) = back else {
        panic!("{back:?}")
    };
    assert_eq!(edge, Edge::Right);
    assert!(near(fraction, 0.6), "{fraction}");
    assert!(!link.active());
    rec.wait_for("leave", |a| a.last() == Some(&Action::Leave))
        .await;
}

#[tokio::test]
async fn a_silent_source_leaves_no_key_held() {
    let (_dir, source, target, rec) = two(true).await;
    let (tx, _events) = mpsc::unbounded_channel();
    let link = SourceLink::connect(&source, &target.device_id(), tx)
        .await
        .unwrap();
    link.cross(Edge::Left, 0.5);
    link.key(0xE1, true, 0x02); // shift held…
    rec.wait_for("shift down", |a| {
        a.iter().any(|x| {
            matches!(
                x,
                Action::Key {
                    hid_usage: 0xE1,
                    down: true,
                    ..
                }
            )
        })
    })
    .await;
    // …and the source vanishes without letting go (crash, sleep, cable pulled)
    std::mem::forget(link);
    source.shutdown().await;
    rec.wait_for("shift released", |a| {
        a.iter().any(|x| {
            matches!(
                x,
                Action::Key {
                    hid_usage: 0xE1,
                    down: false,
                    ..
                }
            )
        })
    })
    .await;
}

#[tokio::test]
async fn remote_input_off_by_default_says_so() {
    let (_dir, source, target, _rec) = two(false).await;
    let (tx, _events) = mpsc::unbounded_channel();
    let err = SourceLink::connect(&source, &target.device_id(), tx)
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("remote input is off"), "{err:#}");
}
