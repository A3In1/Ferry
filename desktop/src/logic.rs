//! The desktop app's rules, kept free of Tauri and the OS so they can be tested anywhere.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ferry_core::file::FileEvent;
use serde::{Deserialize, Serialize};

/// Asks the person whether to leave Wi-Fi for a direct link: (peer id, peer name, bytes,
/// purpose) → allowed.
pub type AskFn = std::sync::Arc<
    dyn Fn(
            String,
            String,
            u64,
            ferry_core::upgrade::Purpose,
        ) -> ferry_core::upgrade::BoxFuture<'static, bool>
        + Send
        + Sync,
>;

/// The temporary Wi-Fi profile a joiner makes (Windows `netsh wlan`, WLAN profile XML).
pub fn wlan_profile(ssid: &str, passphrase: &str) -> String {
    wlan_profile_for(DIRECT_PROFILE, ssid, passphrase)
}

/// A manual (never auto-connect) WLAN profile named `name`: WPA2-Personal, or open when
/// `passphrase` is empty.
pub fn wlan_profile_for(name: &str, ssid: &str, passphrase: &str) -> String {
    fn esc(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }
    let security = if passphrase.is_empty() {
        "<authEncryption><authentication>open</authentication><encryption>none</encryption><useOneX>false</useOneX></authEncryption>".to_string()
    } else {
        format!(
            "<authEncryption><authentication>WPA2PSK</authentication><encryption>AES</encryption><useOneX>false</useOneX></authEncryption>
    <sharedKey><keyType>passPhrase</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>",
            esc(passphrase)
        )
    };
    format!(
        r#"<?xml version="1.0"?>
<WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1">
  <name>{name}</name>
  <SSIDConfig><SSID><name>{ssid}</name></SSID></SSIDConfig>
  <connectionType>ESS</connectionType>
  <connectionMode>manual</connectionMode>
  <MSM><security>
    {security}
  </security></MSM>
</WLANProfile>
"#,
        name = esc(name),
        ssid = esc(ssid),
    )
}

/// Instant hotspot on Linux: online by NetworkManager's `State` and `Connectivity`
/// (NM_STATE_CONNECTED_GLOBAL = 70; with connectivity checking off, `Connectivity` is
/// UNKNOWN = 0 and a site connection, 60, counts).
pub fn nm_online(state: u32, connectivity: u32) -> bool {
    state >= 70 || (connectivity == 0 && state >= 60)
}

/// Instant hotspot on Windows: `netsh wlan show interfaces` says the interface is connected
/// with the profile `name`.
pub fn netsh_profile_in_use(out: &str, name: &str) -> bool {
    let mut connected = false;
    for line in out.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if k == "State" {
            connected = v == "connected";
        }
        if k == "Profile" && connected && v == name {
            return true;
        }
    }
    false
}

/// Standard base64, for the photo previews the window shows as `data:` URLs.
pub fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= c.len() {
                out.push(T[(n >> shift) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Photos and scans: one of the phone's recent photos as the window shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PhotoView {
    pub id: String,
    pub name: String,
    pub taken_ms: i64,
    pub size: u64,
    /// A `data:image/jpeg` URL, or "" without a preview.
    pub preview: String,
}

pub fn photo_view(p: &ferry_core::proto::Photo) -> PhotoView {
    PhotoView {
        id: p.id.clone(),
        name: p.name.clone(),
        taken_ms: p.taken_ms,
        size: p.size,
        preview: if p.preview.is_empty() {
            String::new()
        } else {
            format!("data:image/jpeg;base64,{}", base64(&p.preview))
        },
    }
}

/// The name of the temporary Wi-Fi profile on every desktop.
pub const DIRECT_PROFILE: &str = "Ferry direct link";

/// What the person chose in Settings; saved as `settings.json` in the data folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Where received files go; `None` = the Downloads folder.
    pub download_dir: Option<PathBuf>,
    /// Copying text here sends it to paired devices that are connected, and theirs comes here.
    pub clipboard_sync: bool,
    /// Show the phone's notifications here. Off by default on Windows, where Phone Link does it.
    pub phone_notifications: bool,
    /// Instant hotspot: when the internet drops, ask the phone that shared its hotspot to turn
    /// it on, and join it. Off until the person turns it on.
    pub instant_hotspot: bool,
    /// Unlocking this computer's lock screen with the phone (Linux). Off until turned on.
    pub unlock: bool,
    /// Links sent from a phone open in the browser.
    pub open_links: bool,
    /// Devices whose direct Wi-Fi link may start without asking ("Always for this device").
    pub direct_always: Vec<String>,
    /// P8.4 (Windows): the answer to "Do you use Phone Link with this phone?", per phone.
    pub phone_link: HashMap<String, bool>,
    /// P9, S7: devices allowed to use this computer's mouse and keyboard (none by default).
    pub remote_input: Vec<String>,
    /// P9: where each paired computer sits beside this one ("left", "right", "above", "below").
    pub layout: HashMap<String, String>,
    /// Look for a new version of Ferry once a day (on by default, like the Mac app).
    pub auto_update_check: bool,
    /// Do Not Disturb follows the phone's, and the phone follows this computer's (off by default).
    pub dnd_sync: bool,
    /// The phone as a remote: commands the person saved here, which allowed phones can run.
    pub commands: Vec<SavedCommand>,
    /// Phones allowed to run them (none by default).
    pub command_peers: Vec<String>,
}

/// A command saved on this computer: the phone sees only its name and runs it by id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedCommand {
    pub id: String,
    pub name: String,
    /// Run by the system shell (`sh -c` on Linux, `cmd /C` on Windows), as this user.
    pub command: String,
}

