//! P9 cursor and keyboard: this computer's mouse and keyboard move onto a paired computer placed
//! beside it, and a paired computer's can move onto this one (only when allowed, S7).
//!
//! The OS parts (capture with the pointer parked, posting input) are in `input_windows` and
//! `input_x11`; the protocol is `ferry_core::fsp2`. Everything here that needs no screen is
//! tested below.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferry_core::fsp2::{self, Action, Edge, Injector, SourceEvent, SourceLink};
use ferry_core::node::Node;
use tokio::sync::mpsc;

/// What the capture side reports.
#[derive(Debug, Clone, PartialEq)]
pub enum CaptureEvent {
    /// The pointer pushed against this edge of our desktop, `fraction` along it.
    EdgeHit {
        edge: Edge,
        fraction: f32,
    },
    /// While grabbed: raw movement in pixels.
    Motion {
        dx: f32,
        dy: f32,
    },
    Button {
        button: u8,
        down: bool,
    },
    Key {
        hid: u16,
        down: bool,
        modifiers: u8,
    },
    /// Wheel lines, +dy = up.
    Scroll {
        dx: f32,
        dy: f32,
    },
    /// Ctrl+Alt+Esc: take the pointer back / stop being controlled.
    Hotkey,
}

/// The OS input side.
pub trait Input: Send + Sync {
    /// On: swallow local input and report it (the pointer is on another computer).
    fn grab(&self, on: bool);
    /// Puts our pointer at `fraction` along our `edge`, just inside.
    fn place(&self, edge: Edge, fraction: f32);
}

/// Capture and injection.
pub type Platform = (Arc<dyn Input>, Arc<dyn Injector>);

/// Capture and injection for this session type, or why there are none.
pub fn platform(events: std::sync::mpsc::Sender<CaptureEvent>) -> Result<Platform, String> {
    #[cfg(windows)]
    {
        crate::input_windows::start(events)
    }
    #[cfg(target_os = "linux")]
    {
        if is_wayland() {
            let _ = events;
            return Err(WAYLAND.into());
        }
        crate::input_x11::start(events)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = events;
        Err("Cursor and keyboard sharing isn't available here.".into())
    }
}

pub const WAYLAND: &str =
    "Sharing the mouse and keyboard needs an X11 session for now; Wayland support comes later.";

#[cfg(target_os = "linux")]
fn is_wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t == "wayland")
        || (std::env::var_os("WAYLAND_DISPLAY").is_some() && std::env::var_os("DISPLAY").is_none())
}

/// Cross after pushing this far into an edge…
pub const PUSH_PX: f64 = 8.0;
/// …without pausing longer than this.
pub const PUSH_PAUSE: Duration = Duration::from_millis(400);

/// Edge crossing (same feel as Share Cursor, FSP1): the pointer crosses after pushing
/// [`PUSH_PX`] into an edge of the desktop; a pause longer than [`PUSH_PAUSE`] starts over.
#[derive(Debug, Default)]
pub struct EdgePush {
    edge: Option<Edge>,
    pushed: f64,
    last: Option<Instant>,
}

