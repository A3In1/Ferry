//! Phone extras on Windows and Linux (the Mac app's Phase 2 and Phase 6 set): the phone's
//! notifications with their buttons, its battery, what it's playing, its Do Not Disturb, and
//! paths in its shared storage. Pure state, kept free of Tauri and the OS so it can be tested.

use std::collections::HashMap;

use ferry_core::proto::{Event, FsEntry, event::Kind, media_command};
use serde::Serialize;

/// Phone notifications kept per phone for the window; older ones drop off.
pub const MAX_NOTIFICATIONS: usize = 50;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ButtonView {
    pub id: String,
    pub title: String,
    /// Takes a typed reply.
    pub reply: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NotificationView {
    pub key: String,
    pub app: String,
    pub title: String,
    pub text: String,
    pub buttons: Vec<ButtonView>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlayingView {
    pub app: String,
    pub title: String,
    pub artist: String,
    pub playing: bool,
}

/// What the window shows about one phone.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PhoneView {
    /// Battery percent and whether it's charging; `None` until the phone says.
    pub battery: Option<u32>,
    pub charging: bool,
    pub playing: Option<PlayingView>,
    /// The phone's Do Not Disturb; `None` until the phone says.
    pub dnd: Option<bool>,
    /// Newest first.
    pub notifications: Vec<NotificationView>,
}

/// What changed, so the app knows what to tell the window and the desktop.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Nothing,
    /// Battery, media, Do Not Disturb: redraw the phone's row.
    Row,
    /// A notification arrived or changed (same key again = update).
    Posted(NotificationView),
    /// The phone removed one (read or dismissed there).
    Removed(String),
    /// Ferry stopped on the phone: everything it said is stale.
    Stopped,
}

#[derive(Default)]
pub struct Phones {
    by_peer: HashMap<String, PhoneView>,
}

impl Phones {
    pub fn view(&self, peer: &str) -> PhoneView {
        self.by_peer.get(peer).cloned().unwrap_or_default()
    }

    /// The phone disconnected or was forgotten.
    pub fn clear(&mut self, peer: &str) {
        self.by_peer.remove(peer);
    }

    /// Takes one event from a phone. `notifications` = the person shows phone notifications here.
    pub fn apply(&mut self, peer: &str, ev: &Event, notifications: bool) -> Change {
        let p = self.by_peer.entry(peer.to_string()).or_default();
        match &ev.kind {
            Some(Kind::Battery(b)) => {
                let (pct, ch) = (Some(b.percent.min(100)), b.charging);
                if p.battery == pct && p.charging == ch {
                    return Change::Nothing;
                }
                p.battery = pct;
                p.charging = ch;
                Change::Row
            }
            Some(Kind::NowPlaying(n)) => {
                let new = n.active.then(|| PlayingView {
                    app: n.app_name.clone(),
                    title: n.title.clone(),
                    artist: n.artist.clone(),
                    playing: n.playing,
                });
                if p.playing == new {
                    return Change::Nothing;
                }
                p.playing = new;
                Change::Row
            }
            Some(Kind::Dnd(d)) => {
                if p.dnd == Some(d.on) {
                    return Change::Nothing;
                }
                p.dnd = Some(d.on);
                Change::Row
            }
            Some(Kind::Notification(n)) if notifications => {
                let view = NotificationView {
                    key: n.key.clone(),
                    app: n.app_name.clone(),
                    title: n.title.clone(),
                    text: n.text.clone(),
                    buttons: n
                        .buttons
                        .iter()
                        .filter(|b| !b.id.is_empty() && !b.title.trim().is_empty())
                        .map(|b| ButtonView {
                            id: b.id.clone(),
                            title: b.title.clone(),
                            reply: b.reply,
                        })
                        .collect(),
                };
                p.notifications.retain(|o| o.key != n.key);
                p.notifications.insert(0, view.clone());
                p.notifications.truncate(MAX_NOTIFICATIONS);
                Change::Posted(view)
            }
            Some(Kind::NotificationRemoved(r)) => {
                let before = p.notifications.len();
                p.notifications.retain(|o| o.key != r.key);
                if before == p.notifications.len() {
                    Change::Nothing
                } else {
                    Change::Removed(r.key.clone())
                }
            }
            Some(Kind::PhoneRunning(r)) if !r.running => {
                *p = PhoneView::default();
                Change::Stopped
            }
            _ => Change::Nothing,
        }
    }