/// What the phone may know about the saved commands (never the command lines).
pub fn command_list(s: &Settings, peer: &str) -> ferry_core::proto::CommandList {
    if !s.command_peers.iter().any(|p| p == peer) {
        return ferry_core::proto::CommandList {
            commands: vec![],
            note: "Allow this phone to run commands in Ferry on the computer.".into(),
        };
    }
    ferry_core::proto::CommandList {
        commands: s
            .commands
            .iter()
            .map(|c| ferry_core::proto::SavedCommand {
                id: c.id.clone(),
                name: c.name.clone(),
            })
            .collect(),
        note: if s.commands.is_empty() {
            "Save commands under Settings in Ferry on the computer.".into()
        } else {
            String::new()
        },
    }
}

/// The saved command a phone may run by `id`: only an allowed phone, only a saved command.
pub fn command_to_run<'a>(s: &'a Settings, peer: &str, id: &str) -> Option<&'a SavedCommand> {
    if !s.command_peers.iter().any(|p| p == peer) {
        return None;
    }
    s.commands
        .iter()
        .find(|c| c.id == id && !c.command.trim().is_empty())
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: None,
            clipboard_sync: true,
            phone_notifications: !cfg!(windows),
            instant_hotspot: false,
            unlock: false,
            open_links: true,
            direct_always: Vec::new(),
            phone_link: HashMap::new(),
            remote_input: Vec::new(),
            layout: HashMap::new(),
            auto_update_check: true,
            dnd_sync: false,
            commands: Vec::new(),
            command_peers: Vec::new(),
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Atomic replace, like the core's trust store. Readable by this user only: saved commands
    /// can hold tokens.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("json.tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new();
        f.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut f, 0o600);
        std::io::Write::write_all(&mut f.open(&tmp)?, &serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, path)
    }

    /// Drops everything allowed or chosen for `peer`: forgotten and paired again, it starts with
    /// nothing allowed. True if it could use the mouse and keyboard here.
    pub fn forget(&mut self, peer: &str) -> bool {
        let controlled = self.remote_input.iter().any(|p| p == peer);
        self.remote_input.retain(|p| p != peer);
        self.command_peers.retain(|p| p != peer);
        self.direct_always.retain(|p| p != peer);
        self.phone_link.remove(peer);
        self.layout.remove(peer);
        controlled
    }
}

/// A photo or scan asked of a phone and not here yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Capture {
    pub peer: String,
    pub name: String,
    /// The request's id, which the phone names when it gives up.
    pub id: String,
    pub at: std::time::Instant,
}

/// Whether `saved`, just received from `from`, is a photo or scan asked of that same phone; if
/// so it is no longer waited for. Another device can't have a file opened by using the name.
pub fn take_capture(waiting: &mut Vec<Capture>, from: &str, saved: &str) -> bool {
    let wait = std::time::Duration::from_secs(ferry_core::photos::CAPTURE_WAIT_S);
    waiting.retain(|c| c.at.elapsed() < wait);
    let i = waiting
        .iter()
        .position(|c| c.peer == from && ferry_core::photos::is_capture(saved, &c.name));
    i.map(|i| waiting.remove(i)).is_some()
}

/// An event's kind for the log ("Clipboard"), never what it holds.
pub fn kind_name(kind: &Option<ferry_core::proto::event::Kind>) -> String {
    let all = format!("{kind:?}");
    let name = all.strip_prefix("Some(").unwrap_or(&all);
    name.split(['(', ' ', ')']).next().unwrap_or("").into()
}

/// Keeps clipboard sync from bouncing: text that arrived from a peer isn't sent back out, and
/// the same text isn't sent twice in a row.
#[derive(Debug, Default)]
pub struct ClipEcho {
    last: Option<blake3::Hash>,
}

impl ClipEcho {
    /// Text we just put on the clipboard for a peer.
    pub fn received(&mut self, text: &str) {
        self.last = Some(blake3::hash(text.as_bytes()));
    }

