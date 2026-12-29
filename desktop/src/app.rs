//! The Tauri side: starts the node, answers the window's commands, keeps the tray menu.

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ferry_core::file::FileEvent;
use ferry_core::node::{LocalLink, Node, NodeConfig, Notice};
use ferry_core::proto::{
    CallCommand, CaptureRequest, Dnd, Event, FsGet, FsListRequest, HotspotRequest, Link,
    MediaCommand, NotificationAction, PhoneLinkState, PhotoGet, PhotoListRequest, Ring,
    SmsMarkRead, SmsMessagesRequest, SmsSend, SmsThreadsRequest, UnlockRequest, call, call_command,
    capture_request, event::Kind,
};
use serde::Serialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::oneshot;

use crate::clip::Clip;
use crate::logic::{self, Settings, Transfers};
use crate::phone::{self, Phones};
use crate::updates::{self, UpdateInfo};

/// Everything the commands share.
pub struct App {
    handle: AppHandle,
    node: OnceLock<Arc<Node>>,
    data_dir: PathBuf,
    settings: Mutex<Settings>,
    transfers: Mutex<Transfers>,
    prompts: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
    next_prompt: AtomicU64,
    clip: Arc<Clip>,
    /// Status line for the window ("" when running).
    status: Mutex<String>,
    /// Phones told about Phone Link during their current session (P8.4).
    phone_link_told: Mutex<BTreeSet<String>>,
    /// P9: capture and injection, or why this session has none.
    control: OnceLock<Result<crate::control::Platform, String>>,
    /// P9: sessions in which another computer uses this one's mouse and keyboard.
    serving: Arc<crate::control::Serving>,
    /// P10: remote-phone sessions by phone.
    remotes: tokio::sync::Mutex<HashMap<String, ferry_core::remote::RemotePhone>>,
    /// P11: phone cameras shown here, by phone.
    cameras: tokio::sync::Mutex<HashMap<String, ferry_core::camera::CameraSession>>,
    /// The newer version a check found, shown in the tray as "Update to Ferry x.y.z…".
    update: Mutex<Option<UpdateInfo>>,
    /// Phone extras: what each phone last said (battery, media, notifications, Do Not Disturb).
    phones: Mutex<Phones>,
    /// Do Not Disturb sync without echoes.
    dnd: Mutex<crate::dnd::Follow>,
    /// Desktop notifications showing a phone's notification, by (phone, key): the id to close
    /// it with when the phone removes it (Linux).
    shown: Mutex<HashMap<(String, String), u32>>,
    /// Phones whose sound plays here, with the window that plays it.
    sounds: tokio::sync::Mutex<HashMap<String, (String, ferry_core::audio::AudioSession)>>,
    /// The OS key store, decided once at start (None: the core's own files, and no hotspot
    /// passwords are kept).
    keys: OnceLock<Option<Arc<dyn ferry_core::keystore::KeyStore>>>,
    /// Instant hotspot: what each phone shared (from the key store), when to ask and join, the
    /// phone picked by the person, and a join in progress.
    hotspots: Mutex<HashMap<String, crate::hotspot::Details>>,
    hotspot_watch: Mutex<ferry_core::hotspot::Watch>,
    hotspot_peer: Mutex<Option<String>>,
    hotspot_busy: Arc<std::sync::atomic::AtomicBool>,
    started: std::time::Instant,
    /// Photos and scans asked of a phone and not here yet.
    captures: Mutex<Vec<logic::Capture>>,
    /// Who each transfer now arriving comes from.
    senders: Mutex<HashMap<[u8; 16], String>>,
    /// Unlocking with the phone (spec 12): the enrolled phone, its rules, and the lock screen
    /// waiting for the phone's answer to a challenge.
    unlock_phone: Mutex<Option<crate::unlock::Enrolled>>,
    unlock_gate: Mutex<Option<ferry_core::unlock::Gate>>,
    unlock_clock: crate::unlock::Clock,
    /// When Ferry last unlocked the screen (unlock clock), to tell its unlocks from password ones.
    unlock_ours: Mutex<Option<u64>>,
    #[allow(clippy::type_complexity)]
    unlock_wait: Mutex<Option<(Vec<u8>, oneshot::Sender<(bool, Vec<u8>, String)>)>>,
}

/// P9: what the window and tray show about cursor and keyboard sharing.
struct ControlStatus(AppHandle);

impl crate::control::Status for ControlStatus {
    fn using(&self, peer: Option<&str>) {
        let _ = self.0.emit("control-using", peer);
    }
    fn controlled(&self, peer: Option<&str>) {
        let _ = self.0.emit("control-controlled", peer);
        if let Some(t) = self.0.tray_by_id("ferry") {
            let tip = match peer {
                Some(_) => {
                    "Ferry: another computer is using this mouse and keyboard (Ctrl+Alt+Esc stops it)"
                }
                None => "Ferry",
            };
            let _ = t.set_tooltip(Some(tip));
        }
    }
    fn say(&self, text: &str) {
        let _ = self.0.emit("notice", text);
    }
}

/// A question for the window: pairing codes to compare, or leaving Wi-Fi for a direct link.
#[derive(Clone, Serialize)]
struct Prompt {
    id: u64,
    title: String,
    text: String,
    yes: String,
    no: String,
}

#[derive(Serialize)]
pub struct PeerView {
    id: String,
    name: String,
    connected: bool,
    platform: String,
    /// Texts and phone notifications come from Android phones.
    phone: bool,
    /// P8.4, Windows and Android phones only: Phone Link shows this phone's notifications,
    /// texts and calls here.
    phone_link: Option<bool>,
    /// P9: a computer, so it can sit beside this one and share the mouse and keyboard.
    computer: bool,
    /// Where it sits: "left", "right", "above", "below" or "".
    side: String,
    /// It may use this computer's mouse and keyboard.
    remote_input: bool,
    /// A phone that may run the commands saved here.
    run_commands: bool,
    /// Instant hotspot: this phone shared its hotspot with this computer.
    hotspot: bool,
}

#[derive(Clone, Serialize)]
pub struct Ticket {
    ticket: String,
    /// The QR code as an SVG document.
    svg: String,
}

#[derive(Serialize)]
pub struct PairingDeviceView {
    id: String,
    name: String,
    addrs: Vec<String>,
}

type CmdResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl App {
    fn node(&self) -> CmdResult<Arc<Node>> {
        self.node
            .get()
            .cloned()
            .ok_or_else(|| "Ferry is still starting. Try again in a moment.".to_string())
    }

    fn settings_path(&self) -> PathBuf {
        self.data_dir.join("settings.json")
    }

    fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    /// Asks the window and waits for the answer (no answer in 2 minutes = no).
    async fn ask(&self, title: String, text: String, yes: &str, no: &str) -> bool {
        let id = self.next_prompt.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.prompts.lock().unwrap().insert(id, tx);
        let p = Prompt {
            id,
            title,
            text,
            yes: yes.into(),
            no: no.into(),
        };
        show_window(&self.handle);
        let _ = self.handle.emit("prompt", p);
        let r = tokio::time::timeout(Duration::from_secs(120), rx).await;
        self.prompts.lock().unwrap().remove(&id);
        matches!(r, Ok(Ok(true)))
    }

    fn notify(&self, summary: &str, body: &str) {
        let r = notify_rust::Notification::new()
            .appname("Ferry")
            .summary(summary)
            .body(&logic::notification_body(body))
            .show();
        if let Err(e) = r {
            tracing::debug!("notification: {e}");
        }
    }

    /// A code's notification: Copy on Linux (desktop notifications with actions); elsewhere the
    /// window shows the code with its Copy button.
    fn notify_code(&self, summary: String, body: String, code: String) {
        #[cfg(target_os = "linux")]
        {
            let clip = self.clip.clone();
            std::thread::spawn(move || {
                let shown = notify_rust::Notification::new()
                    .appname("Ferry")
                    .summary(&summary)
                    .body(&logic::notification_body(&body))
                    .action("copy", "Copy")
                    .timeout(notify_rust::Timeout::Milliseconds(
                        logic::SENSITIVE_EXPIRY_S * 1000,
                    ))
                    .show();
                match shown {
                    Ok(h) => h.wait_for_action(|a| {
                        if a == "copy" {
                            clip.set_item(&code, true, logic::SENSITIVE_EXPIRY_S);
                        }
                    }),
                    Err(e) => tracing::debug!("notification: {e}"),
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = code;
            self.notify(&summary, &format!("{body}. Copy it in Ferry."));
        }
    }

    /// P8.4 on Windows: when an Android phone connects, ask once whether Phone Link handles it,
    /// then tell the phone the answer on every connection.
    async fn phone_link_check(self: &Arc<Self>, peer: String, name: String) {
        let installed = std::env::var_os("LOCALAPPDATA")
            .is_some_and(|d| logic::phone_link_installed(std::path::Path::new(&d)));
        let answered = self.settings().phone_link.get(&peer).copied();
        let linked = match logic::phone_link_step(installed, answered) {
            logic::PhoneLinkStep::Nothing => return,
            logic::PhoneLinkStep::Tell(l) => l,
            logic::PhoneLinkStep::Ask => {
                let yes = self
                    .ask(
                        format!("Do you use Phone Link with {name}?"),
                        format!(
                            "If you do, Phone Link shows {name}'s notifications, texts and calls here, \
                             and Ferry stops sending them. Files, the clipboard and links stay with Ferry. \
                             You can change this in the device's settings."
                        ),
                        "Yes, I use Phone Link",
                        "No",
                    )
                    .await;
                let mut s = self.settings();
                s.phone_link.insert(peer.clone(), yes);
                if let Err(e) = s.save(&self.settings_path()) {
                    tracing::warn!("settings: {e:#}");
                }
                *self.settings.lock().unwrap() = s;
                yes
            }
        };
        self.tell_phone_link(&peer, linked).await;
    }

    async fn tell_phone_link(&self, peer: &str, linked: bool) {
        let Ok(node) = self.node() else { return };
        let ev = Event {
            kind: Some(Kind::PhoneLink(PhoneLinkState { linked })),
        };
        if let Err(e) = node.send_event(peer, &ev).await {
            tracing::debug!("phone link state: {e:#}");
        }
    }

    fn file_event(&self, e: FileEvent) {
        match &e {
            FileEvent::Offered {
                transfer_id, peer, ..
            } => {
                let mut senders = self.senders.lock().unwrap();
                if senders.len() > 200 {
                    senders.clear(); // only photos asked for are looked up, minutes later at most
                }
                senders.insert(*transfer_id, peer.clone());
            }
            FileEvent::Saved {
                transfer_id, path, ..
            } => {
                let from = self.senders.lock().unwrap().get(transfer_id).cloned();
                if let Some(from) = from {
                    self.capture_arrived(&from, path);
                }
            }
            _ => {}
        }
        if self.transfers.lock().unwrap().apply(&e) {
            let _ = self
                .handle
                .emit("transfers", self.transfers.lock().unwrap().rows());
        }
    }

    /// Photos and scans: a received file that is a photo or scan asked for opens in its app.
    fn capture_arrived(&self, from: &str, path: &std::path::Path) {
        let Some(saved) = path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        if !logic::take_capture(&mut self.captures.lock().unwrap(), from, saved) {
            return;
        }
        self.notify(saved, "It's in your downloads folder. Ferry opened it.");
        if let Err(e) = self
            .handle
            .opener()
            .open_path(path.to_string_lossy(), None::<&str>)
        {
            tracing::debug!("open capture: {e}");
        }
    }

    /// Events from paired devices.
    fn event(self: &Arc<Self>, peer: String, ev: Event) {
        let s = self.settings();
        if matches!(
            ev.kind,
            Some(
                Kind::Battery(_)
                    | Kind::NowPlaying(_)
                    | Kind::Dnd(_)
                    | Kind::Notification(_)
                    | Kind::NotificationRemoved(_)
                    | Kind::PhoneRunning(_)
            )
        ) {
            return self.phone_event(peer, &ev, &s);
        }
        match ev.kind {
            Some(Kind::HotspotDetails(h)) => self.hotspot_details(peer, h.ssid, h.password),
            Some(Kind::UnlockEnroll(e)) => self.unlock_enroll(peer, e.public_key),
            Some(Kind::UnlockAnswer(a)) => {
                let phone = self
                    .unlock_phone
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|e| e.phone.clone());
                if phone.as_deref() == Some(peer.as_str()) {
                    let mut w = self.unlock_wait.lock().unwrap();
                    if w.as_ref().is_some_and(|(c, _)| *c == a.challenge)
                        && let Some((_, tx)) = w.take()
                    {
                        let _ = tx.send((a.ok, a.signature, a.detail));
                    }
                }
            }
            Some(Kind::PhotoList(l)) => {
                let l = ferry_core::photos::clean_list(l);
                let photos: Vec<_> = l.photos.iter().map(logic::photo_view).collect();
                let _ = self.handle.emit(
                    "photo-list",
                    serde_json::json!({ "peer": peer, "photos": photos, "note": l.note }),
                );
            }
            Some(Kind::CaptureResult(r)) if !r.ok => {
                let asked = {
                    let mut c = self.captures.lock().unwrap();
                    let before = c.len();
                    c.retain(|c| c.id != r.id || c.peer != peer);
                    before != c.len()
                };
                if asked {
                    let detail = if r.detail.is_empty() {
                        "The phone didn't send it.".to_string()
                    } else {
                        r.detail.chars().take(200).collect()
                    };
                    self.notify("No photo from the phone", &detail);
                }
            }
            Some(Kind::Clipboard(c)) if s.clipboard_sync => self.clip.set(&c.text),
            Some(Kind::ClipboardItem(c)) if s.clipboard_sync => {
                if let Some(text) = logic::item_text(&c) {
                    self.clip.set_item(&text, c.sensitive, c.expire_s);
                }
            }
            // P8.2: shown with Copy; the code is never logged or stored
            Some(Kind::Code(c)) if s.phone_notifications => {
                let (summary, body) = logic::code_notification(&c.code, &c.sender);
                self.notify_code(summary, body, c.code.clone());
                let _ = self.handle.emit(
                    "code",
                    serde_json::json!({ "peer": peer, "code": c.code, "sender": c.sender,
                                        "expire_s": c.expire_s.max(1) }),
                );
            }
            // P8.1: the call window (Windows without Phone Link, and Linux until hands-free audio)
            Some(Kind::Call(c)) if s.phone_notifications => {
                let who = logic::caller(&c.name, &c.number);
                let ringing = c.state == call::State::Ringing as i32;
                let state = match call::State::try_from(c.state) {
                    Ok(call::State::Ringing) => "ringing",
                    Ok(call::State::Active) => "active",
                    _ => "idle",
                };
                if ringing {
                    self.notify(&format!("{who} is calling"), "Answer or decline in Ferry.");
                    show_window(&self.handle);
                }
                let _ = self.handle.emit(
                    "call",
                    serde_json::json!({ "peer": peer, "state": state, "who": who, "number": c.number }),
                );
            }
            // asked first: a paired device mustn't open pages here while nobody is looking
            Some(Kind::Link(l)) if s.open_links && logic::safe_to_open(&l.url) => {
                let who = (self.node().ok())
                    .and_then(|n| n.peers().into_iter().find(|p| p.id == peer))
                    .map(|p| p.name)
                    .unwrap_or_else(|| "Your phone".into());
                let app = self.clone();
                tauri::async_runtime::spawn(async move {
                    let title = format!("Open a link from {who}?");
                    if app.ask(title, l.url.clone(), "Open", "Not now").await
                        && let Err(e) = app.handle.opener().open_url(&l.url, None::<&str>)
                    {
                        tracing::warn!("open link: {e}");
                    }
                });
            }
            // the phone as a remote: only an allowed phone, only commands saved here
            Some(Kind::CommandListRequest(_)) => {
                let list = logic::command_list(&s, &peer);
                let app = self.clone();
                tauri::async_runtime::spawn(async move {
                    if let Ok(node) = app.node() {
                        let ev = Event {
                            kind: Some(Kind::CommandList(list)),
                        };
                        let _ = node.send_event(&peer, &ev).await;
                    }
                });
            }
            Some(Kind::RunCommand(r)) => {
                let cmd = logic::command_to_run(&s, &peer, &r.id).cloned();
                let app = self.clone();
                tauri::async_runtime::spawn(async move { app.run_command(peer, r.id, cmd).await });
            }
            Some(Kind::SmsThreads(t)) => {
                let threads: Vec<_> = t.threads.iter().map(logic::thread_view).collect();
                let _ = self.handle.emit(
                    "sms-threads",
                    serde_json::json!({ "peer": peer, "threads": threads }),
                );
            }
            Some(Kind::SmsMessages(m)) => {
                let texts: Vec<_> = m.messages.iter().map(logic::text_view).collect();
                let _ = self.handle.emit(
                    "sms-messages",
                    serde_json::json!({ "peer": peer, "thread": m.thread_id, "texts": texts }),
                );
            }
            Some(Kind::SmsNew(m)) => {
                if s.phone_notifications && !m.outgoing {
                    let who = if m.name.is_empty() {
                        m.address.clone()
                    } else {
                        m.name.clone()
                    };
                    self.notify(&who, &m.body);
                }
                let _ = self.handle.emit(
                    "sms-new",
                    serde_json::json!({ "peer": peer, "thread": m.thread_id }),
                );
            }
            Some(Kind::SmsRead(r)) => {
                let _ = self.handle.emit(
                    "sms-read",
                    serde_json::json!({ "peer": peer, "thread": r.thread_id }),
                );
            }
            Some(Kind::FsList(l)) => {
                let Some(path) = phone::normalized_phone_path(&l.path) else {
                    return;
                };
                let _ = self.handle.emit(
                    "fs-list",
                    serde_json::json!({
                        "peer": peer,
                        "path": path,
                        "crumbs": phone::breadcrumbs(&path),
                        "entries": phone::listing(&l.entries),
                        "error": phone::folder_error(&l.error),
                    }),
                );
            }
            other => {
                // the kind only: texts, codes and the clipboard are never logged
                tracing::debug!(peer = %&peer[..peer.len().min(10)], "event not shown here: {}", logic::kind_name(&other))
            }
        }
    }

    /// Phone extras: battery, media, Do Not Disturb and notifications.
    fn phone_event(self: &Arc<Self>, peer: String, ev: &Event, s: &Settings) {
        if let Some(Kind::Dnd(d)) = &ev.kind
            && s.dnd_sync
        {
            let follow = self.dnd.lock().unwrap().phone_changed(d.on);
            if let Some(on) = follow {
                tauri::async_runtime::spawn_blocking(move || {
                    if let Err(e) = crate::dnd::set(on) {
                        tracing::info!("Do Not Disturb: {e}");
                    }
                });
            }
        }
        let change = self
            .phones
            .lock()
            .unwrap()
            .apply(&peer, ev, s.phone_notifications);
        match change {
            phone::Change::Nothing => return,
            phone::Change::Posted(n) => self.show_phone_notification(&peer, n),
            phone::Change::Removed(key) => self.close_desktop_notification(&peer, &key),
            phone::Change::Stopped => {
                let keys: Vec<_> = (self.shown.lock().unwrap().keys())
                    .filter(|(p, _)| *p == peer)
                    .map(|(_, k)| k.clone())
                    .collect();
                for k in keys {
                    self.close_desktop_notification(&peer, &k);
                }
            }
            phone::Change::Row => {}
        }
        let _ = self.handle.emit("phone", &peer);
    }

    /// A phone notification on this desktop, with the phone's buttons and Dismiss. Replies need
    /// the window (desktop notifications here can't take text).
    fn show_phone_notification(self: &Arc<Self>, peer: &str, n: phone::NotificationView) {
        let Some((summary, body)) = logic::notification_text(&n.app, &n.title, &n.text) else {
            return;
        };
        // an update replaces the one showing
        self.close_desktop_notification(peer, &n.key);
        let mut note = notify_rust::Notification::new();
        note.appname("Ferry")
            .summary(&summary)
            .body(&logic::notification_body(&body));
        for (id, label) in phone::desktop_actions(&n) {
            note.action(&id, &label);
        }
        let shown = match note.show() {
            Ok(h) => h,
            Err(e) => return tracing::debug!("notification: {e}"),
        };
        #[cfg(target_os = "linux")]
        self.shown
            .lock()
            .unwrap()
            .insert((peer.to_string(), n.key.clone()), shown.id());
        let (app, peer, key) = (self.clone(), peer.to_string(), n.key.clone());
        std::thread::spawn(move || {
            let r = shown.wait_for_response(|r: &notify_rust::NotificationResponse| {
                use notify_rust::{CloseReason, NotificationResponse as R};
                let pressed = match r {
                    R::Action(a) => phone::pressed(a),
                    R::Default => phone::Pressed::Open,
                    // closed by the person (not timed out, not closed by Ferry): dismiss on the phone too
                    R::Closed(CloseReason::Dismissed) => phone::Pressed::Dismiss,
                    _ => phone::Pressed::Nothing,
                };
                let (app, peer, key) = (app.clone(), peer.clone(), key.clone());
                tauri::async_runtime::spawn(async move {
                    app.notification_pressed(&peer, &key, pressed).await;
                });
            });
            if let Err(e) = r {
                tracing::debug!("notification: {e}");
            }
        });
    }

    async fn notification_pressed(&self, peer: &str, key: &str, pressed: phone::Pressed) {
        self.shown
            .lock()
            .unwrap()
            .remove(&(peer.to_string(), key.to_string()));
        let action = match pressed {
            phone::Pressed::Nothing => return,
            phone::Pressed::Open => return show_window(&self.handle),
            phone::Pressed::Reply(button) => {
                show_window(&self.handle);
                let _ = self.handle.emit(
                    "notification-reply",
                    serde_json::json!({ "peer": peer, "key": key, "button": button }),
                );
                return;
            }
            phone::Pressed::Dismiss => NotificationAction {
                key: key.into(),
                button_id: String::new(),
                reply_text: String::new(),
                dismiss: true,
            },
            phone::Pressed::Button(button) => NotificationAction {
                key: key.into(),
                button_id: button,
                reply_text: String::new(),
                dismiss: false,
            },
        };
        if self.phones.lock().unwrap().drop_notification(peer, key) {
            let _ = self.handle.emit("phone", peer);
        }
        let Ok(node) = self.node() else { return };
        let ev = Event {
            kind: Some(Kind::NotificationAction(action)),
        };
        if let Err(e) = node.send_event(peer, &ev).await {
            tracing::info!("notification action: {e:#}");
            let _ = self.handle.emit(
                "notice",
                format!("The phone didn't get that: {}", logic::reach_error(&e)),
            );
        }
    }

    /// Takes a phone notification off this desktop (the phone removed it, or it was updated).
    fn close_desktop_notification(&self, peer: &str, key: &str) {
        let id = self
            .shown
            .lock()
            .unwrap()
            .remove(&(peer.to_string(), key.to_string()));
        #[cfg(target_os = "linux")]
        if let Some(id) = id {
            std::thread::spawn(move || {
                let r = zbus::blocking::Connection::session().and_then(|c| {
                    c.call_method(
                        Some("org.freedesktop.Notifications"),
                        "/org/freedesktop/Notifications",
                        Some("org.freedesktop.Notifications"),
                        "CloseNotification",
                        &(id,),
                    )
                    .map(|_| ())
                });
                if let Err(e) = r {
                    tracing::debug!("close notification: {e}");
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = id;
    }

    /// Sends `ev` to the connected phones (Android: the ones with these extras).
    async fn to_phones(&self, ev: &Event) {
        let Ok(node) = self.node() else { return };
        for p in node.peers() {
            let android = node
                .peer_session(&p.id)
                .map(|s| s.platform == "android")
                .unwrap_or(false);
            if android && let Err(e) = node.send_event(&p.id, ev).await {
                tracing::debug!("event to {}: {e:#}", p.name);
            }
        }
    }

    /// Runs a saved command for a phone (already checked: allowed phone, saved command) and
    /// tells the phone how it went. A notification says which phone ran what.
    async fn run_command(
        self: &Arc<Self>,
        peer: String,
        id: String,
        cmd: Option<logic::SavedCommand>,
    ) {
        let (ok, detail) = match &cmd {
            None => (false, "Not allowed on the computer".to_string()),
            Some(c) => {
                let mut p = if cfg!(windows) {
                    let mut p = tokio::process::Command::new("cmd");
                    p.arg("/C").arg(&c.command);
                    p
                } else {
                    let mut p = tokio::process::Command::new("sh");
                    p.arg("-c").arg(&c.command);
                    p
                };
                p.stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                match p.status().await {
                    Ok(st) if st.success() => (true, String::new()),
                    Ok(st) => (false, format!("It ended with {st}")),
                    Err(e) => (false, format!("It couldn't start: {e}")),
                }
            }
        };
        if let Some(c) = &cmd {
            let who = self
                .node()
                .ok()
                .and_then(|n| n.peers().into_iter().find(|p| p.id == peer))
                .map(|p| p.name)
                .unwrap_or_else(|| "Your phone".into());
            self.notify(
                &format!("{who} ran “{}”", c.name),
                "A command you saved in Ferry.",
            );
        }
        if let Ok(node) = self.node() {
            let ev = Event {
                kind: Some(Kind::CommandResult(ferry_core::proto::CommandResult {
                    id,
                    ok,
                    detail,
                })),
            };
            let _ = node.send_event(&peer, &ev).await;
        }
    }

    /// Instant hotspot: a phone shared its hotspot (or stopped sharing it, empty name). Kept
    /// in the OS key store only; without one nothing is kept and the person is told why.
    fn hotspot_details(&self, peer: String, ssid: String, password: String) {
        let Ok(node) = self.node() else { return };
        if node
            .peer_session(&peer)
            .is_none_or(|s| s.platform != "android")
        {
            return; // only Android phones share a hotspot
        }
        let phone = (node.peers().into_iter())
            .find(|p| p.id == peer)
            .map(|p| p.name)
            .unwrap_or_else(|| "Your phone".into());
        let forget = ssid.is_empty();
        let d = crate::hotspot::Details { ssid, password };
        let had = self.hotspots.lock().unwrap().contains_key(&peer);
        if forget {
            self.hotspots.lock().unwrap().remove(&peer);
            if had {
                // the phone took its hotspot back: the system's saved network goes too
                std::thread::spawn(crate::hotspot::leave);
            }
        } else if ferry_core::hotspot::valid_details(&d.ssid, &d.password).is_err() {
            tracing::info!("ignored hotspot details that can't be used");
            return;
        } else {
            self.hotspots
                .lock()
                .unwrap()
                .insert(peer.clone(), d.clone());
        }
        let Some(store) = self.keys.get().cloned().flatten() else {
            if !forget {
                self.hotspots.lock().unwrap().remove(&peer);
                self.notify(
                    &format!("{phone} shared its hotspot"),
                    "This computer has no key store to keep the hotspot's password in, so Ferry didn't keep it.",
                );
            }
            return;
        };
        std::thread::spawn(move || {
            if let Err(e) = crate::hotspot::save(store.as_ref(), &peer, &d) {
                tracing::warn!("hotspot details: {e:#}");
            }
        });
        if !forget && !had {
            self.notify(
                &format!("{phone} shared its hotspot"),
                "Choose Use phone hotspot under the phone in Ferry when there's no internet here.",
            );
        }
    }

    /// Unlocking with the phone: a phone offers (or withdraws) its unlock key. Kept only after
    /// the person checks the same code on both screens, and only while the switch is on here.
    fn unlock_enroll(self: &Arc<Self>, peer: String, key: Vec<u8>) {
        let Ok(node) = self.node() else { return };
        if node
            .peer_session(&peer)
            .is_none_or(|s| s.platform != "android")
        {
            return;
        }
        let phone = (node.peers().into_iter())
            .find(|p| p.id == peer)
            .map(|p| p.name)
            .unwrap_or_else(|| "Your phone".into());
        if key.is_empty() {
            let was = self
                .unlock_phone
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|e| e.phone == peer);
            if was {
                self.set_unlock_phone(None);
                self.notify(
                    &format!("{phone} no longer unlocks this computer"),
                    "It was turned off on the phone.",
                );
            }
            return;
        }
        if !cfg!(target_os = "linux") {
            return self.notify(
                "Unlocking with the phone isn't available here",
                "For now it works on Linux lock screens.",
            );
        }
        if !self.settings().unlock {
            return self.notify(
                &format!("{phone} offered to unlock this computer"),
                "Turn on Unlock with my phone in Ferry's settings here first, then turn it on again on the phone.",
            );
        }
        if ferry_core::unlock::p256_point(&key).is_none() {
            return;
        }
        let same = (self.unlock_phone.lock().unwrap().as_ref())
            .is_some_and(|e| e.phone == peer && e.key == key);
        if same {
            return; // offered again on reconnecting: already kept
        }
        let code = ferry_core::unlock::code(&key);
        let app = self.clone();
        tauri::async_runtime::spawn(async move {
            let yes = app
                .ask(
                    format!("Let {phone} unlock this computer?"),
                    format!(
                        "Check that {phone} shows the code {code}. Each time, the phone asks for its own fingerprint, \
                         face or screen lock first. Your password always works too."
                    ),
                    "Codes match",
                    "Doesn't match",
                )
                .await;
            // it may have been forgotten while the question was open
            let paired = (app.node()).is_ok_and(|n| n.peers().iter().any(|p| p.id == peer));
            if yes && paired {
                app.set_unlock_phone(Some(crate::unlock::Enrolled { phone: peer, key }));
                app.notify(
                    &format!("{phone} can unlock this computer"),
                    "Add Ferry to your lock screen as Ferry's settings show, if you haven't yet.",
                );
            }
        });
    }

    /// Keeps (or forgets) the enrolled phone in the key store and resets the rules.
    fn set_unlock_phone(&self, e: Option<crate::unlock::Enrolled>) {
        let node_id = self.node().map(|n| n.device_id()).unwrap_or_default();
        let since = self.unlock_session_start();
        *self.unlock_gate.lock().unwrap() = e
            .as_ref()
            .map(|e| ferry_core::unlock::Gate::new(&node_id, &e.phone, e.key.clone(), since));
        *self.unlock_phone.lock().unwrap() = e.clone();
        if let Some(store) = self.keys.get().cloned().flatten() {
            std::thread::spawn(move || {
                if let Err(err) = crate::unlock::save(store.as_ref(), e.as_ref()) {
                    tracing::warn!("unlock key: {err:#}");
                }
            });
        }
    }

    /// When the person last signed in with their password, on the unlock clock: the session's
    /// sign-in (logind), or when Ferry started if the system doesn't say.
    fn unlock_session_start(&self) -> u64 {
        #[cfg(target_os = "linux")]
        let ago = crate::screenlock::signed_in_ago_ms();
        #[cfg(not(target_os = "linux"))]
        let ago = None;
        self.unlock_clock.session_start(ago)
    }

    /// The screen was unlocked. Unless Ferry just did it, the person used the password (or
    /// another way the lock screen offers): the 72 hours and the tries start again.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn screen_unlocked(&self) {
        let now = self.unlock_clock.ms();
        let ours = (*self.unlock_ours.lock().unwrap())
            .is_some_and(|at| now.saturating_sub(at) <= crate::unlock::OURS_MS);
        if !ours && let Some(g) = self.unlock_gate.lock().unwrap().as_mut() {
            g.password_used(now);
            tracing::info!("signed in without the phone: unlocking with it counts from now");
        }
    }

    /// The lock screen asks: challenge the phone and wait for its signed answer (Linux).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    async fn try_unlock(self: &Arc<Self>, account: String) -> Result<(), String> {
        use ferry_core::unlock::Refusal;
        if !self.settings().unlock {
            return Err("Unlocking with the phone is off in Ferry.".into());
        }
        let node = self.node()?;
        let phone = (self.unlock_phone.lock().unwrap().as_ref())
            .map(|e| e.phone.clone())
            .ok_or_else(|| Refusal::NotEnrolled.text())?;
        let now = || self.unlock_clock.ms();
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let req = {
            let mut g = self.unlock_gate.lock().unwrap();
            let g = g.as_mut().ok_or_else(|| Refusal::NotEnrolled.text())?;
            g.start(&account, node.nearby(&phone), now(), wall)
                .map_err(|r| r.text())?
        };
        let (tx, rx) = oneshot::channel();
        *self.unlock_wait.lock().unwrap() = Some((req.challenge.clone(), tx));
        let ev = Event {
            kind: Some(Kind::UnlockRequest(UnlockRequest {
                challenge: req.challenge.clone(),
                account: req.account,
                time_ms: req.time_ms,
            })),
        };
        let cancel = || {
            *self.unlock_wait.lock().unwrap() = None;
            if let Some(g) = self.unlock_gate.lock().unwrap().as_mut() {
                g.cancel();
            }
        };
        if node.send_event(&phone, &ev).await.is_err() {
            cancel();
            return Err("The phone didn't get the question.".into());
        }
        match tokio::time::timeout(Duration::from_secs(24), rx).await {
            Ok(Ok((ok, sig, detail))) => {
                let nearby = node.nearby(&phone);
                let mut g = self.unlock_gate.lock().unwrap();
                let g = g.as_mut().ok_or_else(|| Refusal::NotEnrolled.text())?;
                let r = g.finish(&req.challenge, ok, &sig, &detail, nearby, now());
                tracing::info!(unlocked = r.is_ok(), "unlock with the phone");
                if r.is_ok() {
                    *self.unlock_ours.lock().unwrap() = Some(now());
                }
                r.map_err(|r| r.text())
            }
            _ => {
                cancel();
                Err("The phone didn't answer.".into())
            }
        }
    }

    fn notice(&self, n: Notice) {
        match n {
            Notice::TicketReplaced { ticket } => {
                let _ = self.handle.emit("ticket", ticket_view(&ticket));
            }
            Notice::WrongCode { attempts } => {
                let _ = self.handle.emit(
                    "notice",
                    format!("Someone typed a wrong pairing code ({attempts} of 3)."),
                );
            }
            Notice::CodeBurnt => {
                let _ = self.handle.emit(
                    "notice",
                    "Three wrong pairing codes were typed, so the code stopped working. If that wasn't you, someone nearby tried to pair.",
                );
            }
            Notice::PresenceChanged | Notice::RemotePhone { .. } | Notice::Camera { .. } => {}
        }
    }

    /// Sends `ev` to every paired device with a live session.
    async fn to_connected(&self, ev: Event) {
        let Ok(node) = self.node() else { return };
        for p in node.peers() {
            if node.peer_session(&p.id).is_some()
                && let Err(e) = node.send_event(&p.id, &ev).await
            {
                tracing::debug!("event to {}: {e:#}", p.name);
            }
        }
    }
}

fn ticket_view(ticket: &str) -> Ticket {
    let svg = qrcode::QrCode::new(ticket.as_bytes())
        .map(|c| {
            c.render::<qrcode::render::svg::Color>()
                .min_dimensions(220, 220)
                .quiet_zone(true)
                .build()
        })
        .unwrap_or_default();
    Ticket {
        ticket: ticket.into(),
        svg,
    }
}

fn show_window(h: &AppHandle) {
    if let Some(w) = h.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

// --- commands ---

#[tauri::command]
fn status(app: State<'_, Arc<App>>) -> String {
    app.status.lock().unwrap().clone()
}

#[tauri::command]
fn device_name(app: State<'_, Arc<App>>) -> CmdResult<String> {
    Ok(app.node()?.device_name())
}

#[tauri::command]
fn peers(app: State<'_, Arc<App>>) -> CmdResult<Vec<PeerView>> {
    let node = app.node()?;
    Ok(node
        .peers()
        .into_iter()
        .map(|p| {
            let s = node.peer_session(&p.id);
            let platform = s.as_ref().map(|s| s.platform.clone()).unwrap_or_default();
            let phone = platform == "android" || p.platform == "android";
            let settings = app.settings();
            let plat = if platform.is_empty() {
                p.platform.as_str()
            } else {
                platform.as_str()
            };
            PeerView {
                computer: matches!(plat, "macos" | "windows" | "linux"),
                side: settings.layout.get(&p.id).cloned().unwrap_or_default(),
                remote_input: settings.remote_input.contains(&p.id),
                run_commands: settings.command_peers.contains(&p.id),
                hotspot: app.hotspots.lock().unwrap().contains_key(&p.id),
                connected: s.is_some(),
                phone,
                phone_link: (cfg!(windows) && phone).then(|| {
                    app.settings()
                        .phone_link
                        .get(&p.id)
                        .copied()
                        .unwrap_or(false)
                }),
                platform,
                id: p.id,
                name: p.name,
            }
        })
        .collect())
}

#[tauri::command]
fn new_ticket(app: State<'_, Arc<App>>) -> CmdResult<Ticket> {
    Ok(ticket_view(&app.node()?.new_pairing_ticket().map_err(err)?))
}

#[tauri::command]
fn cancel_ticket(app: State<'_, Arc<App>>) -> CmdResult<()> {
    app.node()?.cancel_pairing_ticket();
    Ok(())
}

#[tauri::command]
fn start_code(app: State<'_, Arc<App>>) -> CmdResult<String> {
    Ok(app.node()?.start_pairing_code())
}

#[tauri::command]
fn stop_code(app: State<'_, Arc<App>>) -> CmdResult<()> {
    app.node()?.stop_pairing_code();
    Ok(())
}

#[tauri::command]
fn pairing_devices(app: State<'_, Arc<App>>) -> CmdResult<Vec<PairingDeviceView>> {
    Ok(app
        .node()?
        .pairing_devices()
        .into_iter()
        .map(|d| PairingDeviceView {
            id: d.id,
            name: d.name,
            addrs: d.addrs.iter().map(SocketAddr::to_string).collect(),
        })
        .collect())
}

#[tauri::command]
async fn pair_code(
    app: State<'_, Arc<App>>,
    id: String,
    addrs: Vec<String>,
    code: String,
) -> CmdResult<String> {
    let addrs = addrs.iter().filter_map(|a| a.parse().ok()).collect();
    let p = app
        .node()?
        .pair_with_code(&id, addrs, &code)
        .await
        .map_err(|e| {
            if e.downcast_ref::<ferry_core::pairing::WrongCode>().is_some() {
                "That code didn't match. Check the code on the other device and try again."
                    .to_string()
            } else if e.downcast_ref::<ferry_core::pairing::CodeBurnt>().is_some() {
                "Too many wrong codes. Show a new code on the other device.".to_string()
            } else {
                format!("Couldn't pair: {e:#}")
            }
        })?;
    Ok(p.name)
}

#[tauri::command]
async fn pair_ticket(app: State<'_, Arc<App>>, ticket: String) -> CmdResult<String> {
    let node = app.node()?;
    let a = app.inner().clone();
    let confirm: ferry_core::node::ConfirmFn = Arc::new(move |p| {
        let a = a.clone();
        Box::pin(async move {
            a.ask(
                format!("Pair with {}?", p.peer_name),
                format!("Check that {} shows the code {}.", p.peer_name, p.code),
                "Codes match",
                "Cancel",
            )
            .await
        })
    });
    let p = node
        .pair_with_ticket(ticket.trim(), confirm)
        .await
        .map_err(|e| format!("Couldn't pair: {e:#}"))?;
    Ok(p.name)
}

#[tauri::command]
fn forget(app: State<'_, Arc<App>>, id: String) -> CmdResult<()> {
    // The core removes the device before it picks a new presence key, which can fail (a locked
    // key store): everything it was allowed here goes even then, and the error is shown after.
    let forgotten = app.node()?.forget_peer(&id).map_err(err);
    app.phones.lock().unwrap().clear(&id);
    // paired again later, it starts with nothing allowed
    let mut s = app.settings();
    if s.forget(&id) {
        app.serving.stop_all();
    }
    *app.settings.lock().unwrap() = s.clone();
    app.captures.lock().unwrap().retain(|c| c.peer != id);
    if (app.unlock_phone.lock().unwrap().as_ref()).is_some_and(|e| e.phone == id) {
        app.set_unlock_phone(None);
    }
    if app.hotspots.lock().unwrap().remove(&id).is_some()
        && let Some(store) = app.keys.get().cloned().flatten()
    {
        let none = crate::hotspot::Details {
            ssid: String::new(),
            password: String::new(),
        };
        std::thread::spawn(move || {
            let _ = crate::hotspot::save(store.as_ref(), &id, &none);
            crate::hotspot::leave(); // the system's saved network holds the password too
        });
    }
    s.save(&app.settings_path()).map_err(err)?;
    forgotten
}

#[tauri::command]
async fn send_files(app: State<'_, Arc<App>>, peer: String, paths: Vec<PathBuf>) -> CmdResult<()> {
    let node = app.node()?;
    // P7.2: an iPhone or iPad only receives while Ferry is open on it
    let target = node.peers().into_iter().find(|p| p.id == peer);
    let iphone = target
        .as_ref()
        .is_some_and(|p| matches!(p.platform.as_str(), "ios" | "ipados"));
    let name = target.map(|p| p.name).unwrap_or_default();
    let tid: [u8; 16] = rand::random();
    let files: Vec<(PathBuf, Option<String>)> = paths.into_iter().map(|p| (p, None)).collect();
    let a = app.inner().clone();
    tauri::async_runtime::spawn(async move {
        let r = node.send_named(&peer, &files, Some(tid)).await;
        let id = hex::encode(tid);
        a.transfers.lock().unwrap().finished(
            &id,
            r.map(|r| r.bytes_sent).map_err(|e| {
                if iphone {
                    format!("Open Ferry on {name}, then try again.")
                } else {
                    format!("{e:#}")
                }
            }),
        );
        let _ = a
            .handle
            .emit("transfers", a.transfers.lock().unwrap().rows());
    });
    Ok(())
}

#[tauri::command]
fn cancel_transfer(app: State<'_, Arc<App>>, id: String) -> CmdResult<bool> {
    let bytes: [u8; 16] = hex::decode(&id)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or("bad id")?;
    Ok(app.node()?.cancel_transfer(&bytes))
}

#[tauri::command]
fn transfers(app: State<'_, Arc<App>>) -> Vec<logic::TransferRow> {
    app.transfers.lock().unwrap().rows()
}

#[tauri::command]
fn answer(app: State<'_, Arc<App>>, id: u64, yes: bool) {
    if let Some(tx) = app.prompts.lock().unwrap().remove(&id) {
        let _ = tx.send(yes);
    }
}

#[tauri::command]
fn get_settings(app: State<'_, Arc<App>>) -> Settings {
    app.settings()
}

#[tauri::command]
fn set_settings(app: State<'_, Arc<App>>, mut settings: Settings) -> CmdResult<()> {
    // per-device choices are set by their own commands; the window's copy may be older
    let now = app.settings();
    settings.remote_input = now.remote_input;
    settings.command_peers = now.command_peers;
    settings.layout = now.layout;
    settings.phone_link = now.phone_link;
    settings.direct_always = now.direct_always;
    settings.save(&app.settings_path()).map_err(err)?;
    *app.settings.lock().unwrap() = settings;
    Ok(())
}

#[tauri::command]
fn download_dir(app: State<'_, Arc<App>>) -> String {
    download_folder(&app.settings(), &app.data_dir)
        .display()
        .to_string()
}

/// Texts (P6.8): asks the phone for its conversations; they arrive as "sms-threads".
#[tauri::command]
async fn sms_threads(app: State<'_, Arc<App>>, peer: String) -> CmdResult<()> {
    let ev = Event {
        kind: Some(Kind::SmsThreadsRequest(SmsThreadsRequest { limit: 0 })),
    };
    app.node()?
        .send_event(&peer, &ev)
        .await
        .map_err(|e| format!("Couldn't reach the phone: {e:#}"))
}

/// Asks for one conversation (arrives as "sms-messages") and marks it read.
#[tauri::command]
async fn sms_messages(app: State<'_, Arc<App>>, peer: String, thread: i64) -> CmdResult<()> {
    let node = app.node()?;
    let ask = Event {
        kind: Some(Kind::SmsMessagesRequest(SmsMessagesRequest {
            thread_id: thread,
            limit: 0,
        })),
    };
    node.send_event(&peer, &ask)
        .await
        .map_err(|e| format!("Couldn't reach the phone: {e:#}"))?;
    let read = Event {
        kind: Some(Kind::SmsMarkRead(SmsMarkRead { thread_id: thread })),
    };
    let _ = node.send_event(&peer, &read).await;
    Ok(())
}

/// The person pressed Send: the phone sends the text from its own number.
#[tauri::command]
async fn sms_send(
    app: State<'_, Arc<App>>,
    peer: String,
    address: String,
    body: String,
) -> CmdResult<()> {
    if !logic::reply_ok(&body) {
        return Err("Type a message first.".into());
    }
    let ev = Event {
        kind: Some(Kind::SmsSend(SmsSend { address, body })),
    };
    app.node()?
        .send_event(&peer, &ev)
        .await
        .map_err(|e| format!("The text wasn't sent: {e:#}"))
}

/// P8.2: Copy on a code in the window: concealed from clipboard history, cleared after 60 s.
#[tauri::command]
fn copy_code(app: State<'_, Arc<App>>, code: String) {
    app.clip.set_item(&code, true, logic::SENSITIVE_EXPIRY_S);
}

/// P8.1: Answer or Decline in the call window; the phone does it.
#[tauri::command]
async fn call_command(app: State<'_, Arc<App>>, peer: String, answer: bool) -> CmdResult<()> {
    let cmd = if answer {
        call_command::Cmd::Answer
    } else {
        call_command::Cmd::Decline
    };
    let ev = Event {
        kind: Some(Kind::CallCommand(CallCommand { cmd: cmd as i32 })),
    };
    app.node()?
        .send_event(&peer, &ev)
        .await
        .map_err(|e| format!("Couldn't reach the phone: {e:#}"))
}

/// P8.1: Reply by text: declines the call, then the phone texts the caller.
#[tauri::command]
async fn call_reply(
    app: State<'_, Arc<App>>,
    peer: String,
    number: String,
    body: String,
) -> CmdResult<()> {
    if !logic::reply_ok(&body) || number.trim().is_empty() {
        return Err("Type a message first.".into());
    }
    call_command(app.clone(), peer.clone(), false).await?;
    sms_send(app, peer, number, body).await
}

/// P8.4: the per-phone Phone Link switch in the window.
#[tauri::command]
async fn set_phone_link(app: State<'_, Arc<App>>, peer: String, linked: bool) -> CmdResult<()> {
    let mut s = app.settings();
    s.phone_link.insert(peer.clone(), linked);
    s.save(&app.settings_path()).map_err(err)?;
    *app.settings.lock().unwrap() = s;
    app.tell_phone_link(&peer, linked).await;
    Ok(())
}

/// "Continue on": the link on the clipboard opens on `peer`, other text lands on its clipboard.
#[tauri::command]
async fn continue_on(app: State<'_, Arc<App>>, peer: String) -> CmdResult<String> {
    continue_on_peer(app.inner(), &peer).await
}

async fn continue_on_peer(app: &Arc<App>, peer: &str) -> CmdResult<String> {
    let node = app.node()?;
    let text = Clip::text().unwrap_or_default();
    let (ev, said) = match logic::web_link(&text) {
        Some(url) => (
            Event {
                kind: Some(Kind::Link(Link { url })),
            },
            "Link sent",
        ),
        None if !text.trim().is_empty() => (
            Event {
                // the person chose to send it, so a password goes too, marked and expiring
                kind: Some(Kind::ClipboardItem(logic::clipboard_item(
                    text,
                    Clip::secret(),
                ))),
            },
            "Clipboard sent",
        ),
        None => return Err("Copy a link or some text first.".into()),
    };
    node.send_event(peer, &ev)
        .await
        .map_err(|e| format!("Couldn't reach the device: {e:#}"))?;
    Ok(said.into())
}

// --- phone extras (the Mac app's set, on Windows and Linux) ---

async fn to_phone(app: &App, peer: &str, kind: Kind, failure: &str) -> CmdResult<()> {
    app.node()?
        .send_event(peer, &Event { kind: Some(kind) })
        .await
        .map_err(|e| format!("{failure} {}", logic::reach_error(&e)))
}

/// Battery, what's playing, Do Not Disturb and the notifications the phone last sent.
#[tauri::command]
fn phone_state(app: State<'_, Arc<App>>, peer: String) -> serde_json::Value {
    let v = app.phones.lock().unwrap().view(&peer);
    serde_json::json!({ "battery": phone::battery_text(&v), "state": v })
}

/// A button on a phone notification, with the typed reply for a reply button.
#[tauri::command]
async fn notification_action(
    app: State<'_, Arc<App>>,
    peer: String,
    key: String,
    button: String,
    reply: String,
) -> CmdResult<()> {
    let b = app
        .phones
        .lock()
        .unwrap()
        .button(&peer, &key, &button)
        .ok_or("That notification is gone from the phone.")?;
    if b.reply && !logic::reply_ok(&reply) {
        return Err("Type a reply first.".into());
    }
    let reply_text = if b.reply { reply } else { String::new() };
    let failure = if b.reply {
        "Your reply wasn't sent."
    } else {
        "The phone didn't get that."
    };
    to_phone(
        &app,
        &peer,
        Kind::NotificationAction(NotificationAction {
            key: key.clone(),
            button_id: button,
            reply_text,
            dismiss: false,
        }),
        failure,
    )
    .await?;
    app.close_desktop_notification(&peer, &key);
    app.phones.lock().unwrap().drop_notification(&peer, &key);
    Ok(())
}

/// Dismiss: the notification goes away on the phone too.
#[tauri::command]
async fn notification_dismiss(
    app: State<'_, Arc<App>>,
    peer: String,
    key: String,
) -> CmdResult<()> {
    app.close_desktop_notification(&peer, &key);
    app.phones.lock().unwrap().drop_notification(&peer, &key);
    to_phone(
        &app,
        &peer,
        Kind::NotificationAction(NotificationAction {
            key,
            button_id: String::new(),
            reply_text: String::new(),
            dismiss: true,
        }),
        "The phone didn't get that.",
    )
    .await
}

/// Play/pause, next, previous on what the phone is playing.
#[tauri::command]
async fn media(app: State<'_, Arc<App>>, peer: String, cmd: String) -> CmdResult<()> {
    let cmd = phone::media_cmd(&cmd).ok_or("Unknown media button.")?;
    to_phone(
        &app,
        &peer,
        Kind::MediaCommand(MediaCommand { cmd: cmd as i32 }),
        "The phone didn't get that.",
    )
    .await
}

/// Find my phone: it rings at full volume until stopped (here or on the phone).
#[tauri::command]
async fn ring(app: State<'_, Arc<App>>, peer: String, start: bool) -> CmdResult<()> {
    let failure = if start {
        "The phone didn't ring."
    } else {
        "The phone didn't stop ringing."
    };
    to_phone(&app, &peer, Kind::Ring(Ring { start }), failure).await
}

/// Turns the phone's Do Not Disturb on or off; the switch moves when the phone reports back.
#[tauri::command]
async fn set_phone_dnd(app: State<'_, Arc<App>>, peer: String, on: bool) -> CmdResult<()> {
    to_phone(
        &app,
        &peer,
        Kind::Dnd(Dnd { on }),
        "Do Not Disturb wasn't changed.",
    )
    .await
}

/// Which Do Not Disturb switch this desktop has: "gnome", "kde", "focus" (Windows) or "".
#[tauri::command]
async fn dnd_mechanism() -> String {
    tauri::async_runtime::spawn_blocking(|| crate::dnd::mechanism().to_string())
        .await
        .unwrap_or_default()
}

/// Asks the phone for one folder of its shared storage; the answer comes as "fs-list".
#[tauri::command]
async fn fs_list(app: State<'_, Arc<App>>, peer: String, path: String) -> CmdResult<()> {
    let path = phone::normalized_phone_path(&path).ok_or("That isn't a folder on the phone.")?;
    to_phone(
        &app,
        &peer,
        Kind::FsListRequest(FsListRequest { path }),
        "Couldn't reach the phone.",
    )
    .await
}

/// Download: the phone sends these files and folders from `dir` to the download folder.
#[tauri::command]
async fn fs_get(
    app: State<'_, Arc<App>>,
    peer: String,
    dir: String,
    names: Vec<String>,
) -> CmdResult<()> {
    let paths: Vec<String> = names
        .iter()
        .filter_map(|n| phone::phone_path(&dir, n))
        .collect();
    if paths.is_empty() {
        return Err("Pick files to download first.".into());
    }
    to_phone(
        &app,
        &peer,
        Kind::FsGet(FsGet { paths }),
        "The download didn't start.",
    )
    .await
}

/// Watches this computer's Do Not Disturb while sync is on and tells the phones when it changes.
async fn watch_dnd(app: Arc<App>) {
    let mechanism = tauri::async_runtime::spawn_blocking(crate::dnd::mechanism)
        .await
        .unwrap_or("");
    if mechanism.is_empty() {
        return;
    }
    let mut tick = tokio::time::interval(Duration::from_secs(3));
    loop {
        tick.tick().await;
        if !app.settings().dnd_sync {
            *app.dnd.lock().unwrap() = Default::default();
            continue;
        }
        let Ok(Some(now)) = tauri::async_runtime::spawn_blocking(crate::dnd::get).await else {
            continue;
        };
        let tell = app.dnd.lock().unwrap().computer_read(now);
        if let Some(on) = tell {
            app.to_phones(&Event {
                kind: Some(Kind::Dnd(Dnd { on })),
            })
            .await;
        }
    }
}

// --- P13.3: sharing with anyone nearby ---

/// Offers from devices that aren't paired: the window asks, every time.
fn set_drop_handler(app: &Arc<App>, node: &Arc<Node>) {
    let (a, e) = (app.clone(), app.clone());
    node.set_drop_handler(
        Arc::new(move |o: ferry_core::drop::DropOffer| {
            let a = a.clone();
            Box::pin(async move {
                let (title, text) = logic::drop_question(&o);
                a.ask(title, text, "Accept", "Decline").await
            })
        }),
        Arc::new(move |ev| {
            use ferry_core::drop::DropEvent;
            match ev {
                DropEvent::Saved { from, path } => {
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    e.notify(&format!("Received from {from}"), &name);
                    let _ = e.handle.emit(
                        "drop-saved",
                        serde_json::json!({ "from": from, "path": path, "name": name }),
                    );
                }
                DropEvent::Failed { from, error } => {
                    let _ = e.handle.emit(
                        "notice",
                        format!("A file from {from} didn't arrive: {error}"),
                    );
                }
                DropEvent::Closed => {
                    let _ = e.handle.emit("drop-window", serde_json::Value::Null);
                }
            }
        }),
    );
}

#[derive(Serialize)]
pub struct DropView {
    urls: Vec<String>,
    until_unix_ms: u64,
    shared: Vec<String>,
    /// The first link's QR code (SVG), for a phone's camera.
    qr: String,
}

fn drop_view(w: ferry_core::drop::DropWindow) -> DropView {
    let qr = w
        .urls
        .first()
        .map(|u| ticket_view(u).svg)
        .unwrap_or_default();
    DropView {
        until_unix_ms: w.until_unix_ms,
        shared: w.shared.into_iter().map(|f| f.name).collect(),
        urls: w.urls,
        qr,
    }
}

/// Receive from anyone for 10 minutes (again = 10 more).
#[tauri::command]
async fn drop_open(app: State<'_, Arc<App>>) -> CmdResult<DropView> {
    let w = app
        .node()?
        .open_drop()
        .await
        .map_err(|e| format!("{e:#}"))?;
    Ok(drop_view(w))
}

#[tauri::command]
fn drop_close(app: State<'_, Arc<App>>) -> CmdResult<()> {
    app.node()?.close_drop();
    Ok(())
}

#[tauri::command]
fn drop_window(app: State<'_, Arc<App>>) -> CmdResult<Option<DropView>> {
    Ok(app.node()?.drop_window().map(drop_view))
}

/// Shares files by link on the share page.
#[tauri::command]
async fn drop_share(app: State<'_, Arc<App>>, paths: Vec<PathBuf>) -> CmdResult<DropView> {
    let w = app
        .node()?
        .share_files(&paths)
        .await
        .map_err(|e| format!("{e:#}"))?;
    Ok(drop_view(w))
}

/// Ferry devices nearby that receive from anyone now.
#[tauri::command]
fn drop_targets(app: State<'_, Arc<App>>) -> CmdResult<Vec<PairingDeviceView>> {
    Ok(app
        .node()?
        .drop_targets()
        .into_iter()
        .map(|d| PairingDeviceView {
            id: d.id,
            name: d.name,
            addrs: d.addrs.iter().map(ToString::to_string).collect(),
        })
        .collect())
}

/// Sends files to a device that isn't paired; its person says yes first.
#[tauri::command]
async fn drop_send(
    app: State<'_, Arc<App>>,
    id: String,
    addrs: Vec<String>,
    paths: Vec<PathBuf>,
) -> CmdResult<Vec<String>> {
    let addrs = addrs.iter().filter_map(|a| a.parse().ok()).collect();
    app.node()?
        .send_drop(&id, addrs, &paths)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Where received files go: the chosen folder, else Downloads/Ferry. Never the shared temp
/// folder, where another user on the computer could make the folder first and read or swap files.
fn download_folder(s: &Settings, data_dir: &Path) -> PathBuf {
    s.download_dir.clone().unwrap_or_else(|| {
        let user = directories::UserDirs::new();
        crate::logic::default_download_dir(
            user.as_ref().and_then(|u| u.download_dir()),
            user.as_ref().map(|u| u.home_dir()),
            data_dir,
        )
    })
}

// --- start ---

async fn start_node(app: Arc<App>) -> anyhow::Result<()> {
    let s = app.settings();
    let dl = download_folder(&s, &app.data_dir);
    std::fs::create_dir_all(&dl)?;
    let (a1, a2, a3, a4, a5) = (
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
        app.clone(),
    );
    let keys = crate::keys::store();
    let _ = app.keys.set(keys.clone());
    let node = Node::start(NodeConfig {
        data_dir: app.data_dir.clone(),
        device_name: hostname(),
        download_dir: dl,
        // only paired devices get this far; per-device limits are the core's
        accept: Arc::new(|o| vec![true; o.items.len()]),
        events: Arc::new(move |e| a1.file_event(e)),
        confirm_pairing: Arc::new(move |p| {
            let a = a2.clone();
            Box::pin(async move {
                a.ask(
                    format!("Pair with {}?", p.peer_name),
                    format!("Check that {} shows the code {}.", p.peer_name, p.code),
                    "Codes match",
                    "Doesn't match",
                )
                .await
            })
        }),
        on_event: Arc::new(move |peer, ev| a3.event(peer, ev)),
        on_screen: Arc::new(move |peer, screen| a5.on_screen(peer, screen)),
        device: Default::default(),
        key_store: keys.clone(),
        notices: Arc::new(move |n| a4.notice(n)),
    })
    .await?;
    // S8: Mark of the Web on Windows, user.xdg.origin.url on Linux
    node.files()
        .set_download_mark(Some(ferry_core::marks::mark_fn()));
    start_direct_link(&app, &node).await;
    // P6.7: Android phones over USB through adb (bundled or on PATH)
    if let Err(e) = node.usb_watch(None) {
        tracing::info!("USB to Android unavailable: {e:#}");
    }
    // P6.5: Bluetooth peripheral with an L2CAP channel (Linux; Windows in a later part)
    #[cfg(target_os = "linux")]
    tauri::async_runtime::spawn(crate::bluetooth::run(node.clone()));
    let _ = app.node.set(node.clone());
    *app.status.lock().unwrap() = String::new();
    let _ = app.handle.emit("ready", ());
    if cfg!(windows) {
        watch_phone_link(app.clone(), node.clone());
    }
    start_control(&app, &node);
    tauri::async_runtime::spawn(watch_dnd(app.clone()));
    set_drop_handler(&app, &node);
    watch_hotspot(app.clone(), node.clone());
    start_unlock(&app, &node).await;
    watch_network(node);
    Ok(())
}

#[cfg(target_os = "linux")]
async fn start_direct_link(app: &Arc<App>, node: &Arc<Node>) {
    // D-Bus calls block: off the async threads
    let (can_host, can_join) = tokio::task::spawn_blocking(|| {
        crate::direct::clean_up_after_crash();
        crate::direct::abilities()
    })
    .await
    .unwrap_or((false, false));
    if !can_join {
        return; // no NetworkManager or no Wi-Fi: don't offer the link
    }
    node.set_direct_link(Some(crate::direct::NmDirect::new(asker(app))));
    node.set_link(LocalLink {
        can_host,
        can_join,
        ..Default::default()
    });
}

#[cfg(windows)]
async fn start_direct_link(app: &Arc<App>, node: &Arc<Node>) {
    let (can_host, can_join) = tokio::task::spawn_blocking(|| {
        crate::direct_windows::clean_up_after_crash();
        crate::direct_windows::abilities()
    })
    .await
    .unwrap_or((false, false));
    if !can_join {
        return;
    }
    node.set_direct_link(Some(crate::direct_windows::WinDirect::new(asker(app))));
    node.set_link(LocalLink {
        can_host,
        can_join,
        ..Default::default()
    });
}

#[cfg(not(any(target_os = "linux", windows)))]
async fn start_direct_link(_app: &Arc<App>, _node: &Arc<Node>) {
    let _ = LocalLink::default;
}

/// The question before this computer leaves its Wi-Fi for a direct link.
#[cfg(any(target_os = "linux", windows))]
fn asker(app: &Arc<App>) -> logic::AskFn {
    let a = app.clone();
    Arc::new(move |peer_id, name, bytes, purpose| {
        let a = a.clone();
        Box::pin(async move {
            if a.settings().direct_always.contains(&peer_id) {
                return true;
            }
            let what = match purpose {
                ferry_core::upgrade::Purpose::Screen => "screen",
                ferry_core::upgrade::Purpose::Camera => "camera",
                ferry_core::upgrade::Purpose::Files => "files",
            };
            a.ask(
                format!("Connect directly to {name}?"),
                logic::direct_prompt(&name, bytes, what),
                "Allow",
                "Decline",
            )
            .await
        })
    })
}

/// P9: capture this computer's input (edges, the hotkey) and offer injection.
fn start_control(app: &Arc<App>, node: &Arc<Node>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let platform = crate::control::platform(tx);
    if let Err(e) = &platform {
        tracing::info!("cursor and keyboard sharing unavailable: {e}");
    }
    let input = platform.as_ref().ok().map(|(i, _)| i.clone());
    let _ = app.control.set(platform);
    let Some(input) = input else { return };
    // the OS thread's events onto the async side
    let (atx, arx) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        while let Ok(e) = rx.recv() {
            if atx.send(e).is_err() {
                break;
            }
        }
    });
    let (a, b) = (app.clone(), app.clone());
    let status: Arc<dyn crate::control::Status> = Arc::new(ControlStatus(app.handle.clone()));
    tauri::async_runtime::spawn(crate::control::run_source(
        node.clone(),
        input,
        arx,
        move || crate::control::layout(&a.settings().layout),
        status,
        move || {
            if b.serving.stop_all() > 0 {
                b.notify("Ferry", "Stopped the other computer's mouse and keyboard.");
            }
        },
    ));
}

impl App {
    /// A screen stream from a peer: FSP2 (P9) plays its mouse and keyboard here, if allowed.
    fn on_screen(self: &Arc<Self>, peer: String, screen: ferry_core::node::Screen) {
        if screen.version != ferry_core::fsp2::CHANNEL_VERSION {
            return; // FSP1 is for phones
        }
        let allowed = self.settings().remote_input.contains(&peer);
        let injector = match self.control.get() {
            Some(Ok((_, inj))) => inj.clone(),
            _ => {
                let a = self.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = ferry_core::fsp2::serve_target(screen, Arc::new(Nothing), false).await;
                    drop(a);
                });
                return;
            }
        };
        let name = (self.node().ok())
            .and_then(|n| n.peers().into_iter().find(|p| p.id == peer))
            .map(|p| p.name)
            .unwrap_or_else(|| "Another computer".into());
        #[cfg(windows)]
        let locked: fn() -> bool = crate::input_windows::locked;
        #[cfg(target_os = "linux")]
        let locked: fn() -> bool = crate::screenlock::locked;
        #[cfg(not(any(windows, target_os = "linux")))]
        let locked: fn() -> bool = || false;
        let indicated = Arc::new(crate::control::Indicated {
            inner: injector,
            peer: name,
            status: Arc::new(ControlStatus(self.handle.clone())),
            locked,
        });
        let serving = self.serving.clone();
        let task = tauri::async_runtime::spawn(async move {
            if let Err(e) = ferry_core::fsp2::serve_target(screen, indicated, allowed).await {
                tracing::debug!("remote input session: {e:#}");
            }
        });
        let id = serving.add(task.inner().abort_handle());
        let s = self.serving.clone();
        tauri::async_runtime::spawn(async move {
            let _ = task.await;
            s.done(id);
        });
    }
}

/// Injection for sessions that are refused anyway.
struct Nothing;

impl ferry_core::fsp2::Injector for Nothing {
    fn size(&self) -> (u32, u32) {
        (1, 1)
    }
    fn act(&self, _: &ferry_core::fsp2::Action) {}
}

// --- P10 remote phone ---

/// The laptop's own login before each remote-phone session: Windows Hello (PIN, face,
/// fingerprint) on Windows, the desktop's polkit password prompt on Linux.
async fn confirm_login(reason: String) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Security::Credentials::UI::{
            UserConsentVerificationResult as R, UserConsentVerifier,
        };
        let r = tokio::task::spawn_blocking(move || {
            UserConsentVerifier::RequestVerificationAsync(&windows::core::HSTRING::from(reason))
                .and_then(|op| op.join())
        })
        .await
        .map_err(err)?
        .map_err(|e| format!("Windows Hello: {e}"))?;
        match r {
            R::Verified => Ok(()),
            R::DeviceNotPresent | R::NotConfiguredForUser | R::DisabledByPolicy => Err(
                "Set up Windows Hello (a PIN is enough) in Settings, then try again. Ferry asks for it before each remote session."
                    .into(),
            ),
            _ => Err("Windows didn't confirm it was you.".into()),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = reason;
        let ok = tokio::process::Command::new("pkexec")
            .arg("/bin/true")
            .status()
            .await
            .map_err(|_| {
                "This computer has no password prompt (polkit's pkexec) for Ferry to use."
                    .to_string()
            })?
            .success();
        if ok {
            Ok(())
        } else {
            Err("The password wasn't confirmed.".into())
        }
    }
}

