//! The Tauri side: starts the node, answers the window's commands, keeps the tray menu.

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ferry_core::file::FileEvent;
use ferry_core::node::{LocalLink, Node, NodeConfig, Notice};
use ferry_core::proto::{
    Clipboard, Event, Link, SmsMarkRead, SmsMessagesRequest, SmsSend, SmsThreadsRequest,
    event::Kind,
};
use serde::Serialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::oneshot;

use crate::clip::Clip;
use crate::logic::{self, Settings, Transfers};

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
            .body(body)
            .show();
        if let Err(e) = r {
            tracing::debug!("notification: {e}");
        }
    }

    fn file_event(&self, e: FileEvent) {
        if self.transfers.lock().unwrap().apply(&e) {
            let _ = self
                .handle
                .emit("transfers", self.transfers.lock().unwrap().rows());
        }
    }

    /// Events from paired devices.
    fn event(&self, peer: String, ev: Event) {
        let s = self.settings();
        match ev.kind {
            Some(Kind::Clipboard(c)) if s.clipboard_sync => self.clip.set(&c.text),
            Some(Kind::Link(l)) if s.open_links && logic::safe_to_open(&l.url) => {
                if let Err(e) = self.handle.opener().open_url(&l.url, None::<&str>) {
                    tracing::warn!("open link: {e}");
                }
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
            Some(Kind::Notification(n)) if s.phone_notifications => {
                if let Some((summary, body)) =
                    logic::notification_text(&n.app_name, &n.title, &n.text)
                {
                    self.notify(&summary, &body);
                }
            }
            other => {
                tracing::debug!(peer = %&peer[..peer.len().min(10)], "event not shown here: {other:?}")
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
            Notice::PresenceChanged => {}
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
            PeerView {
                connected: s.is_some(),
                phone: platform == "android",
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
                "Codes Match",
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
    app.node()?.forget_peer(&id).map_err(err)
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
fn set_settings(app: State<'_, Arc<App>>, settings: Settings) -> CmdResult<()> {
    settings.save(&app.settings_path()).map_err(err)?;
    *app.settings.lock().unwrap() = settings;
    Ok(())
}

#[tauri::command]
fn download_dir(app: State<'_, Arc<App>>) -> String {
    download_folder(&app.settings()).display().to_string()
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
                kind: Some(Kind::Clipboard(Clipboard { text })),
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

fn download_folder(s: &Settings) -> PathBuf {
    s.download_dir.clone().unwrap_or_else(|| {
        directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|d| d.join("Ferry")))
            .unwrap_or_else(|| std::env::temp_dir().join("Ferry"))
    })
}

// --- start ---

async fn start_node(app: Arc<App>) -> anyhow::Result<()> {
    let s = app.settings();
    let dl = download_folder(&s);
    std::fs::create_dir_all(&dl)?;
    let (a1, a2, a3, a4) = (app.clone(), app.clone(), app.clone(), app.clone());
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
                    "Codes Match",
                    "Doesn't Match",
                )
                .await
            })
        }),
        on_event: Arc::new(move |peer, ev| a3.event(peer, ev)),
        on_screen: Arc::new(|_, _| {}),
        device: Default::default(),
        key_store: crate::keys::store(),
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

fn tray(handle: &AppHandle, app: &Arc<App>) -> tauri::Result<()> {
    let open = MenuItem::with_id(handle, "open", "Open Ferry", true, None::<&str>)?;
    let quit = MenuItem::with_id(handle, "quit", "Quit Ferry", true, None::<&str>)?;
    let menu = Menu::with_items(
        handle,
        &[&open, &PredefinedMenuItem::separator(handle)?, &quit],
    )?;
    let a = app.clone();
    let tray = TrayIconBuilder::with_id("ferry")
        .tooltip("Ferry")
        .icon(handle.default_window_icon().cloned().expect("app icon"))
        .menu(&menu)
        .on_menu_event(move |h, e| match e.id.as_ref() {
            "open" => show_window(h),
            "quit" => h.exit(0),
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
    // rebuild "Continue on <device>" items as devices come and go
    let (h, a) = (handle.clone(), app.clone());
    tauri::async_runtime::spawn(async move {
        let mut shown: Vec<(String, String)> = Vec::new();
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let Ok(node) = a.node() else { continue };
            let peers: Vec<(String, String)> =
                node.peers().into_iter().map(|p| (p.id, p.name)).collect();
            if peers == shown {
                continue;
            }
            shown = peers;
            let r = (|| -> tauri::Result<Menu<tauri::Wry>> {
                let menu = Menu::new(&h)?;
                menu.append(&MenuItem::with_id(
                    &h,
                    "open",
                    "Open Ferry",
                    true,
                    None::<&str>,
                )?)?;
                if !shown.is_empty() {
                    menu.append(&PredefinedMenuItem::separator(&h)?)?;
                }
                for (id, name) in &shown {
                    menu.append(&MenuItem::with_id(
                        &h,
                        format!("continue:{id}"),
                        format!("Continue on {name}"),
                        true,
                        None::<&str>,
                    )?)?;
                }
                menu.append(&PredefinedMenuItem::separator(&h)?)?;
                menu.append(&MenuItem::with_id(
                    &h,
                    "quit",
                    "Quit Ferry",
                    true,
                    None::<&str>,
                )?)?;
                Ok(menu)
            })();
            match r {
                Ok(m) => {
                    let _ = tray.set_menu(Some(m));
                }
                Err(e) => tracing::warn!("tray menu: {e}"),
            }
        }
    });
    Ok(())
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
            });
            t.manage(app.clone());
            if let Err(e) = tray(&handle, &app) {
                tracing::warn!("no tray icon: {e}");
            }
            // clipboard sync (P6.4)
            let (a1, a2) = (app.clone(), app.clone());
            app.clip.watch(
                move || a1.settings().clipboard_sync && a1.node.get().is_some(),
                move |text| {
                    let a = a2.clone();
                    tauri::async_runtime::spawn(async move {
                        a.to_connected(Event {
                            kind: Some(Kind::Clipboard(Clipboard { text })),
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
            // closing the window keeps Ferry running in the tray
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            status,
            device_name,
            peers,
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
        ])
        .run(tauri::generate_context!())
        .expect("error while running Ferry");
}