impl EdgePush {
    /// `pos`: pointer position; `desk`: (x, y, width, height) of the whole desktop; `d`: the
    /// movement that just happened (raw, so it's seen at the edge). Edges in `armed` only.
    pub fn feed(
        &mut self,
        pos: (f64, f64),
        desk: (f64, f64, f64, f64),
        d: (f64, f64),
        armed: &[Edge],
        now: Instant,
    ) -> Option<(Edge, f32)> {
        let (x, y, w, h) = desk;
        let at = if pos.0 <= x && d.0 < 0.0 {
            Some((Edge::Left, -d.0))
        } else if pos.0 >= x + w - 1.0 && d.0 > 0.0 {
            Some((Edge::Right, d.0))
        } else if pos.1 <= y && d.1 < 0.0 {
            Some((Edge::Top, -d.1))
        } else if pos.1 >= y + h - 1.0 && d.1 > 0.0 {
            Some((Edge::Bottom, d.1))
        } else {
            None
        };
        let Some((edge, push)) = at.filter(|(e, _)| armed.contains(e)) else {
            *self = Self::default();
            return None;
        };
        let paused = self
            .last
            .is_some_and(|l| now.duration_since(l) > PUSH_PAUSE);
        if self.edge != Some(edge) || paused {
            self.edge = Some(edge);
            self.pushed = 0.0;
        }
        self.last = Some(now);
        self.pushed += push;
        if self.pushed < PUSH_PX {
            return None;
        }
        *self = Self::default();
        let fraction = match edge {
            Edge::Left | Edge::Right => (pos.1 - y) / h.max(1.0),
            Edge::Top | Edge::Bottom => (pos.0 - x) / w.max(1.0),
        };
        Some((edge, fraction.clamp(0.0, 1.0) as f32))
    }
}

/// Where a peer sits, as saved in settings ("left", "right", "above", "below").
pub fn parse_side(s: &str) -> Option<Edge> {
    Some(match s {
        "left" => Edge::Left,
        "right" => Edge::Right,
        "above" => Edge::Top,
        "below" => Edge::Bottom,
        _ => return None,
    })
}

/// The peer placed at each edge of this desktop (the first one wins if two share an edge).
pub fn layout(saved: &HashMap<String, String>) -> Vec<(Edge, String)> {
    let mut out: Vec<(Edge, String)> = Vec::new();
    let mut peers: Vec<_> = saved.iter().collect();
    peers.sort();
    for (peer, side) in peers {
        if let Some(e) = parse_side(side)
            && !out.iter().any(|(o, _)| *o == e)
        {
            out.push((e, peer.clone()));
        }
    }
    out
}

/// Ctrl+Alt+Esc from HID modifier bits and a key.
pub fn is_hotkey(hid: u16, modifiers: u8) -> bool {
    use ferry_core::keymap::{MOD_LALT, MOD_LCTRL, MOD_RALT, MOD_RCTRL};
    hid == 0x29
        && modifiers & (MOD_LCTRL | MOD_RCTRL) != 0
        && modifiers & (MOD_LALT | MOD_RALT) != 0
}

/// What the app shows about remote input.
pub trait Status: Send + Sync {
    /// This computer's pointer is on `peer` (`None`: back home).
    fn using(&self, peer: Option<&str>);
    /// `peer` is using this computer's mouse and keyboard (`None`: not any more).
    fn controlled(&self, peer: Option<&str>);
    fn say(&self, text: &str);
}