/// Opens the viewer window for `peer`.
#[tauri::command]
fn open_remote(app: State<'_, Arc<App>>, peer: String) -> CmdResult<()> {
    let name = (app.node()?.peers().into_iter())
        .find(|p| p.id == peer)
        .map(|p| p.name)
        .unwrap_or_else(|| "Phone".into());
    let label = format!("remote-{}", &peer[..peer.len().min(16)]);
    if let Some(w) = app.handle.get_webview_window(&label) {
        let _ = w.set_focus();
        return Ok(());
    }
    let url = format!("remote.html?peer={peer}");
    tauri::WebviewWindowBuilder::new(&app.handle, label, tauri::WebviewUrl::App(url.into()))
        .title(format!("{name} (remote)"))
        .inner_size(420.0, 860.0)
        .build()
        .map_err(err)?;
    Ok(())
}

/// Starts the session; video records (core/src/media.rs) go to `video` as raw bytes.
#[tauri::command]
async fn remote_start(
    app: State<'_, Arc<App>>,
    peer: String,
    screen_off: bool,
    video: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> CmdResult<()> {
    let node = app.node()?;
    let name = (node.peers().into_iter())
        .find(|p| p.id == peer)
        .map(|p| p.name)
        .unwrap_or_else(|| "the phone".into());
    confirm_login(format!("Use {name} from this computer")).await?;
    let adb = ferry_core::adb::find_adb(None).map_err(err)?;
    let options = ferry_core::remote::Options {
        screen_off,
        ..Default::default()
    };
    let phone = ferry_core::remote::RemotePhone::start(&node, &peer, &adb, &options, move |r| {
        let _ = video.send(tauri::ipc::InvokeResponseBody::Raw(r.encode()));
    })
    .await
    .map_err(|e| format!("{e:#}"))?;
    if let Some(old) = app.remotes.lock().await.insert(peer, phone) {
        old.stop().await;
    }
    Ok(())
}

/// Input from the viewer window.
#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase", tag = "kind")]
enum RemoteInput {
    Touch { action: u8, x: f32, y: f32 },
    Key { code: String, down: bool, mods: u8 },
    Scroll { x: f32, y: f32, dx: f32, dy: f32 },
    Text { text: String },
    Button { button: u8 },
    Screen { on: bool },
    Keyframe,
}

#[tauri::command]
async fn remote_input(app: State<'_, Arc<App>>, peer: String, input: RemoteInput) -> CmdResult<()> {
    use ferry_core::remote::{Control, PhoneButton, TouchAction};
    let c = match input {
        RemoteInput::Touch { action, x, y } => Control::Touch {
            action: match action {
                0 => TouchAction::Down,
                1 => TouchAction::Up,
                _ => TouchAction::Move,
            },
            x,
            y,
        },
        RemoteInput::Key { code, down, mods } => {
            let Some(code) =
                logic::web_code_to_hid(&code).and_then(ferry_core::keymap::hid_to_android)
            else {
                return Ok(());
            };
            Control::Key {
                code,
                down,
                meta: ferry_core::keymap::android_meta(mods),
            }
        }
        RemoteInput::Scroll { x, y, dx, dy } => Control::Scroll { x, y, dx, dy },
        RemoteInput::Text { text } => Control::Text(text),
        RemoteInput::Button { button } => Control::Button(match button {
            0 => PhoneButton::Back,
            1 => PhoneButton::Home,
            2 => PhoneButton::Recents,
            _ => PhoneButton::Power,
        }),
        RemoteInput::Screen { on } => Control::Screen { on },
        RemoteInput::Keyframe => Control::Keyframe,
    };
    let remotes = app.remotes.lock().await;
    let phone = remotes.get(&peer).ok_or("The remote session ended.")?;
    phone.send(&c).await.map_err(|e| format!("{e:#}"))
}

/// Ends the session: the server stops and wireless debugging is turned off on the phone.
#[tauri::command]
async fn remote_stop(app: State<'_, Arc<App>>, peer: String) -> CmdResult<()> {
    let phone = app.remotes.lock().await.remove(&peer);
    if let Some(p) = phone {
        p.stop().await;
    }
    Ok(())
}

/// P11: the camera window for a paired phone.
#[tauri::command]
fn open_camera(app: State<'_, Arc<App>>, peer: String) -> CmdResult<()> {
    let name = (app.node()?.peers().into_iter())
        .find(|p| p.id == peer)
        .map(|p| p.name)
        .unwrap_or_else(|| "Phone".into());
    let label = format!("camera-{}", &peer[..peer.len().min(16)]);
    if let Some(w) = app.handle.get_webview_window(&label) {
        let _ = w.set_focus();
        return Ok(());
    }
    let url = format!("camera.html?peer={peer}");
    tauri::WebviewWindowBuilder::new(&app.handle, label, tauri::WebviewUrl::App(url.into()))
        .title(format!("{name} camera"))
        .inner_size(720.0, 520.0)
        .build()
        .map_err(err)?;
    Ok(())
}

/// Starts the phone's camera. Video records go to `video` as raw bytes; `ended` gets the phone's
/// reason if it ends there. With `virtual_camera`, other apps can pick it too (Linux, see vcam);
/// the answer says whether that worked.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn camera_start(
    app: State<'_, Arc<App>>,
    peer: String,
    lens: u8,
    height: u16,
    virtual_camera: bool,
    video: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
    ended: tauri::ipc::Channel<String>,
) -> CmdResult<String> {
    use ferry_core::media::Record;
    let node = app.node()?;
    let req = ferry_core::camera::CameraStart {
        lens: ferry_core::camera::Lens::from_u8(lens),
        width: height / 9 * 16,
        height,
        ..Default::default()
    };
    let note = Arc::new(std::sync::Mutex::new(String::new()));
    let vcam: Arc<std::sync::Mutex<Option<crate::vcam::VirtualCamera>>> = Arc::default();
    let (note2, vcam2) = (note.clone(), vcam.clone());
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let mut ready_tx = Some(ready_tx);
    let session = node
        .open_camera(
            &peer,
            req,
            move |r| {
                if let Record::Header(h) = &r
                    && virtual_camera
                {
                    let mut v = vcam2.lock().unwrap();
                    // a new header (rotation) restarts it with the new filter
                    *v = None;
                    match crate::vcam::VirtualCamera::start(h.codec as u8, h.rotation) {
                        Ok(c) => {
                            *note2.lock().unwrap() =
                                format!("Other apps can pick it as a camera ({}).", c.device);
                            *v = Some(c);
                        }
                        Err(e) => *note2.lock().unwrap() = e,
                    }
                    if let Some(t) = ready_tx.take() {
                        let _ = t.send(());
                    }
                }
                if let Record::Frame(f) = &r
                    && let Some(v) = vcam2.lock().unwrap().as_ref()
                {
                    v.write(&f.data);
                }
                let _ = video.send(tauri::ipc::InvokeResponseBody::Raw(r.encode()));
            },
            move |why| {
                let _ = ended.send(why);
            },
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
    if let Some(old) = app.cameras.lock().await.insert(peer, session) {
        old.stop().await;
    }
    if virtual_camera {
        // the first header says whether the virtual camera could start
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), ready_rx).await;
    }
    let n = note.lock().unwrap().clone();
    Ok(n)
}