    /// The person dismissed or answered one here: it leaves the list at once.
    pub fn drop_notification(&mut self, peer: &str, key: &str) -> bool {
        let Some(p) = self.by_peer.get_mut(peer) else {
            return false;
        };
        let before = p.notifications.len();
        p.notifications.retain(|o| o.key != key);
        before != p.notifications.len()
    }

    /// The button exists on that notification, and takes a reply or not.
    pub fn button(&self, peer: &str, key: &str, button: &str) -> Option<ButtonView> {
        self.by_peer
            .get(peer)?
            .notifications
            .iter()
            .find(|n| n.key == key)?
            .buttons
            .iter()
            .find(|b| b.id == button)
            .cloned()
    }
}

/// "play_pause" | "next" | "previous" from the window.
pub fn media_cmd(name: &str) -> Option<media_command::Cmd> {
    match name {
        "play_pause" => Some(media_command::Cmd::PlayPause),
        "next" => Some(media_command::Cmd::Next),
        "previous" => Some(media_command::Cmd::Previous),
        _ => None,
    }
}

/// The battery as the device row shows it: "82%", "82%, charging".
pub fn battery_text(v: &PhoneView) -> Option<String> {
    let pct = v.battery?;
    Some(if v.charging {
        format!("{pct}%, charging")
    } else {
        format!("{pct}%")
    })
}

/// The desktop notification's buttons: the phone's own (reply ones open Ferry, since desktop
/// notifications here can't take text), then Dismiss, which dismisses it on the phone too.
/// Action ids: `b:<button id>`, `r:<button id>`, `dismiss`.
pub fn desktop_actions(n: &NotificationView) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = n
        .buttons
        .iter()
        .take(2)
        .map(|b| {
            if b.reply {
                (
                    format!("r:{}", b.id),
                    format!("{}…", b.title.trim_end_matches('…')),
                )
            } else {
                (format!("b:{}", b.id), b.title.clone())
            }
        })
        .collect();
    out.push(("dismiss".into(), "Dismiss".into()));
    out
}

/// What a press on a desktop notification means.
#[derive(Debug, PartialEq)]
pub enum Pressed {
    Button(String),
    /// Open Ferry with the reply box for this button.
    Reply(String),
    Dismiss,
    /// The body: open Ferry.
    Open,
    Nothing,
}

pub fn pressed(action: &str) -> Pressed {
    if let Some(id) = action.strip_prefix("b:") {
        Pressed::Button(id.into())
    } else if let Some(id) = action.strip_prefix("r:") {
        Pressed::Reply(id.into())
    } else if action == "dismiss" {
        Pressed::Dismiss
    } else if action == "default" {
        Pressed::Open
    } else {
        Pressed::Nothing
    }
}

// --- phone files (Phase 6): paths relative to the phone's shared storage root, "/"-separated ---

/// A path in canonical form, or `None` if it has "." or ".." (the same rule as the Mac's).
pub fn normalized_phone_path(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts
        .iter()
        .any(|p| *p == "." || *p == ".." || p.contains('\0'))
    {
        return None;
    }
    Some(parts.join("/"))
}

/// `name` inside folder `dir`, or `None` if `name` isn't a plain file name.
pub fn phone_path(dir: &str, name: &str) -> Option<String> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return None;
    }
    let dir = normalized_phone_path(dir)?;
    Some(if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    })
}