    /// The clipboard now holds `text`: send it?
    pub fn should_send(&mut self, text: &str) -> bool {
        if text.trim().is_empty() || text.len() > MAX_CLIP {
            return false;
        }
        let h = blake3::hash(text.as_bytes());
        if self.last == Some(h) {
            return false;
        }
        self.last = Some(h);
        true
    }
}

/// Clipboard text larger than this isn't synced (the event limit is 1 MiB).
pub const MAX_CLIP: usize = 256 << 10;

/// `text` if it is one web link, nothing else (what "Continue on" sends).
pub fn web_link(text: &str) -> Option<String> {
    let t = text.trim();
    let ok = (t.starts_with("https://") || t.starts_with("http://"))
        && !t.contains(char::is_whitespace)
        && t.len() > "https://".len()
        && t.len() <= 8 << 10;
    ok.then(|| t.to_string())
}

/// A link from a peer may only open in the browser if it is http(s).
pub fn safe_to_open(url: &str) -> bool {
    web_link(url).is_some()
}

/// One row in the window's transfer list.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TransferRow {
    pub id: String,
    pub outgoing: bool,
    pub title: String,
    pub done: u64,
    pub total: u64,
    /// "running", "done", "failed" or "cancelled"
    pub state: String,
    pub detail: String,
    /// Received: the folder or file to show.
    pub saved: Option<PathBuf>,
}

/// Transfers as the window shows them, newest first, built from the core's file events.
#[derive(Debug, Default)]
pub struct Transfers {
    rows: Vec<TransferRow>,
    /// per transfer: bytes done per file index
    parts: HashMap<String, HashMap<u32, u64>>,
}

const KEEP_ROWS: usize = 20;

fn names_title(verb: &str, names: &[String]) -> String {
    match names {
        [] => format!("{verb} files"),
        [one] => format!("{verb} {one}"),
        [first, rest @ ..] => format!("{verb} {first} and {} more", rest.len()),
    }
}

impl Transfers {
    pub fn rows(&self) -> Vec<TransferRow> {
        self.rows.clone()
    }

    fn row(&mut self, id: &str) -> Option<&mut TransferRow> {
        self.rows.iter_mut().find(|r| r.id == id)
    }

    fn start(&mut self, row: TransferRow) {
        self.rows.retain(|r| r.id != row.id);
        self.rows.insert(0, row);
        self.rows.truncate(KEEP_ROWS);
    }

    /// Applies one core event; true if the list changed.
    pub fn apply(&mut self, e: &FileEvent) -> bool {
        match e {
            FileEvent::Offered {
                transfer_id,
                names,
                total_bytes,
                ..
            }
            | FileEvent::Sending {
                transfer_id,
                names,
                total_bytes,
            } => {
                let outgoing = matches!(e, FileEvent::Sending { .. });
                self.start(TransferRow {
                    id: hex::encode(transfer_id),
                    outgoing,
                    title: names_title(if outgoing { "Sending" } else { "Receiving" }, names),
                    done: 0,
                    total: *total_bytes,
                    state: "running".into(),
                    detail: String::new(),
                    saved: None,
                });
            }
            FileEvent::Progress {
                transfer_id,
                index,
                done,
                ..
            } => {
                let id = hex::encode(transfer_id);
                let parts = self.parts.entry(id.clone()).or_default();
                parts.insert(*index, *done);
                let sum: u64 = parts.values().sum();
                let Some(r) = self.row(&id) else { return false };
                r.done = sum.min(r.total.max(sum));
            }
            FileEvent::Saved {
                transfer_id, path, ..
            } => {
                let id = hex::encode(transfer_id);
                let Some(r) = self.row(&id) else { return false };
                r.saved = Some(path.clone());
                if r.done >= r.total {
                    r.state = "done".into();
                }
            }
            FileEvent::Failed {
                transfer_id, error, ..
            } => {
                let id = hex::encode(transfer_id);
                let Some(r) = self.row(&id) else { return false };
                r.state = "failed".into();
                r.detail = error.clone();
            }
            FileEvent::Cancelled {
                transfer_id,
                by_peer,
            } => {
                let id = hex::encode(transfer_id);
                let Some(r) = self.row(&id) else { return false };
                r.state = "cancelled".into();
                r.detail = if *by_peer {
                    "Cancelled on the other device".into()
                } else {
                    "Cancelled".into()
                };
            }
        }
        true
    }

    /// A send finished (the core's report): mark the row done or failed.
    pub fn finished(&mut self, id: &str, result: Result<u64, String>) {
        let Some(r) = self.row(id) else { return };
        match result {
            Ok(bytes) => {
                r.state = "done".into();
                r.done = bytes.max(r.done);
                r.detail = format!("Sent {}", human_bytes(bytes));
            }
            Err(e) if r.state == "cancelled" => {
                let _ = e;
            }
            Err(e) => {
                r.state = "failed".into();
                r.detail = e;
            }
        }
        self.parts.remove(id);
    }
}