#[tauri::command]
async fn camera_keyframe(app: State<'_, Arc<App>>, peer: String) -> CmdResult<()> {
    let cams = app.cameras.lock().await;
    let s = cams.get(&peer).ok_or("The camera session ended.")?;
    s.keyframe().await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn camera_stop(app: State<'_, Arc<App>>, peer: String) -> CmdResult<()> {
    let s = app.cameras.lock().await.remove(&peer);
    if let Some(s) = s {
        s.stop().await;
    }
    Ok(())
}

/// Plays a paired phone's sound here: audio records (core/src/audio.rs) go to the window, which
/// plays them with Web Audio. Waits while the phone asks its person.
#[tauri::command]
async fn sound_start(
    app: State<'_, Arc<App>>,
    window: tauri::WebviewWindow,
    peer: String,
    audio: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
    ended: tauri::ipc::Channel<String>,
) -> CmdResult<()> {
    let node = app.node()?;
    let old = app.sounds.lock().await.remove(&peer);
    if let Some((_, old)) = old {
        old.stop().await;
    }
    let session = node
        .open_audio(
            &peer,
            ferry_core::audio::AudioStart::default(),
            move |r| {
                let _ = audio.send(tauri::ipc::InvokeResponseBody::Raw(r.encode()));
            },
            move |why| {
                let _ = ended.send(why);
            },
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
    let label = window.label().to_string();
    let old = (app.sounds.lock().await).insert(peer, (label.clone(), session));
    if let Some((_, old)) = old {
        old.stop().await;
    }
    // closed while the phone was asking: nobody would hear it
    if app.handle.get_webview_window(&label).is_none() {
        stop_sounds(&app, &label).await;
    }
    Ok(())
}

/// Stops the sound a closed window was playing, so the phone doesn't go on capturing it.
async fn stop_sounds(app: &App, window: &str) {
    let closed: Vec<_> = {
        let mut all = app.sounds.lock().await;
        let peers: Vec<String> = (all.iter())
            .filter(|(_, (w, _))| w == window)
            .map(|(p, _)| p.clone())
            .collect();
        peers.iter().filter_map(|p| all.remove(p)).collect()
    };
    for (_, s) in closed {
        s.stop().await;
    }
}

/// Stops the phone's sound here (the phone stops capturing).
#[tauri::command]
async fn sound_stop(app: State<'_, Arc<App>>, peer: String) -> CmdResult<()> {
    let s = app.sounds.lock().await.remove(&peer);
    if let Some((_, s)) = s {
        s.stop().await;
    }
    Ok(())
}

/// The phone as a remote: whether this phone may run the commands saved here.
#[tauri::command]
fn set_command_peer(app: State<'_, Arc<App>>, peer: String, allowed: bool) -> CmdResult<()> {
    let mut s = app.settings();
    s.command_peers.retain(|p| p != &peer);
    if allowed {
        s.command_peers.push(peer);
    }
    s.save(&app.settings_path()).map_err(err)?;
    *app.settings.lock().unwrap() = s;
    Ok(())
}

/// P9: where a computer sits beside this one ("" = nowhere).
#[tauri::command]
fn set_layout(app: State<'_, Arc<App>>, peer: String, side: String) -> CmdResult<()> {
    let mut s = app.settings();
    if crate::control::parse_side(&side).is_some() {
        // one computer per edge
        s.layout.retain(|_, v| *v != side);
        s.layout.insert(peer, side);
    } else {
        s.layout.remove(&peer);
    }
    s.save(&app.settings_path()).map_err(err)?;
    *app.settings.lock().unwrap() = s;
    Ok(())
}

/// P9, S7: let `peer` use this computer's mouse and keyboard (off by default).
#[tauri::command]
fn set_remote_input(app: State<'_, Arc<App>>, peer: String, allowed: bool) -> CmdResult<()> {
    let mut s = app.settings();
    s.remote_input.retain(|p| *p != peer);
    if allowed {
        s.remote_input.push(peer);
    } else {
        app.serving.stop_all();
    }
    s.save(&app.settings_path()).map_err(err)?;
    *app.settings.lock().unwrap() = s;
    Ok(())
}

/// The window's Stop button while another computer uses this one.
#[tauri::command]
fn stop_remote_input(app: State<'_, Arc<App>>) -> usize {
    app.serving.stop_all()
}

/// Why cursor and keyboard sharing can't run here ("" when it can).
#[tauri::command]
fn control_unavailable(app: State<'_, Arc<App>>) -> String {
    match app.control.get() {
        Some(Err(e)) => e.clone(),
        _ => String::new(),
    }
}

/// P8.4: each time an Android phone connects (checked every 3 s), runs the Phone Link check once.
fn watch_phone_link(app: Arc<App>, node: Arc<Node>) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            for p in node.peers() {
                let live = node
                    .peer_session(&p.id)
                    .is_some_and(|s| s.platform == "android");
                let mut told = app.phone_link_told.lock().unwrap();
                if !live {
                    told.remove(&p.id);
                    continue;
                }
                if told.insert(p.id.clone()) {
                    drop(told);
                    let a = app.clone();
                    tauri::async_runtime::spawn(
                        async move { a.phone_link_check(p.id, p.name).await },
                    );
                }
            }
        }
    });
}