/// The folder above `path`; the root is its own parent.
pub fn parent_phone_path(path: &str) -> String {
    let p = normalized_phone_path(path).unwrap_or_default();
    match p.rsplit_once('/') {
        Some((up, _)) => up.to_string(),
        None => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Crumb {
    pub name: String,
    pub path: String,
}

/// Path bar segments below the root: "DCIM/Camera" → DCIM (DCIM), Camera (DCIM/Camera).
pub fn breadcrumbs(path: &str) -> Vec<Crumb> {
    let mut at = String::new();
    normalized_phone_path(path)
        .unwrap_or_default()
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            if !at.is_empty() {
                at.push('/');
            }
            at.push_str(s);
            Crumb {
                name: s.into(),
                path: at.clone(),
            }
        })
        .collect()
}

/// Natural order, ignoring case: "img2" before "img10".
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = a.peek().copied().filter(char::is_ascii_digit) {
                    na.push(c);
                    a.next();
                }
                let mut nb = String::new();
                while let Some(c) = b.peek().copied().filter(char::is_ascii_digit) {
                    nb.push(c);
                    b.next();
                }
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let o = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(x), Some(y)) => {
                let o = x.to_lowercase().cmp(y.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                a.next();
                b.next();
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EntryView {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub modified_ms: i64,
}

/// The phone's listing as the window shows it: folders first, then natural name order.
/// Entries with names that aren't plain file names are left out.
pub fn listing(entries: &[FsEntry]) -> Vec<EntryView> {
    let mut v: Vec<EntryView> = entries
        .iter()
        .filter(|e| phone_path("", &e.name).is_some())
        .map(|e| EntryView {
            name: e.name.clone(),
            dir: e.dir,
            size: e.size,
            modified_ms: e.modified_ms,
        })
        .collect();
    v.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| natural_cmp(&a.name, &b.name))
    });
    v
}