/// "2.1 GB", "340 KB", "12 bytes" (decimal units, like Finder and Files).
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if n < 1000 {
        return format!("{n} bytes");
    }
    let mut v = n as f64 / 1000.0;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// The question before leaving Wi-Fi for a direct link (Linux joins like a Mac).
pub fn direct_prompt(peer: &str, bytes: u64, purpose: &str) -> String {
    let what = match purpose {
        "screen" => format!("for a faster screen link with {peer}"),
        "camera" => format!("to use {peer} as a camera"),
        _ if bytes > 0 => format!("to receive {} from {peer}", human_bytes(bytes)),
        _ => format!("for a faster link with {peer}"),
    };
    format!(
        "This computer will leave its Wi-Fi {what}. It reconnects when the transfer ends, and has \
         no internet while it's on {peer}'s network."
    )
}

/// What a phone notification shows here: (summary, body), or `None` for an empty one.
pub fn notification_text(app: &str, title: &str, text: &str) -> Option<(String, String)> {
    let summary = match (app.trim(), title.trim()) {
        ("", "") => return None,
        (a, "") => a.to_string(),
        ("", t) => t.to_string(),
        (a, t) => format!("{t} ({a})"),
    };
    Some((summary, text.trim().to_string()))
}

/// Text for a Linux notification's body. Notification servers read the body as markup (`<b>`,
/// `<a href>`, `<img src>`), and a phone notification or text can carry anyone's words, so they
/// are escaped to show as typed.
pub fn notification_body(text: &str) -> String {
    if cfg!(target_os = "linux") {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    } else {
        text.to_string()
    }
}

/// A conversation in the Texts panel.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThreadView {
    pub id: i64,
    /// Contact name, else the number.
    pub who: String,
    pub address: String,
    pub snippet: String,
    pub date_ms: i64,
    pub unread: i32,
}

/// One text in a conversation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TextView {
    pub id: i64,
    pub body: String,
    pub date_ms: i64,
    pub outgoing: bool,
}

pub fn thread_view(t: &ferry_core::proto::SmsThread) -> ThreadView {
    ThreadView {
        id: t.thread_id,
        who: if t.name.trim().is_empty() {
            t.address.clone()
        } else {
            t.name.clone()
        },
        address: t.address.clone(),
        snippet: t.snippet.clone(),
        date_ms: t.date_ms,
        unread: t.unread,
    }
}

pub fn text_view(m: &ferry_core::proto::SmsMessage) -> TextView {
    TextView {
        id: m.id,
        body: m.body.clone(),
        date_ms: m.date_ms,
        outgoing: m.outgoing,
    }
}

/// A reply must have text and fit one event; the phone splits long texts itself.
/// The end of "… wasn't sent." when the phone can't be reached, for the window's note.
pub fn reach_error(e: &anyhow::Error) -> String {
    let t = format!("{e:#}");
    if t.contains("not a paired device") {
        "It isn't paired any more.".into()
    } else {
        "Make sure the phone is nearby with Ferry running, then try again.".into()
    }
}

/// P13.3: the question for an offer from a device that isn't paired.
pub fn drop_question(o: &ferry_core::drop::DropOffer) -> (String, String) {
    let what = match o.files.as_slice() {
        [one] => format!("“{}” ({})", one.name, human_bytes(o.total)),
        many => format!("{} files ({})", many.len(), human_bytes(o.total)),
    };
    let how = match o.via {
        ferry_core::drop::Via::Browser => "from a web browser on your network",
        ferry_core::drop::Via::App => "from Ferry on a device nearby that isn't paired",
    };
    (
        format!("{} wants to send you {what}", o.from),
        format!(
            "It comes {how}. The name is what they typed, so only accept if you expect it. \
             Files go to your Ferry downloads folder."
        ),
    )
}

pub fn reply_ok(body: &str) -> bool {
    !body.trim().is_empty() && body.len() <= 16 << 10
}

/// Seconds a code or other sensitive item stays on the clipboard (P8.2, P8.3).
pub const SENSITIVE_EXPIRY_S: u32 = 60;

/// P8.3: the text form of a copied item, if it has one.
pub fn item_text(item: &ferry_core::proto::ClipboardItem) -> Option<String> {
    (item.reps.iter())
        .find(|r| r.mime.starts_with("text/plain"))
        .and_then(|r| String::from_utf8(r.data.clone()).ok())
}

/// P8.3: what this computer sends for copied text; sensitive items expire on the other side.
pub fn clipboard_item(text: String, sensitive: bool) -> ferry_core::proto::ClipboardItem {
    ferry_core::proto::ClipboardItem {
        id: rand::random::<[u8; 16]>().to_vec(),
        reps: vec![ferry_core::proto::Representation {
            mime: "text/plain;charset=utf-8".into(),
            data: text.into_bytes(),
        }],
        sensitive,
        expire_s: if sensitive { SENSITIVE_EXPIRY_S } else { 0 },
    }
}