/// Instant hotspot: loads what phones shared, then every 5 s asks `ferry_core::hotspot::Watch`
/// whether to ask the phone or try joining its hotspot.
fn watch_hotspot(app: Arc<App>, node: Arc<Node>) {
    tauri::async_runtime::spawn(async move {
        if let Some(store) = app.keys.get().cloned().flatten() {
            let ids: Vec<String> = node.peers().into_iter().map(|p| p.id).collect();
            let found = tokio::task::spawn_blocking(move || {
                ids.into_iter()
                    .filter_map(|id| crate::hotspot::load(store.as_ref(), &id).map(|d| (id, d)))
                    .collect::<HashMap<_, _>>()
            })
            .await
            .unwrap_or_default();
            app.hotspots.lock().unwrap().extend(found);
        }
        let mut was_trying = false;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let online = tokio::task::spawn_blocking(crate::hotspot::online)
                .await
                .unwrap_or(true);
            // the phone: the one the person picked, else a connected one, else any
            let picked = app.hotspot_peer.lock().unwrap().clone();
            let phone = {
                let h = app.hotspots.lock().unwrap();
                picked
                    .filter(|p| h.contains_key(p))
                    .or_else(|| h.keys().find(|p| node.peer_session(p).is_some()).cloned())
                    .or_else(|| h.keys().next().cloned())
                    .and_then(|p| h.get(&p).cloned().map(|d| (p, d)))
            };
            let reachable = phone
                .as_ref()
                .is_some_and(|(p, _)| node.peer_session(p).is_some());
            let now_ms = app.started.elapsed().as_millis() as u64;
            let (step, trying) = {
                let mut w = app.hotspot_watch.lock().unwrap();
                let step = w.tick(ferry_core::hotspot::Inputs {
                    online,
                    phone_reachable: reachable,
                    has_details: phone.is_some(),
                    automatic: app.settings().instant_hotspot,
                    now_ms,
                });
                (step, w.trying(now_ms))
            };
            if trying != was_trying {
                was_trying = trying;
                let _ = app.handle.emit("hotspot", trying);
            }
            let Some((peer, details)) = phone else {
                continue;
            };
            let name = node
                .peers()
                .into_iter()
                .find(|p| p.id == peer)
                .map(|p| p.name)
                .unwrap_or_else(|| "your phone".into());
            match step {
                ferry_core::hotspot::Step::Nothing => {}
                ferry_core::hotspot::Step::AskPhone { automatic } => {
                    let ev = Event {
                        kind: Some(Kind::HotspotRequest(HotspotRequest { automatic })),
                    };
                    match node.send_event(&peer, &ev).await {
                        Ok(()) => app.notify(
                            "No internet here",
                            &format!(
                                "Asked {name} to turn on its hotspot. Ferry joins it once it's on."
                            ),
                        ),
                        Err(e) => tracing::info!("hotspot request: {e:#}"),
                    }
                }
                ferry_core::hotspot::Step::TryJoin => {
                    let busy = app.hotspot_busy.clone();
                    if busy.swap(true, Ordering::SeqCst) {
                        continue;
                    }
                    let a = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let r = tokio::task::spawn_blocking(move || crate::hotspot::join(&details))
                            .await;
                        busy.store(false, Ordering::SeqCst);
                        match r {
                            Ok(Ok(())) => {
                                a.notify(
                                    &format!("Joined {name}'s hotspot"),
                                    "Choose Leave phone hotspot in Ferry to go back to your usual Wi-Fi.",
                                );
                            }
                            Ok(Err(e)) => tracing::debug!("hotspot join: {e:#}"),
                            Err(e) => tracing::debug!("hotspot join: {e}"),
                        }
                    });
                }
            }
        }
    });
}