/// Runs the source side: edge hits cross to the peer placed there, then local input goes over
/// until the pointer comes back or Ctrl+Alt+Esc.
pub async fn run_source(
    node: Arc<Node>,
    input: Arc<dyn Input>,
    mut captured: mpsc::UnboundedReceiver<CaptureEvent>,
    layout_now: impl Fn() -> Vec<(Edge, String)> + Send + 'static,
    status: Arc<dyn Status>,
    stop_serving: impl Fn() + Send + 'static,
) {
    let mut link: Option<(String, SourceLink, mpsc::UnboundedReceiver<SourceEvent>)> = None;
    loop {
        let event = if let Some((_, _, events)) = link.as_mut() {
            tokio::select! {
                c = captured.recv() => match c { Some(c) => Ok(c), None => break },
                e = events.recv() => Err(e),
            }
        } else {
            match captured.recv().await {
                Some(c) => Ok(c),
                None => break,
            }
        };
        match event {
            Ok(CaptureEvent::EdgeHit { edge, fraction }) => {
                let Some(peer) = (layout_now().into_iter())
                    .find(|(e, _)| *e == edge)
                    .map(|(_, p)| p)
                else {
                    continue;
                };
                if link.as_ref().is_none_or(|(p, _, _)| *p != peer) {
                    let (tx, rx) = mpsc::unbounded_channel();
                    match SourceLink::connect(&node, &peer, tx).await {
                        Ok(l) => link = Some((peer.clone(), l, rx)),
                        Err(e) => {
                            status.say(&format!("Couldn't move the pointer over: {e:#}"));
                            continue;
                        }
                    }
                }
                let (p, l, _) = link.as_ref().unwrap();
                l.cross(edge.opposite(), fraction);
                input.grab(true);
                status.using(Some(p));
            }
            Ok(CaptureEvent::Hotkey) => {
                if let Some((_, l, _)) = link.as_ref()
                    && l.active()
                {
                    l.take_back();
                    input.grab(false); // the pointer stays where it left
                    status.using(None);
                } else {
                    stop_serving();
                }
            }
            Ok(c) => {
                let Some((_, l, _)) = link.as_ref() else {
                    continue;
                };
                match c {
                    CaptureEvent::Motion { dx, dy } => l.motion(dx, dy),
                    CaptureEvent::Button { button, down } => l.button(button, down),
                    CaptureEvent::Key {
                        hid,
                        down,
                        modifiers,
                    } => l.key(hid, down, modifiers),
                    CaptureEvent::Scroll { dx, dy } => l.scroll(dx, dy, 0),
                    _ => {}
                }
            }
            Err(Some(SourceEvent::Returned { edge, fraction })) => {
                input.grab(false);
                input.place(edge, fraction);
                status.using(None);
            }
            Err(Some(SourceEvent::Ended { reason, detail })) => {
                input.grab(false);
                status.using(None);
                if reason == fsp2::END_NOT_ALLOWED {
                    status.say(&format!(
                        "The other computer doesn't allow this one's mouse and keyboard yet. On it, turn on \"Let this device use my mouse and keyboard\" ({detail})."
                    ));
                }
                link = None;
            }
            Err(Some(SourceEvent::CrossAcked { .. })) => {}
            Err(None) => {
                input.grab(false);
                status.using(None);
                link = None;
            }
        }
    }
}

/// The injector plus the indicator: shows who is using this computer while they are.
pub struct Indicated {
    pub inner: Arc<dyn Injector>,
    pub peer: String,
    pub status: Arc<dyn Status>,
    /// Nothing is posted on a lock screen or secure desktop.
    pub locked: fn() -> bool,
}

impl Injector for Indicated {
    fn size(&self) -> (u32, u32) {
        self.inner.size()
    }
    fn act(&self, a: &Action) {
        match a {
            Action::Enter { .. } => self.status.controlled(Some(&self.peer)),
            Action::Leave => self.status.controlled(None),
            _ => {}
        }
        if (self.locked)()
            && !matches!(
                a,
                Action::Button { down: false, .. } | Action::Key { down: false, .. }
            )
        {
            return; // releases still go through, so nothing stays held
        }
        self.inner.act(a);
    }
}

/// Target sessions being served, so the hotkey or the window can stop them.
#[derive(Default)]
pub struct Serving(Mutex<HashMap<u64, tokio::task::AbortHandle>>);