/// The phone's wording for a refused listing ("Not allowed: DCIM"), as a sentence for the window.
pub fn folder_error(error: &str) -> String {
    if error.is_empty() {
        return String::new();
    }
    if error.starts_with("Not allowed") {
        return "Ferry can't open this folder.".into();
    }
    if error.starts_with("Not a folder") {
        return "This isn't a folder.".into();
    }
    if error.starts_with("Can't read") {
        return "Ferry on the phone can't read this folder.".into();
    }
    let mut s: String = error.chars().take(1).flat_map(char::to_uppercase).collect();
    s.push_str(&error.chars().skip(1).collect::<String>());
    if !s.ends_with('.') {
        s.push('.');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferry_core::proto::{
        Battery, Dnd, NotifButton, Notification, NotificationRemoved, NowPlaying, PhoneRunning,
    };

    fn ev(kind: Kind) -> Event {
        Event { kind: Some(kind) }
    }

    fn notif(key: &str, buttons: Vec<NotifButton>) -> Event {
        ev(Kind::Notification(Notification {
            key: key.into(),
            app_name: "Chat".into(),
            package: "com.chat".into(),
            title: "Sam".into(),
            text: "Lunch?".into(),
            buttons,
        }))
    }

    #[test]
    fn battery_media_and_dnd() {
        let mut p = Phones::default();
        let b = ev(Kind::Battery(Battery {
            percent: 82,
            charging: true,
        }));
        assert_eq!(p.apply("a", &b, true), Change::Row);
        assert_eq!(p.apply("a", &b, true), Change::Nothing);
        assert_eq!(battery_text(&p.view("a")).as_deref(), Some("82%, charging"));
        // a phone can't claim more than 100%
        p.apply(
            "a",
            &ev(Kind::Battery(Battery {
                percent: 250,
                charging: false,
            })),
            true,
        );
        assert_eq!(battery_text(&p.view("a")).as_deref(), Some("100%"));
        assert_eq!(battery_text(&p.view("other")), None);

        let playing = ev(Kind::NowPlaying(NowPlaying {
            active: true,
            app_name: "Music".into(),
            title: "Song".into(),
            artist: "Band".into(),
            playing: true,
        }));
        assert_eq!(p.apply("a", &playing, true), Change::Row);
        assert_eq!(p.view("a").playing.unwrap().title, "Song");
        let stopped = ev(Kind::NowPlaying(NowPlaying::default()));
        assert_eq!(p.apply("a", &stopped, true), Change::Row);
        assert!(p.view("a").playing.is_none());

        assert_eq!(p.view("a").dnd, None);
        assert_eq!(
            p.apply("a", &ev(Kind::Dnd(Dnd { on: true })), true),
            Change::Row
        );
        assert_eq!(p.view("a").dnd, Some(true));
        assert_eq!(
            p.apply("a", &ev(Kind::Dnd(Dnd { on: true })), true),
            Change::Nothing
        );
    }

    #[test]
    fn notifications_update_by_key_and_drop_off() {
        let mut p = Phones::default();
        let reply = NotifButton {
            id: "r".into(),
            title: "Reply".into(),
            reply: true,
        };
        let read = NotifButton {
            id: "m".into(),
            title: "Mark as read".into(),
            reply: false,
        };
        let blank = NotifButton {
            id: "".into(),
            title: "x".into(),
            reply: false,
        };
        let Change::Posted(v) = p.apply("a", &notif("k1", vec![reply, read, blank]), true) else {
            panic!("not posted")
        };
        assert_eq!(v.buttons.len(), 2, "a button without an id is left out");
        p.apply("a", &notif("k2", vec![]), true);
        p.apply("a", &notif("k1", vec![]), true); // update moves it to the top
        let keys: Vec<_> = p
            .view("a")
            .notifications
            .iter()
            .map(|n| n.key.clone())
            .collect();
        assert_eq!(keys, ["k1", "k2"]);
        assert!(
            p.button("a", "k1", "r").is_none(),
            "updated without buttons"
        );
        p.apply(
            "a",
            &notif(
                "k2",
                vec![NotifButton {
                    id: "r".into(),
                    title: "Reply".into(),
                    reply: true,
                }],
            ),
            true,
        );
        assert!(p.button("a", "k2", "r").unwrap().reply);
        assert!(p.button("a", "k2", "nope").is_none());
        assert!(p.button("b", "k2", "r").is_none());

        let gone = ev(Kind::NotificationRemoved(NotificationRemoved {
            key: "k2".into(),
        }));
        assert_eq!(p.apply("a", &gone, true), Change::Removed("k2".into()));
        assert_eq!(p.apply("a", &gone, true), Change::Nothing);
        assert!(p.drop_notification("a", "k1"));
        assert!(!p.drop_notification("a", "k1"));

        for i in 0..(MAX_NOTIFICATIONS + 10) {
            p.apply("a", &notif(&format!("n{i}"), vec![]), true);
        }
        assert_eq!(p.view("a").notifications.len(), MAX_NOTIFICATIONS);
        assert_eq!(
            p.view("a").notifications[0].key,
            format!("n{}", MAX_NOTIFICATIONS + 9)
        );
    }

    #[test]
    fn notifications_off_keeps_none_and_a_stop_clears() {
        let mut p = Phones::default();
        assert_eq!(p.apply("a", &notif("k", vec![]), false), Change::Nothing);
        assert!(p.view("a").notifications.is_empty());
        p.apply("a", &notif("k", vec![]), true);
        p.apply("a", &ev(Kind::Dnd(Dnd { on: true })), true);
        let stop = ev(Kind::PhoneRunning(PhoneRunning { running: false }));
        assert_eq!(p.apply("a", &stop, true), Change::Stopped);
        assert_eq!(p.view("a"), PhoneView::default());
        p.apply("a", &notif("k", vec![]), true);
        p.clear("a");
        assert_eq!(p.view("a"), PhoneView::default());
    }

    #[test]
    fn desktop_buttons() {
        let n = NotificationView {
            key: "k".into(),
            app: "Chat".into(),
            title: "Sam".into(),
            text: "Hi".into(),
            buttons: vec![
                ButtonView {
                    id: "r".into(),
                    title: "Reply".into(),
                    reply: true,
                },
                ButtonView {
                    id: "m".into(),
                    title: "Mark as read".into(),
                    reply: false,
                },
                ButtonView {
                    id: "x".into(),
                    title: "Mute".into(),
                    reply: false,
                },
            ],
        };
        let a = desktop_actions(&n);
        assert_eq!(
            a,
            [
                ("r:r".to_string(), "Reply…".to_string()),
                ("b:m".to_string(), "Mark as read".to_string()),
                ("dismiss".to_string(), "Dismiss".to_string()),
            ]
        );
        assert_eq!(pressed("b:m"), Pressed::Button("m".into()));
        assert_eq!(pressed("r:r"), Pressed::Reply("r".into()));
        assert_eq!(pressed("dismiss"), Pressed::Dismiss);
        assert_eq!(pressed("default"), Pressed::Open);
        assert_eq!(pressed("__closed"), Pressed::Nothing);
    }

    #[test]
    fn media_names() {
        assert_eq!(media_cmd("next"), Some(media_command::Cmd::Next));
        assert_eq!(media_cmd("previous"), Some(media_command::Cmd::Previous));
        assert_eq!(media_cmd("play_pause"), Some(media_command::Cmd::PlayPause));
        assert_eq!(media_cmd("rm -rf"), None);
    }

    #[test]
    fn phone_paths() {
        assert_eq!(
            normalized_phone_path("/DCIM//Camera/").as_deref(),
            Some("DCIM/Camera")
        );
        assert_eq!(normalized_phone_path("").as_deref(), Some(""));
        assert_eq!(normalized_phone_path("DCIM/../Android"), None);
        assert_eq!(normalized_phone_path("./x"), None);
        assert_eq!(normalized_phone_path("a\0b"), None);
        assert_eq!(phone_path("", "a.jpg").as_deref(), Some("a.jpg"));
        assert_eq!(phone_path("DCIM", "a.jpg").as_deref(), Some("DCIM/a.jpg"));
        assert_eq!(phone_path("DCIM", ".."), None);
        assert_eq!(phone_path("DCIM", "a/b"), None);
        assert_eq!(phone_path("DCIM", ""), None);
        assert_eq!(phone_path("../x", "a"), None);
        assert_eq!(parent_phone_path("DCIM/Camera"), "DCIM");
        assert_eq!(parent_phone_path("DCIM"), "");
        assert_eq!(parent_phone_path(""), "");
        assert_eq!(
            breadcrumbs("DCIM/Camera"),
            [
                Crumb {
                    name: "DCIM".into(),
                    path: "DCIM".into()
                },
                Crumb {
                    name: "Camera".into(),
                    path: "DCIM/Camera".into()
                },
            ]
        );
        assert!(breadcrumbs("").is_empty());
    }

    #[test]
    fn listing_order_and_errors() {
        let e = |name: &str, dir: bool| FsEntry {
            name: name.into(),
            dir,
            size: 1,
            modified_ms: 0,
        };
        let v = listing(&[
            e("img10.jpg", false),
            e("img2.jpg", false),
            e("Music", true),
            e("..", true),
            e("a/b", false),
            e("alarms", true),
            e("IMG3.jpg", false),
        ]);
        let names: Vec<_> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["alarms", "Music", "img2.jpg", "IMG3.jpg", "img10.jpg"]
        );
        assert_eq!(
            folder_error("Not allowed: DCIM"),
            "Ferry can't open this folder."
        );
        assert_eq!(
            folder_error("turn on Files in Ferry on the phone"),
            "Turn on Files in Ferry on the phone."
        );
        assert_eq!(folder_error(""), "");
    }
}