/// Instant hotspot: the person asked for this phone's hotspot now.
#[tauri::command]
async fn use_hotspot(app: State<'_, Arc<App>>, peer: String) -> CmdResult<()> {
    if !app.hotspots.lock().unwrap().contains_key(&peer) {
        return Err(
            "Turn on Instant hotspot for this computer in Ferry on the phone first.".into(),
        );
    }
    *app.hotspot_peer.lock().unwrap() = Some(peer);
    let now_ms = app.started.elapsed().as_millis() as u64;
    app.hotspot_watch.lock().unwrap().use_now(now_ms);
    Ok(())
}

/// Instant hotspot: back to the usual Wi-Fi.
#[tauri::command]
async fn leave_hotspot(app: State<'_, Arc<App>>) -> CmdResult<()> {
    app.hotspot_watch.lock().unwrap().left_by_hand();
    tokio::task::spawn_blocking(crate::hotspot::leave)
        .await
        .map_err(err)?;
    Ok(())
}

/// Instant hotspot: (joined now, trying to join) for the window.
#[tauri::command]
async fn hotspot_state(app: State<'_, Arc<App>>) -> CmdResult<(bool, bool)> {
    let joined = tokio::task::spawn_blocking(crate::hotspot::joined)
        .await
        .map_err(err)?;
    let now_ms = app.started.elapsed().as_millis() as u64;
    Ok((joined, app.hotspot_watch.lock().unwrap().trying(now_ms)))
}