impl Serving {
    pub fn add(&self, h: tokio::task::AbortHandle) -> u64 {
        let id: u64 = rand::random();
        self.0.lock().unwrap().insert(id, h);
        id
    }
    pub fn done(&self, id: u64) {
        self.0.lock().unwrap().remove(&id);
    }
    /// Ends every session (the other side's pointer goes home; held keys were released).
    pub fn stop_all(&self) -> usize {
        let all: Vec<_> = self.0.lock().unwrap().drain().map(|(_, h)| h).collect();
        for h in &all {
            h.abort();
        }
        all.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESK: (f64, f64, f64, f64) = (0.0, 0.0, 1920.0, 1080.0);

    #[test]
    fn crossing_needs_a_push() {
        let mut p = EdgePush::default();
        let t = Instant::now();
        let right = [Edge::Right];
        // moving along the edge doesn't count, nor does arriving there
        assert_eq!(p.feed((1919.0, 500.0), DESK, (0.0, 30.0), &right, t), None);
        assert_eq!(p.feed((1919.0, 540.0), DESK, (5.0, 0.0), &right, t), None);
        assert_eq!(
            p.feed(
                (1919.0, 540.0),
                DESK,
                (4.0, 0.0),
                &right,
                t + Duration::from_millis(16)
            ),
            Some((Edge::Right, 0.5))
        );
        // a pause starts over
        assert_eq!(p.feed((1919.0, 540.0), DESK, (6.0, 0.0), &right, t), None);
        let later = t + PUSH_PAUSE + Duration::from_millis(50);
        assert_eq!(
            p.feed((1919.0, 540.0), DESK, (6.0, 0.0), &right, later),
            None
        );
        // an edge with nobody there never crosses
        let mut q = EdgePush::default();
        for i in 0..10 {
            assert_eq!(
                q.feed(
                    (0.0, 10.0),
                    DESK,
                    (-20.0, 0.0),
                    &right,
                    t + Duration::from_millis(i)
                ),
                None
            );
        }
        // the top edge, measured along x
        let top = [Edge::Top];
        assert_eq!(
            q.feed((480.0, 0.0), DESK, (0.0, -9.0), &top, t),
            Some((Edge::Top, 0.25))
        );
    }

    #[test]
    fn layout_from_settings() {
        let saved: HashMap<String, String> = [
            ("b".to_string(), "right".to_string()),
            ("a".to_string(), "right".to_string()),
            ("c".to_string(), "above".to_string()),
            ("d".to_string(), "nowhere".to_string()),
        ]
        .into();
        assert_eq!(
            layout(&saved),
            vec![(Edge::Right, "a".to_string()), (Edge::Top, "c".to_string())]
        );
    }

    #[test]
    fn hotkey() {
        use ferry_core::keymap::*;
        assert!(is_hotkey(0x29, MOD_LCTRL | MOD_LALT));
        assert!(is_hotkey(0x29, MOD_RCTRL | MOD_RALT | MOD_LSHIFT));
        assert!(!is_hotkey(0x29, MOD_LCTRL));
        assert!(!is_hotkey(0x2A, MOD_LCTRL | MOD_LALT));
    }

    #[derive(Default)]
    struct Seen(Mutex<Vec<String>>);
    impl Status for Seen {
        fn using(&self, _: Option<&str>) {}
        fn controlled(&self, p: Option<&str>) {
            self.0.lock().unwrap().push(format!("controlled {p:?}"));
        }
        fn say(&self, _: &str) {}
    }
    #[derive(Default)]
    struct Posted(Mutex<Vec<Action>>);
    impl Injector for Posted {
        fn size(&self) -> (u32, u32) {
            (10, 10)
        }
        fn act(&self, a: &Action) {
            self.0.lock().unwrap().push(a.clone());
        }
    }

    #[test]
    fn indicator_and_lock_screen() {
        let posted = Arc::new(Posted::default());
        let seen = Arc::new(Seen::default());
        let i = Indicated {
            inner: posted.clone(),
            peer: "Mac".into(),
            status: seen.clone(),
            locked: || true,
        };
        i.act(&Action::Enter { x: 0.0, y: 0.5 });
        i.act(&Action::Key {
            hid_usage: 4,
            down: true,
            modifiers: 0,
        });
        i.act(&Action::Key {
            hid_usage: 4,
            down: false,
            modifiers: 0,
        });
        i.act(&Action::Leave);
        assert_eq!(
            *posted.0.lock().unwrap(),
            vec![Action::Key {
                hid_usage: 4,
                down: false,
                modifiers: 0
            }],
            "locked: only releases"
        );
        assert_eq!(
            *seen.0.lock().unwrap(),
            vec!["controlled Some(\"Mac\")", "controlled None"]
        );
    }
}