/// P8.2: the notification for a code from the phone (the code itself is never logged).
pub fn code_notification(code: &str, sender: &str) -> (String, String) {
    let from = if sender.trim().is_empty() {
        "From a text on your phone".to_string()
    } else {
        format!("From {}", sender.trim())
    };
    (format!("Code {code}"), from)
}

/// P8.1: how a ringing call reads (Windows without Phone Link, and Linux).
pub fn caller(name: &str, number: &str) -> String {
    match (name.trim(), number.trim()) {
        ("", "") => "Unknown caller".into(),
        ("", n) => n.into(),
        (n, _) => n.into(),
    }
}

/// P8.4: Phone Link is installed for this Windows user (best effort, D18): its app package folder.
pub fn phone_link_installed(local_app_data: &Path) -> bool {
    local_app_data
        .join("Packages")
        .join("Microsoft.YourPhone_8wekyb3d8bbwe")
        .is_dir()
}

/// P8.4: what to do when an Android phone connects to a Windows computer.
#[derive(Debug, PartialEq, Eq)]
pub enum PhoneLinkStep {
    /// Ask "Do you use Phone Link with this phone?" once.
    Ask,
    /// Tell the phone the saved answer.
    Tell(bool),
    /// Phone Link isn't here and was never chosen: nothing to say.
    Nothing,
}

pub fn phone_link_step(installed: bool, answered: Option<bool>) -> PhoneLinkStep {
    match (installed, answered) {
        (_, Some(a)) => PhoneLinkStep::Tell(a),
        (true, None) => PhoneLinkStep::Ask,
        (false, None) => PhoneLinkStep::Nothing,
    }
}

/// P10: a browser `KeyboardEvent.code` as a USB HID usage (the viewer window's keys).
pub fn web_code_to_hid(code: &str) -> Option<u16> {
    if let Some(c) = code.strip_prefix("Key")
        && let [b] = c.as_bytes()
        && b.is_ascii_uppercase()
    {
        return Some(0x04 + (b - b'A') as u16);
    }
    if let Some(d) = code.strip_prefix("Digit")
        && let [b] = d.as_bytes()
        && b.is_ascii_digit()
    {
        return Some(if *b == b'0' {
            0x27
        } else {
            0x1E + (b - b'1') as u16
        });
    }
    if let Some(n) = code.strip_prefix('F').and_then(|n| n.parse::<u16>().ok())
        && (1..=12).contains(&n)
    {
        return Some(0x3A + n - 1);
    }
    if let Some(n) = code
        .strip_prefix("Numpad")
        .and_then(|n| n.parse::<u16>().ok())
        && n <= 9
    {
        return Some(if n == 0 { 0x62 } else { 0x59 + n - 1 });
    }
    Some(match code {
        "Enter" => 0x28,
        "Escape" => 0x29,
        "Backspace" => 0x2A,
        "Tab" => 0x2B,
        "Space" => 0x2C,
        "Minus" => 0x2D,
        "Equal" => 0x2E,
        "BracketLeft" => 0x2F,
        "BracketRight" => 0x30,
        "Backslash" => 0x31,
        "Semicolon" => 0x33,
        "Quote" => 0x34,
        "Backquote" => 0x35,
        "Comma" => 0x36,
        "Period" => 0x37,
        "Slash" => 0x38,
        "CapsLock" => 0x39,
        "Insert" => 0x49,
        "Home" => 0x4A,
        "PageUp" => 0x4B,
        "Delete" => 0x4C,
        "End" => 0x4D,
        "PageDown" => 0x4E,
        "ArrowRight" => 0x4F,
        "ArrowLeft" => 0x50,
        "ArrowDown" => 0x51,
        "ArrowUp" => 0x52,
        "NumpadEnter" => 0x58,
        "NumpadDecimal" => 0x63,
        "ContextMenu" => 0x65,
        "ControlLeft" => 0xE0,
        "ShiftLeft" => 0xE1,
        "AltLeft" => 0xE2,
        "MetaLeft" => 0xE3,
        "ControlRight" => 0xE4,
        "ShiftRight" => 0xE5,
        "AltRight" => 0xE6,
        "MetaRight" => 0xE7,
        _ => return None,
    })
}

/// HID modifier bits from a browser event's modifier flags.
pub fn web_modifiers(ctrl: bool, shift: bool, alt: bool, meta: bool) -> u8 {
    (ctrl as u8) | (shift as u8) << 1 | (alt as u8) << 2 | (meta as u8) << 3
}

/// The default folder for received files: Downloads/Ferry, or Ferry in the home folder's
/// Downloads when the system names none, or in Ferry's own data folder without a home folder.
pub fn default_download_dir(
    downloads: Option<&Path>,
    home: Option<&Path>,
    data_dir: &Path,
) -> PathBuf {
    match (downloads, home) {
        (Some(d), _) => d.join("Ferry"),
        (None, Some(h)) => h.join("Downloads").join("Ferry"),
        (None, None) => data_dir.join("Downloads"),
    }
}