/// Photos and scans: ask the phone for its recent photos (they come back as "photo-list").
#[tauri::command]
async fn photos_list(app: State<'_, Arc<App>>, peer: String) -> CmdResult<()> {
    let ev = Event {
        kind: Some(Kind::PhotoListRequest(PhotoListRequest {
            limit: ferry_core::photos::MAX_PHOTOS as u32,
        })),
    };
    app.node()?
        .send_event(&peer, &ev)
        .await
        .map_err(|e| format!("The phone didn't get the request. {e}"))
}

/// Photos and scans: copy these photos here (an ordinary transfer into the downloads folder).
#[tauri::command]
async fn photos_get(app: State<'_, Arc<App>>, peer: String, ids: Vec<String>) -> CmdResult<()> {
    let ids: Vec<String> = ids
        .into_iter()
        .take(ferry_core::photos::MAX_PHOTOS)
        .collect();
    let ev = Event {
        kind: Some(Kind::PhotoGet(PhotoGet { ids })),
    };
    app.node()?
        .send_event(&peer, &ev)
        .await
        .map_err(|e| format!("The phone didn't get the request. {e}"))
}

/// Photos and scans: ask the phone to take a photo or scan a document for this computer.
/// `time`: the window's local time ("18.20.31"), for the file name.
#[tauri::command]
async fn capture(
    app: State<'_, Arc<App>>,
    peer: String,
    scan: bool,
    time: String,
) -> CmdResult<String> {
    let node = app.node()?;
    let phone = (node.peers().into_iter())
        .find(|p| p.id == peer)
        .map(|p| p.name)
        .unwrap_or_else(|| "phone".into());
    let time: String = time
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .take(12)
        .collect();
    let name = ferry_core::photos::capture_name(scan, &phone, &time);
    let id = hex::encode(rand::random::<[u8; 8]>());
    let kind = if scan {
        capture_request::Kind::Scan
    } else {
        capture_request::Kind::Photo
    };
    let ev = Event {
        kind: Some(Kind::CaptureRequest(CaptureRequest {
            kind: kind as i32,
            id: id.clone(),
            name: name.clone(),
        })),
    };
    node.send_event(&peer, &ev)
        .await
        .map_err(|e| format!("The phone didn't get the request. {e}"))?;
    (app.captures.lock().unwrap()).push(logic::Capture {
        peer,
        name,
        id,
        at: std::time::Instant::now(),
    });
    Ok(if scan {
        format!("Scan the document on {phone}. It opens here when it arrives.")
    } else {
        format!("Take the photo on {phone}. It opens here when it arrives.")
    })
}

/// Unlocking with the phone: loads the enrolled phone and, on Linux, listens for the lock screen.
async fn start_unlock(app: &Arc<App>, node: &Arc<Node>) {
    if let Some(store) = app.keys.get().cloned().flatten() {
        let e = tokio::task::spawn_blocking(move || crate::unlock::load(store.as_ref()))
            .await
            .ok()
            .flatten();
        if let Some(e) = e {
            let id = node.device_id();
            let since = app.unlock_session_start();
            *app.unlock_gate.lock().unwrap() = Some(ferry_core::unlock::Gate::new(
                &id,
                &e.phone,
                e.key.clone(),
                since,
            ));
            *app.unlock_phone.lock().unwrap() = Some(e);
        }
    }
    #[cfg(target_os = "linux")]
    {
        let weak = Arc::downgrade(app);
        crate::screenlock::on_unlocked(Box::new(move || {
            if let Some(a) = weak.upgrade() {
                a.screen_unlocked();
            }
        }));
        let a = app.clone();
        let try_unlock: crate::unlock::socket::TryFn = Arc::new(move |account| {
            let a = a.clone();
            Box::pin(async move { a.try_unlock(account).await })
        });
        tauri::async_runtime::spawn(crate::unlock::socket::serve(try_unlock));
    }
}

/// Unlocking with the phone, for the settings: (available here, the phone's name, its code).
#[tauri::command]
fn unlock_state(app: State<'_, Arc<App>>) -> (bool, Option<String>, Option<String>) {
    let e = app.unlock_phone.lock().unwrap().clone();
    let name = e.as_ref().map(|e| {
        (app.node
            .get()
            .map(|n| n.peers())
            .unwrap_or_default()
            .into_iter())
        .find(|p| p.id == e.phone)
        .map(|p| p.name)
        .unwrap_or_else(|| "A phone".into())
    });
    let code = e.map(|e| ferry_core::unlock::code(&e.key));
    (cfg!(target_os = "linux"), name, code)
}

/// Unlocking with the phone: stop using the enrolled phone.
#[tauri::command]
fn unlock_forget(app: State<'_, Arc<App>>) {
    app.set_unlock_phone(None);
}

/// Calls `network_changed` when this computer's addresses change (T6), checked every 5 s.
fn watch_network(node: Arc<Node>) {
    tauri::async_runtime::spawn(async move {
        let mut last: BTreeSet<SocketAddr> = node.local_addrs().into_iter().collect();
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let now: BTreeSet<SocketAddr> = node.local_addrs().into_iter().collect();
            if now != last {
                last = now;
                node.network_changed(None).await;
            }
        }
    });
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Computer".into())
}

/// The tray menu: Open, Continue on each device, Check for Updates (or the update found), Quit.
fn tray_menu(
    h: &AppHandle,
    peers: &[(String, String)],
    update: Option<&str>,
) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(h)?;
    menu.append(&MenuItem::with_id(
        h,
        "open",
        "Open Ferry",
        true,
        None::<&str>,
    )?)?;
    if !peers.is_empty() {
        menu.append(&PredefinedMenuItem::separator(h)?)?;
    }
    for (id, name) in peers {
        menu.append(&MenuItem::with_id(
            h,
            format!("continue:{id}"),
            format!("Continue on {name}"),
            true,
            None::<&str>,
        )?)?;
    }
    menu.append(&PredefinedMenuItem::separator(h)?)?;
    let label = match update {
        Some(v) => format!("Update to Ferry {v}…"),
        None => "Check for Updates…".to_string(),
    };
    menu.append(&MenuItem::with_id(h, "updates", label, true, None::<&str>)?)?;
    menu.append(&MenuItem::with_id(
        h,
        "quit",
        "Quit Ferry",
        true,
        None::<&str>,
    )?)?;
    Ok(menu)
}

fn tray(handle: &AppHandle, app: &Arc<App>) -> tauri::Result<()> {
    let menu = tray_menu(handle, &[], None)?;
    let a = app.clone();
    let tray = TrayIconBuilder::with_id("ferry")
        .tooltip("Ferry")
        .icon(handle.default_window_icon().cloned().expect("app icon"))
        .menu(&menu)
        .on_menu_event(move |h, e| match e.id.as_ref() {
            "open" => show_window(h),
            "quit" => h.exit(0),
            "updates" => {
                let a = a.clone();
                tauri::async_runtime::spawn(async move { check_and_tell(&a).await });
            }
            id if id.starts_with("continue:") => {
                let peer = id.trim_start_matches("continue:").to_string();
                let a = a.clone();
                tauri::async_runtime::spawn(async move {
                    match continue_on_peer(&a, &peer).await {
                        Ok(said) => a.notify("Ferry", &said),
                        Err(e) => a.notify("Ferry", &e),
                    }
                });
            }
            _ => {}
        })
        .build(handle)?;
    // rebuild the menu as devices come and go, and when a check finds a new version
    let (h, a) = (handle.clone(), app.clone());
    tauri::async_runtime::spawn(async move {
        let mut shown: (Vec<(String, String)>, Option<String>) = (Vec::new(), None);
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let peers: Vec<(String, String)> = match a.node() {
                Ok(node) => node.peers().into_iter().map(|p| (p.id, p.name)).collect(),
                Err(_) => Vec::new(),
            };
            let update = a.update_found().and_then(|u| u.latest);
            if (&peers, &update) == (&shown.0, &shown.1) {
                continue;
            }
            shown = (peers, update);
            match tray_menu(&h, &shown.0, shown.1.as_deref()) {
                Ok(m) => {
                    let _ = tray.set_menu(Some(m));
                }
                Err(e) => tracing::warn!("tray menu: {e}"),
            }
        }
    });
    Ok(())
}

// --- Check for Updates ---

impl App {
    fn update_found(&self) -> Option<UpdateInfo> {
        self.update.lock().unwrap().clone()
    }

    /// Asks GitHub and remembers a newer version for the tray and the window.
    async fn check_updates(&self) -> Result<UpdateInfo, String> {
        let info = updates::check().await?;
        *self.update.lock().unwrap() = info.newer.then(|| info.clone());
        Ok(info)
    }

    /// Opens the release page of the version found (only ever a page of Ferry's own releases).
    fn open_update_page(&self) {
        let url = self
            .update_found()
            .map(|u| u.url)
            .unwrap_or_else(|| updates::RELEASES_PAGE.to_string());
        if let Err(e) = self.handle.opener().open_url(&url, None::<&str>) {
            tracing::warn!("open release page: {e}");
        }
    }
}

/// The tray's Check for Updates…: the answer in a dialog, with Download when there's a new version.
async fn check_and_tell(app: &Arc<App>) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    let result = app.check_updates().await;
    let dialog = app.handle.dialog();
    match result {
        Ok(info) => {
            let (title, text, offer) = updates::describe(&info);
            let d = dialog.message(text).title(title);
            if offer {
                let a = app.clone();
                d.kind(MessageDialogKind::Info)
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        "Download".into(),
                        "Later".into(),
                    ))
                    .show(move |download| {
                        if download {
                            a.open_update_page();
                        }
                    });
            } else {
                d.kind(MessageDialogKind::Info).show(|_| {});
            }
        }
        Err(e) => dialog
            .message(e)
            .title("Couldn't check for updates")
            .kind(MessageDialogKind::Warning)
            .show(|_| {}),
    }
}

/// The daily check (Settings → Check for updates automatically): a notification once per new version.
async fn check_updates_daily(app: Arc<App>) {
    tokio::time::sleep(updates::FIRST_CHECK_AFTER).await;
    let mut told: Option<String> = None;
    loop {
        if app.settings().auto_update_check {
            match app.check_updates().await {
                Ok(UpdateInfo {
                    newer: true,
                    latest: Some(v),
                    ..
                }) if told.as_ref() != Some(&v) => {
                    app.notify(
                        &format!("Ferry {v} is available"),
                        "Choose Update to Ferry in the tray menu, or open Ferry's Settings, to download it.",
                    );
                    let _ = app.handle.emit("update-found", app.update_found());
                    told = Some(v);
                }
                Ok(_) => {}
                Err(e) => tracing::info!("update check: {e}"),
            }
        }
        tokio::time::sleep(updates::CHECK_EVERY).await;
    }
}

#[tauri::command]
fn app_version() -> &'static str {
    updates::CURRENT
}

#[tauri::command]
async fn check_updates(app: State<'_, Arc<App>>) -> CmdResult<UpdateInfo> {
    app.check_updates().await
}

#[tauri::command]
fn update_found(app: State<'_, Arc<App>>) -> Option<UpdateInfo> {
    app.update_found()
}

#[tauri::command]
fn open_update(app: State<'_, Arc<App>>) {
    app.open_update_page();
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,iroh=warn".into()),
        )
        .init();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|t| {
            let handle = t.handle().clone();
            let data_dir = t.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            crate::logic::keep_private(&data_dir); // keys, paired devices, saved commands
            let settings = Settings::load(&data_dir.join("settings.json"));
            let app = Arc::new(App {
                handle: handle.clone(),
                node: OnceLock::new(),
                data_dir,
                settings: Mutex::new(settings),
                transfers: Mutex::default(),
                prompts: Mutex::default(),
                next_prompt: AtomicU64::new(1),
                clip: Clip::new(),
                status: Mutex::new("Starting…".into()),
                phone_link_told: Mutex::default(),
                control: OnceLock::new(),
                serving: Arc::default(),
                remotes: Default::default(),
                cameras: Default::default(),
                update: Mutex::default(),
                phones: Mutex::default(),
                dnd: Mutex::default(),
                shown: Mutex::default(),
                sounds: Default::default(),
                keys: OnceLock::new(),
                hotspots: Mutex::default(),
                hotspot_watch: Mutex::default(),
                hotspot_peer: Mutex::default(),
                hotspot_busy: Arc::default(),
                started: std::time::Instant::now(),
                captures: Mutex::default(),
                senders: Mutex::default(),
                unlock_phone: Mutex::default(),
                unlock_gate: Mutex::default(),
                unlock_clock: crate::unlock::Clock::default(),
                unlock_ours: Mutex::default(),
                unlock_wait: Mutex::default(),
            });
            t.manage(app.clone());
            if let Err(e) = tray(&handle, &app) {
                tracing::warn!("no tray icon: {e}");
            }
            tauri::async_runtime::spawn(check_updates_daily(app.clone()));
            // clipboard sync (P6.4)
            let (a1, a2) = (app.clone(), app.clone());
            app.clip.watch(
                move || a1.settings().clipboard_sync && a1.node.get().is_some(),
                move |text| {
                    let a = a2.clone();
                    tauri::async_runtime::spawn(async move {
                        a.to_connected(Event {
                            kind: Some(Kind::ClipboardItem(logic::clipboard_item(text, false))),
                        })
                        .await;
                    });
                },
            );
            let a = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = start_node(a.clone()).await {
                    tracing::error!("node failed to start: {e:#}");
                    *a.status.lock().unwrap() = format!("Ferry couldn't start: {e:#}");
                    let _ = a.handle.emit("status", a.status.lock().unwrap().clone());
                }
            });
            Ok(())
        })
        .on_window_event(|w, e| {
            // closing a camera window ends its session (the phone's camera turns off)
            if w.label().starts_with("camera-")
                && let tauri::WindowEvent::Destroyed = e
            {
                let app = w.state::<Arc<App>>().inner().clone();
                let prefix = w.label().trim_start_matches("camera-").to_string();
                tauri::async_runtime::spawn(async move {
                    let peers: Vec<String> = (app.cameras.lock().await.keys())
                        .filter(|p| p.starts_with(&prefix))
                        .cloned()
                        .collect();
                    for p in peers {
                        let s = app.cameras.lock().await.remove(&p);
                        if let Some(s) = s {
                            s.stop().await;
                        }
                    }
                });
            }
            // closing a viewer ends its remote session (and turns wireless debugging off)
            if w.label().starts_with("remote-") {
                if let tauri::WindowEvent::Destroyed = e {
                    let app = w.state::<Arc<App>>().inner().clone();
                    let label = w.label().to_string();
                    let prefix = label.trim_start_matches("remote-").to_string();
                    tauri::async_runtime::spawn(async move {
                        stop_sounds(&app, &label).await;
                        let peers: Vec<String> = (app.remotes.lock().await.keys())
                            .filter(|p| p.starts_with(&prefix))
                            .cloned()
                            .collect();
                        for p in peers {
                            if let Some(r) = app.remotes.lock().await.remove(&p) {
                                r.stop().await;
                            }
                        }
                    });
                }
                return;
            }
            // closing the window keeps Ferry running in the tray
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            status,
            app_version,
            check_updates,
            update_found,
            open_update,
            device_name,
            peers,
            unlock_state,
            unlock_forget,
            use_hotspot,
            leave_hotspot,
            hotspot_state,
            photos_list,
            photos_get,
            capture,
            new_ticket,
            cancel_ticket,
            start_code,
            stop_code,
            pairing_devices,
            pair_code,
            pair_ticket,
            forget,
            send_files,
            cancel_transfer,
            transfers,
            answer,
            get_settings,
            set_settings,
            download_dir,
            continue_on,
            sms_threads,
            sms_messages,
            sms_send,
            copy_code,
            call_command,
            call_reply,
            set_phone_link,
            set_layout,
            set_remote_input,
            stop_remote_input,
            control_unavailable,
            open_remote,
            remote_start,
            remote_input,
            remote_stop,
            open_camera,
            camera_start,
            camera_keyframe,
            camera_stop,
            phone_state,
            notification_action,
            notification_dismiss,
            media,
            ring,
            set_phone_dnd,
            dnd_mechanism,
            fs_list,
            fs_get,
            sound_start,
            sound_stop,
            drop_open,
            drop_close,
            drop_window,
            drop_share,
            drop_targets,
            drop_send,
            set_command_peer,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Ferry");
}