/// Makes a folder of Ferry's own readable by this user only (Unix; Windows folders under the
/// profile are already the user's).
pub fn keep_private(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
            tracing::warn!("couldn't make Ferry's data folder private: {e}");
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        assert_eq!(Settings::load(&p), Settings::default());
        let s = Settings {
            clipboard_sync: false,
            direct_always: vec!["abc".into()],
            ..Default::default()
        };
        s.save(&p).unwrap();
        assert_eq!(Settings::load(&p), s);
        // fields added later take their defaults
        std::fs::write(&p, br#"{"clipboard_sync": false}"#).unwrap();
        let l = Settings::load(&p);
        assert!(!l.clipboard_sync && l.open_links && l.auto_update_check && !l.dnd_sync);
        // a damaged file doesn't stop the app
        std::fs::write(&p, b"{not json").unwrap();
        assert_eq!(Settings::load(&p), Settings::default());
    }

    #[test]
    fn clipboard_doesnt_bounce() {
        let mut e = ClipEcho::default();
        e.received("from the phone");
        assert!(!e.should_send("from the phone"));
        assert!(e.should_send("typed here"));
        assert!(!e.should_send("typed here"));
        assert!(!e.should_send("   "));
        assert!(!e.should_send(&"x".repeat(MAX_CLIP + 1)));
    }

    #[test]
    fn links() {
        assert_eq!(
            web_link(" https://ferry.dev/a?b=1 "),
            Some("https://ferry.dev/a?b=1".into())
        );
        assert!(web_link("see https://ferry.dev").is_none());
        assert!(web_link("https://").is_none());
        assert!(!safe_to_open("file:///etc/passwd"));
        assert!(!safe_to_open("javascript:alert(1)"));
        assert!(safe_to_open("http://example.com"));
    }

    #[test]
    fn a_forgotten_device_keeps_nothing() {
        let mut s = Settings {
            remote_input: vec!["a".into(), "b".into()],
            command_peers: vec!["a".into(), "b".into()],
            direct_always: vec!["a".into()],
            ..Default::default()
        };
        s.phone_link.insert("a".into(), true);
        s.layout.insert("a".into(), "left".into());
        s.layout.insert("b".into(), "right".into());
        assert!(s.forget("a"));
        assert!(!serde_json::to_string(&s).unwrap().contains("\"a\""));
        assert_eq!(s.remote_input, ["b"]);
        assert_eq!(s.layout.len(), 1);
        assert!(!s.forget("a"));
    }

    #[test]
    fn only_the_phone_asked_sends_the_capture() {
        let mut w = vec![Capture {
            peer: "pixel".into(),
            name: "Scan.pdf".into(),
            id: "1".into(),
            at: std::time::Instant::now(),
        }];
        assert!(!take_capture(&mut w, "other", "Scan.pdf"));
        assert!(!take_capture(&mut w, "pixel", "Else.pdf"));
        assert!(take_capture(&mut w, "pixel", "Scan (1).pdf"));
        assert!(!take_capture(&mut w, "pixel", "Scan.pdf"), "only once");
    }

    #[test]
    fn logged_kinds_hold_no_content() {
        use ferry_core::proto::{Clipboard, event::Kind};
        let k = Some(Kind::Clipboard(Clipboard {
            text: "secret".into(),
        }));
        assert_eq!(kind_name(&k), "Clipboard");
        assert_eq!(kind_name(&None), "None");
    }

    #[test]
    fn transfers_follow_events() {
        let id = [7u8; 16];
        let mut t = Transfers::default();
        t.apply(&FileEvent::Offered {
            transfer_id: id,
            peer: "phone".into(),
            names: vec!["a.jpg".into(), "b.jpg".into()],
            total_bytes: 10,
        });
        let r = &t.rows()[0];
        assert_eq!(r.title, "Receiving a.jpg and 1 more");
        assert!(!r.outgoing);
        t.apply(&FileEvent::Progress {
            transfer_id: id,
            index: 0,
            done: 4,
            total: 4,
        });
        t.apply(&FileEvent::Progress {
            transfer_id: id,
            index: 1,
            done: 6,
            total: 6,
        });
        assert_eq!(t.rows()[0].done, 10);
        t.apply(&FileEvent::Saved {
            transfer_id: id,
            index: 1,
            path: "/dl/b.jpg".into(),
        });
        assert_eq!(t.rows()[0].state, "done");

        let s = [8u8; 16];
        t.apply(&FileEvent::Sending {
            transfer_id: s,
            names: vec!["c.mov".into()],
            total_bytes: 5,
        });
        assert_eq!(t.rows()[0].title, "Sending c.mov");
        t.apply(&FileEvent::Cancelled {
            transfer_id: s,
            by_peer: true,
        });
        t.finished(&hex::encode(s), Err("cancelled".into()));
        assert_eq!(t.rows()[0].state, "cancelled");
        assert_eq!(t.rows()[0].detail, "Cancelled on the other device");
        for i in 0..30u8 {
            t.apply(&FileEvent::Sending {
                transfer_id: [i; 16],
                names: vec![],
                total_bytes: 0,
            });
        }
        assert_eq!(t.rows().len(), KEEP_ROWS);
    }

    #[test]
    fn texts() {
        let t = ferry_core::proto::SmsThread {
            thread_id: 4,
            address: "+15550100".into(),
            name: "".into(),
            snippet: "hi".into(),
            date_ms: 1,
            unread: 2,
        };
        assert_eq!(thread_view(&t).who, "+15550100");
        let named = ferry_core::proto::SmsThread {
            name: "Ana".into(),
            ..t
        };
        assert_eq!(thread_view(&named).who, "Ana");
        assert!(reply_ok("on my way"));
        assert!(reach_error(&anyhow::anyhow!("not a paired device: x")).contains("isn't paired"));
        assert!(reach_error(&anyhow::anyhow!("timed out")).contains("nearby"));
        let offer = ferry_core::drop::DropOffer {
            from: "Sam".into(),
            via: ferry_core::drop::Via::Browser,
            files: vec![ferry_core::drop::DropFile {
                name: "a.jpg".into(),
                size: 2_000_000,
            }],
            total: 2_000_000,
        };
        let (t, x) = drop_question(&offer);
        assert_eq!(t, "Sam wants to send you “a.jpg” (2.0 MB)");
        assert!(x.contains("web browser"));
        let mut s = Settings::default();
        s.commands.push(SavedCommand {
            id: "c1".into(),
            name: "Lock screen".into(),
            command: "loginctl lock-session".into(),
        });
        assert!(
            command_list(&s, "phone").commands.is_empty(),
            "not allowed yet"
        );
        assert!(command_to_run(&s, "phone", "c1").is_none());
        s.command_peers.push("phone".into());
        let l = command_list(&s, "phone");
        assert_eq!(l.commands[0].name, "Lock screen");
        assert_eq!(
            command_to_run(&s, "phone", "c1").unwrap().command,
            "loginctl lock-session"
        );
        assert!(
            command_to_run(&s, "phone", "loginctl lock-session").is_none(),
            "by id only"
        );
        assert!(command_to_run(&s, "other", "c1").is_none());
        assert!(!reply_ok("  "));
        assert!(!reply_ok(&"x".repeat(17 << 10)));
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xFF, 0xD8, 0xFF]), "/9j/");
    }

    #[test]
    fn wlan_profile_is_escaped() {
        let x = wlan_profile("DIRECT-Fy-a1b2c3", "ab<c&d");
        assert!(x.contains("<name>DIRECT-Fy-a1b2c3</name>"));
        assert!(x.contains("<keyMaterial>ab&lt;c&amp;d</keyMaterial>"));
        assert!(x.contains("<connectionMode>manual</connectionMode>"));
    }

    #[test]
    fn hotspot_profiles_open_or_wpa2() {
        let x = wlan_profile_for("Ferry phone hotspot", "Pixel & co", "");
        assert!(x.contains("<name>Ferry phone hotspot</name>"));
        assert!(x.contains("<name>Pixel &amp; co</name>"));
        assert!(x.contains("<authentication>open</authentication>"));
        assert!(!x.contains("keyMaterial"));
        let y = wlan_profile_for("Ferry phone hotspot", "Pixel", "longenough");
        assert!(y.contains("<authentication>WPA2PSK</authentication>"));
        assert!(y.contains("<keyMaterial>longenough</keyMaterial>"));
    }

    #[test]
    fn online_by_networkmanager() {
        assert!(nm_online(70, 4));
        assert!(!nm_online(60, 2)); // behind a sign-in page
        assert!(nm_online(60, 0)); // connectivity checks off
        assert!(!nm_online(20, 0));
        assert!(!nm_online(50, 1));
    }

    #[test]
    fn netsh_says_which_profile_is_connected() {
        let out = "    Name                   : Wi-Fi\n    State                  : connected\n    SSID                   : Pixel\n    Profile                : Ferry phone hotspot\n";
        assert!(netsh_profile_in_use(out, "Ferry phone hotspot"));
        assert!(!netsh_profile_in_use(out, "Home"));
        let off = out.replace(": connected", ": disconnected");
        assert!(!netsh_profile_in_use(&off, "Ferry phone hotspot"));
    }

    #[test]
    fn notification_bodies_show_as_typed() {
        let b = notification_body("<a href=\"https://x.test\">tap</a> & <img src=x>");
        if cfg!(target_os = "linux") {
            assert_eq!(
                b,
                "&lt;a href=\"https://x.test\"&gt;tap&lt;/a&gt; &amp; &lt;img src=x&gt;"
            );
        } else {
            assert!(b.starts_with("<a href"));
        }
    }

    #[test]
    fn sizes_and_prompts() {
        assert_eq!(human_bytes(12), "12 bytes");
        assert_eq!(human_bytes(2_100_000_000), "2.1 GB");
        assert_eq!(human_bytes(340_000), "340 KB");
        assert!(
            direct_prompt("Pixel", 2_100_000_000, "files").contains("to receive 2.1 GB from Pixel")
        );
        assert!(direct_prompt("Pixel", 0, "camera").contains("to use Pixel as a camera"));
        assert_eq!(
            notification_text("Messages", "Ana", "On my way"),
            Some(("Ana (Messages)".into(), "On my way".into()))
        );
        assert_eq!(notification_text(" ", "", "x"), None);
    }

    #[test]
    fn clipboard_items() {
        let i = clipboard_item("pw".into(), true);
        assert_eq!((i.id.len(), i.sensitive, i.expire_s), (16, true, 60));
        assert_eq!(item_text(&i).as_deref(), Some("pw"));
        let plain = clipboard_item("hi".into(), false);
        assert_eq!(plain.expire_s, 0);
        assert_ne!(plain.id, i.id);
        let image_only = ferry_core::proto::ClipboardItem {
            reps: vec![ferry_core::proto::Representation {
                mime: "image/png".into(),
                data: vec![1, 2],
            }],
            ..Default::default()
        };
        assert_eq!(item_text(&image_only), None);
    }

    #[test]
    fn code_and_call_text() {
        assert_eq!(
            code_notification("482913", " HDFC Bank "),
            ("Code 482913".into(), "From HDFC Bank".into())
        );
        assert_eq!(code_notification("1234", "").1, "From a text on your phone");
        assert_eq!(caller("Ana", "+1555"), "Ana");
        assert_eq!(caller("", "+1555"), "+1555");
        assert_eq!(caller(" ", ""), "Unknown caller");
    }

    #[test]
    fn phone_link_rule() {
        let dir = std::env::temp_dir().join(format!("ferry-pl-{}", std::process::id()));
        assert!(!phone_link_installed(&dir));
        std::fs::create_dir_all(dir.join("Packages/Microsoft.YourPhone_8wekyb3d8bbwe")).unwrap();
        assert!(phone_link_installed(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(phone_link_step(true, None), PhoneLinkStep::Ask);
        assert_eq!(
            phone_link_step(true, Some(false)),
            PhoneLinkStep::Tell(false)
        );
        assert_eq!(
            phone_link_step(false, Some(true)),
            PhoneLinkStep::Tell(true)
        );
        assert_eq!(phone_link_step(false, None), PhoneLinkStep::Nothing);
        // old settings files load with no answers
        let s: Settings = serde_json::from_str(r#"{"clipboard_sync":false}"#).unwrap();
        assert!(s.phone_link.is_empty() && !s.clipboard_sync);
    }

    #[test]
    fn browser_keys() {
        assert_eq!(web_code_to_hid("KeyA"), Some(0x04));
        assert_eq!(web_code_to_hid("KeyZ"), Some(0x1D));
        assert_eq!(web_code_to_hid("Digit1"), Some(0x1E));
        assert_eq!(web_code_to_hid("Digit0"), Some(0x27));
        assert_eq!(web_code_to_hid("F12"), Some(0x45));
        assert_eq!(web_code_to_hid("Numpad0"), Some(0x62));
        assert_eq!(web_code_to_hid("Numpad9"), Some(0x61));
        assert_eq!(web_code_to_hid("ArrowUp"), Some(0x52));
        assert_eq!(web_code_to_hid("Keyab"), None);
        assert_eq!(web_code_to_hid("F13"), None);
        assert_eq!(web_modifiers(true, true, false, false), 0x03);
        // every one maps to an Android key
        for c in [
            "KeyQ",
            "Digit5",
            "Enter",
            "Backspace",
            "ArrowLeft",
            "ShiftRight",
        ] {
            assert!(
                ferry_core::keymap::hid_to_android(web_code_to_hid(c).unwrap()).is_some(),
                "{c}"
            );
        }
    }

    #[test]
    fn received_files_never_go_to_the_shared_temp_folder() {
        let data = Path::new("/data/ferry");
        assert_eq!(
            default_download_dir(Some(Path::new("/h/Dl")), Some(Path::new("/h")), data),
            Path::new("/h/Dl/Ferry")
        );
        assert_eq!(
            default_download_dir(None, Some(Path::new("/h")), data),
            Path::new("/h/Downloads/Ferry")
        );
        assert_eq!(
            default_download_dir(None, None, data),
            Path::new("/data/ferry/Downloads")
        );
    }

    #[cfg(unix)]
    #[test]
    fn settings_and_data_folder_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        Settings::default().save(&path).unwrap();
        Settings::default().save(&path).unwrap(); // replacing keeps it private
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        keep_private(dir.path());
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
