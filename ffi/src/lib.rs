//! UniFFI bindings over `ferry-core` for the Swift (Mac) and Kotlin (Android) shells.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use ferry_core::file::{AcceptFn, EventSink, FileEvent};
use ferry_core::node::{ConfirmFn, Node, NodeConfig, PairingPrompt};
use ferry_core::proto;
use ferry_core::trust::TrustedPeer;

uniffi::setup_scaffolding!();

#[derive(Debug, uniffi::Error)]
pub enum FerryError {
    Failed {
        reason: String,
    },
    /// A transfer stopped because a user cancelled it (here, or on the peer if `by_peer`).
    Cancelled {
        by_peer: bool,
    },
    /// Typed-code pairing: the code was wrong; the other device still shows it.
    WrongCode,
    /// Typed-code pairing: three wrong codes, so the other device dropped it. Warn that
    /// someone may have tried to pair, and ask for a new code.
    CodeBurnt,
}

impl std::fmt::Display for FerryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed { reason } => f.write_str(reason),
            Self::Cancelled { by_peer } => {
                write!(f, "{}", ferry_core::file::Cancelled { by_peer: *by_peer })
            }
            Self::WrongCode => write!(f, "{}", ferry_core::pairing::WrongCode),
            Self::CodeBurnt => write!(f, "{}", ferry_core::pairing::CodeBurnt),
        }
    }
}

impl std::error::Error for FerryError {}

impl From<anyhow::Error> for FerryError {
    fn from(e: anyhow::Error) -> Self {
        if let Some(c) = e.downcast_ref::<ferry_core::file::Cancelled>() {
            return Self::Cancelled { by_peer: c.by_peer };
        }
        if e.is::<ferry_core::pairing::WrongCode>() {
            return Self::WrongCode;
        }
        if e.is::<ferry_core::pairing::CodeBurnt>() {
            return Self::CodeBurnt;
        }
        Self::Failed {
            reason: format!("{e:#}"),
        }
    }
}

impl From<uniffi::UnexpectedUniFFICallbackError> for FerryError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::msg(e.reason)
    }
}

impl FerryError {
    fn msg(reason: impl Into<String>) -> Self {
        Self::Failed {
            reason: reason.into(),
        }
    }
}

type Result<T> = std::result::Result<T, FerryError>;

/// Implemented by the app. Called from Rust worker threads, never the main thread.
#[uniffi::export(foreign)]
#[async_trait::async_trait]
pub trait FerryDelegate: Send + Sync {
    fn on_file_event(&self, event: FfiFileEvent);
    /// Show `code` and ask the user whether it matches the other device.
    async fn confirm_pairing(&self, peer_name: String, code: String) -> bool;
    /// A Phase 2 event (notification, clipboard, media, battery, ring, link) from a paired peer.
    fn on_event(&self, peer_id: String, event: FfiEvent);
    /// Phone: a paired Mac opened a screen stream (docs/screen-protocol.md).
    fn on_screen_stream(&self, peer_id: String, stream: Arc<ScreenStream>);
    /// Something to show or act on that no call asked for (P3).
    fn on_notice(&self, notice: FfiNotice);
}

/// Unprompted news for the app (see `ferry_core::node::Notice`).
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum FfiNotice {
    /// Ten invalid pairing attempts: show this ticket's QR instead of the old one.
    TicketReplaced { ticket: String },
    /// Someone typed a wrong pairing code (`attempts` of 3).
    WrongCode { attempts: u32 },
    /// Three wrong codes: the code no longer works. Warn that someone may have tried.
    CodeBurnt,
    /// This device's presence changed (after forgetting a device): re-advertise now,
    /// re-reading `presence_txt` and `presence_ble_uuid`.
    PresenceChanged,
    /// P10, phone: a computer is (or no longer is) using this phone remotely: the indicator.
    RemotePhone { peer_id: String, active: bool },
    /// P11, phone: a computer is (or no longer is) using this phone's camera.
    Camera { peer_id: String, active: bool },
}

impl From<ferry_core::node::Notice> for FfiNotice {
    fn from(n: ferry_core::node::Notice) -> Self {
        use ferry_core::node::Notice as N;
        match n {
            N::TicketReplaced { ticket } => Self::TicketReplaced { ticket },
            N::WrongCode { attempts } => Self::WrongCode { attempts },
            N::CodeBurnt => Self::CodeBurnt,
            N::PresenceChanged => Self::PresenceChanged,
            N::RemotePhone { peer, active } => Self::RemotePhone {
                peer_id: peer,
                active,
            },
            N::Camera { peer, active } => Self::Camera {
                peer_id: peer,
                active,
            },
        }
    }
}

/// The app's key store (S3, T20): Keychain on Apple devices, Android Keystore on Android.
/// Entries are 32-byte keys under short ASCII names (`identity`, `presence`,
/// `peer.<device id>.presence`). `get` of a missing entry returns null/nil; `delete` of a
/// missing entry succeeds. Never sync these off the device. Called from Rust worker threads.
#[uniffi::export(foreign)]
pub trait FfiKeyStore: Send + Sync {
    fn get(&self, name: String) -> Result<Option<Vec<u8>>>;
    fn put(&self, name: String, value: Vec<u8>) -> Result<()>;
    fn delete(&self, name: String) -> Result<()>;
}

struct AppKeys(Arc<dyn FfiKeyStore>);

impl ferry_core::keystore::KeyStore for AppKeys {
    fn get(&self, name: &str) -> anyhow::Result<Option<Vec<u8>>> {
        self.0
            .get(name.into())
            .map_err(|e| anyhow::anyhow!("key store: {e}"))
    }
    fn put(&self, name: &str, value: &[u8]) -> anyhow::Result<()> {
        self.0
            .put(name.into(), value.to_vec())
            .map_err(|e| anyhow::anyhow!("key store: {e}"))
    }
    fn delete(&self, name: &str) -> anyhow::Result<()> {
        self.0
            .delete(name.into())
            .map_err(|e| anyhow::anyhow!("key store: {e}"))
    }
}

/// What a direct Wi-Fi link is for (P5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiRoute {
    /// The local network, or a direct link.
    Network,
    Usb,
    Bluetooth,
    /// Another network, or the relay.
    Internet,
}

impl From<ferry_core::node::Route> for FfiRoute {
    fn from(r: ferry_core::node::Route) -> Self {
        use ferry_core::node::Route;
        match r {
            Route::Network => Self::Network,
            Route::Usb => Self::Usb,
            Route::Bluetooth => Self::Bluetooth,
            Route::Internet => Self::Internet,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiPurpose {
    Files,
    Screen,
    Camera,
}

impl From<FfiPurpose> for ferry_core::upgrade::Purpose {
    fn from(p: FfiPurpose) -> Self {
        match p {
            FfiPurpose::Files => Self::Files,
            FfiPurpose::Screen => Self::Screen,
            FfiPurpose::Camera => Self::Camera,
        }
    }
}

impl From<ferry_core::upgrade::Purpose> for FfiPurpose {
    fn from(p: ferry_core::upgrade::Purpose) -> Self {
        use ferry_core::upgrade::Purpose as P;
        match p {
            P::Files => Self::Files,
            P::Screen => Self::Screen,
            P::Camera => Self::Camera,
        }
    }
}

/// How a direct-link request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiUpgradeOutcome {
    /// The direct network is up (or already was).
    Up,
    /// Both devices are on the same Wi-Fi already.
    SameNetwork,
    UserDeclined,
    /// Not for this pair, this size or these paths (or an app without radios).
    NotSupported,
    /// A permission is missing (location or nearby devices).
    Permission,
    HostFailed,
    JoinFailed,
    /// One is running, or the last failed moments ago.
    Busy,
}

impl From<ferry_core::upgrade::Reason> for FfiUpgradeOutcome {
    fn from(r: ferry_core::upgrade::Reason) -> Self {
        use ferry_core::upgrade::Reason as R;
        match r {
            R::Ok => Self::Up,
            R::SameNetwork => Self::SameNetwork,
            R::UserDeclined => Self::UserDeclined,
            R::NotSupported => Self::NotSupported,
            R::Permission => Self::Permission,
            R::HostFailed => Self::HostFailed,
            R::JoinFailed => Self::JoinFailed,
            R::Busy => Self::Busy,
        }
    }
}

/// The direct link with one peer, as the app can show it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDirectStatus {
    /// This device hosts the network (else it joined it).
    pub hosting: bool,
    /// Up and part of the session (else still starting).
    pub up: bool,
}

/// A network this device is hosting.
/// P9: an edge of the target's screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiEdge {
    Left,
    Right,
    Top,
    Bottom,
}

impl From<FfiEdge> for ferry_core::fsp2::Edge {
    fn from(e: FfiEdge) -> Self {
        match e {
            FfiEdge::Left => Self::Left,
            FfiEdge::Right => Self::Right,
            FfiEdge::Top => Self::Top,
            FfiEdge::Bottom => Self::Bottom,
        }
    }
}

impl From<ferry_core::fsp2::Edge> for FfiEdge {
    fn from(e: ferry_core::fsp2::Edge) -> Self {
        use ferry_core::fsp2::Edge;
        match e {
            Edge::Left => Self::Left,
            Edge::Right => Self::Right,
            Edge::Top => Self::Top,
            Edge::Bottom => Self::Bottom,
        }
    }
}

/// P9: what the other computer's mouse and keyboard do here (coordinates 0…1 of this desktop;
/// keys are USB HID usages, modifiers HID bits).
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum FfiControlAction {
    Enter {
        x: f32,
        y: f32,
    },
    MoveTo {
        x: f32,
        y: f32,
    },
    Button {
        button: u8,
        down: bool,
    },
    Key {
        hid_usage: u16,
        down: bool,
        modifiers: u8,
    },
    Scroll {
        dx: f32,
        dy: f32,
        flags: u8,
    },
    Leave,
}

/// P9 target: posts input on this computer (CGEventPost on the Mac).
#[uniffi::export(foreign)]
pub trait FfiInjector: Send + Sync {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    fn act(&self, action: FfiControlAction);
}

struct InjectorBridge(Arc<dyn FfiInjector>);

impl ferry_core::fsp2::Injector for InjectorBridge {
    fn size(&self) -> (u32, u32) {
        (self.0.width(), self.0.height())
    }
    fn act(&self, a: &ferry_core::fsp2::Action) {
        use ferry_core::fsp2::Action;
        let a = match *a {
            Action::Enter { x, y } => FfiControlAction::Enter { x, y },
            Action::MoveTo { x, y } => FfiControlAction::MoveTo { x, y },
            Action::Button { button, down } => FfiControlAction::Button { button, down },
            Action::Key {
                hid_usage,
                down,
                modifiers,
            } => FfiControlAction::Key {
                hid_usage,
                down,
                modifiers,
            },
            Action::Scroll { dx, dy, flags } => FfiControlAction::Scroll { dx, dy, flags },
            Action::Leave => FfiControlAction::Leave,
            Action::Send(_) => return,
        };
        self.0.act(a);
    }
}

/// P9 source: what the other computer says back.
#[uniffi::export(foreign)]
pub trait FfiControlListener: Send + Sync {
    /// The pointer came back: put it at `fraction` along our `edge`.
    fn on_returned(&self, edge: FfiEdge, fraction: f32);
    /// The session ended (reason 3: remote input is off on that computer).
    fn on_ended(&self, reason: u8, detail: String);
}

/// P9 source side: this computer's mouse and keyboard, used on another computer.
#[derive(uniffi::Object)]
pub struct ControlLink {
    link: std::sync::Mutex<Option<ferry_core::fsp2::SourceLink>>,
    width: u32,
    height: u32,
}

impl ControlLink {
    fn with(&self, f: impl FnOnce(&ferry_core::fsp2::SourceLink)) {
        if let Some(l) = self.link.lock().unwrap().as_ref() {
            f(l);
        }
    }
}

#[uniffi::export]
impl ControlLink {
    /// The other computer's desktop in pixels.
    pub fn target_width(&self) -> u32 {
        self.width
    }
    pub fn target_height(&self) -> u32 {
        self.height
    }
    pub fn active(&self) -> bool {
        let l = self.link.lock().unwrap();
        l.as_ref().is_some_and(|l| l.active())
    }
    /// The pointer enters the other screen through its `edge` at `fraction` along it.
    pub fn cross(&self, edge: FfiEdge, fraction: f32) {
        self.with(|l| l.cross(edge.into(), fraction));
    }
    /// Local mouse movement in pixels.
    pub fn motion(&self, dx: f32, dy: f32) {
        self.with(|l| l.motion(dx, dy));
    }
    pub fn button(&self, button: u8, down: bool) {
        self.with(|l| l.button(button, down));
    }
    pub fn key(&self, hid_usage: u16, down: bool, modifiers: u8) {
        self.with(|l| l.key(hid_usage, down, modifiers));
    }
    pub fn scroll(&self, dx: f32, dy: f32, flags: u8) {
        self.with(|l| l.scroll(dx, dy, flags));
    }
    /// The kill hotkey: everything is released over there and the pointer comes home.
    pub fn take_back(&self) {
        self.with(|l| l.take_back());
    }
    /// Ends the session (not `close`: clashes with Kotlin's AutoCloseable).
    pub fn end(&self) {
        if let Some(l) = self.link.lock().unwrap().take() {
            l.close();
        }
    }
}

/// P12: one category that moved.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiMigrateMoved {
    /// photos | videos | contacts | calendars | files
    pub category: String,
    pub count: u64,
    pub bytes: u64,
}

/// P12: something that couldn't move, and the official route for it ("" = none).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiMigrateSkipped {
    pub what: String,
    /// 0 = not counted (a whole kind of data, like messages)
    pub count: u64,
    pub reason: String,
    pub route: String,
}

/// P12, old phone: one exported item. category: photos | videos | contacts | calendars | files.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiMigrateItem {
    pub id: String,
    pub category: String,
    pub path: String,
    pub name: String,
}

/// P12: what one chunk did.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiMigrateSent {
    pub arrived: Vec<String>,
    /// "id: reason" for items the new phone couldn't place
    pub failed: Vec<String>,
    pub bytes: u64,
}

/// P12, new phone: imports a placed file (not named `import`: the C header can't take it) (MediaStore, ContactsContract, CalendarContract;
/// PhotoKit, Contacts, EventKit) with its category and date (ms since 1970). False = failed.
#[uniffi::export(foreign)]
pub trait FfiMigrateImporter: Send + Sync {
    fn import_file(&self, path: String, category: String, modified_ms: i64) -> bool;
}

/// P12: a label and a value (a phone number or email address); label: mobile, home, work, other.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiLabeled {
    pub label: String,
    pub value: String,
}

/// P12: a contact as both phones' stores keep it.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiContact {
    pub given: String,
    pub family: String,
    pub full: String,
    pub phones: Vec<FfiLabeled>,
    pub emails: Vec<FfiLabeled>,
    pub org: String,
    pub note: String,
    /// YYYY-MM-DD, or --MM-DD without a year; "" = none
    pub birthday: String,
}

/// P12: a calendar event (ms since 1970, UTC; all-day events at midnight UTC).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiCalEvent {
    pub uid: String,
    pub title: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub all_day: bool,
    pub location: String,
    pub notes: String,
    /// "", DAILY, WEEKLY, MONTHLY, YEARLY
    pub repeat: String,
    pub calendar: String,
}

fn labeled(v: Vec<(String, String)>) -> Vec<FfiLabeled> {
    v.into_iter()
        .map(|(label, value)| FfiLabeled { label, value })
        .collect()
}

fn pairs(v: Vec<FfiLabeled>) -> Vec<(String, String)> {
    v.into_iter().map(|l| (l.label, l.value)).collect()
}

/// P12: contacts as one vCard 3.0 file (the old phone's export).
#[uniffi::export]
pub fn migrate_write_vcards(contacts: Vec<FfiContact>) -> String {
    use ferry_core::migrate::cards::Contact;
    let cs: Vec<Contact> = contacts
        .into_iter()
        .map(|c| Contact {
            given: c.given,
            family: c.family,
            full: c.full,
            phones: pairs(c.phones),
            emails: pairs(c.emails),
            org: c.org,
            note: c.note,
            birthday: c.birthday,
        })
        .collect();
    ferry_core::migrate::cards::write_vcards(&cs)
}

/// P12: the contacts in a vCard file (the new phone's import).
#[uniffi::export]
pub fn migrate_read_vcards(text: String) -> Vec<FfiContact> {
    ferry_core::migrate::cards::read_vcards(&text)
        .into_iter()
        .map(|c| FfiContact {
            given: c.given,
            family: c.family,
            full: c.full,
            phones: labeled(c.phones),
            emails: labeled(c.emails),
            org: c.org,
            note: c.note,
            birthday: c.birthday,
        })
        .collect()
}

/// P12: events as one iCalendar file.
#[uniffi::export]
pub fn migrate_write_ics(events: Vec<FfiCalEvent>) -> String {
    use ferry_core::migrate::cards::CalEvent;
    let es: Vec<CalEvent> = events
        .into_iter()
        .map(|e| CalEvent {
            uid: e.uid,
            title: e.title,
            start_ms: e.start_ms,
            end_ms: e.end_ms,
            all_day: e.all_day,
            location: e.location,
            notes: e.notes,
            repeat: e.repeat,
            calendar: e.calendar,
        })
        .collect();
    ferry_core::migrate::cards::write_ics(&es)
}

/// P12: the events in an iCalendar file.
#[uniffi::export]
pub fn migrate_read_ics(text: String) -> Vec<FfiCalEvent> {
    ferry_core::migrate::cards::read_ics(&text)
        .into_iter()
        .map(|e| FfiCalEvent {
            uid: e.uid,
            title: e.title,
            start_ms: e.start_ms,
            end_ms: e.end_ms,
            all_day: e.all_day,
            location: e.location,
            notes: e.notes,
            repeat: e.repeat,
            calendar: e.calendar,
        })
        .collect()
}

/// P13.1: the user's own relay for devices far apart, saved in `data_dir`; used from the node's
/// next start. An empty `url` turns it off. `pin` is what ferry-relay prints (64 hex digits).
#[uniffi::export]
pub fn set_relay(data_dir: String, url: String, pin: String) -> Result<()> {
    use ferry_core::relay::RelaySettings;
    let dir = std::path::Path::new(&data_dir);
    let s = (!url.trim().is_empty()).then(|| RelaySettings {
        url: url.trim().to_string(),
        pin: pin.trim().to_string(),
    });
    Ok(RelaySettings::save(dir, s.as_ref())?)
}

/// P13.1: the relay address saved in `data_dir` ("" = none).
#[uniffi::export]
pub fn relay_url(data_dir: String) -> String {
    ferry_core::relay::RelaySettings::load(std::path::Path::new(&data_dir))
        .ok()
        .flatten()
        .map(|s| s.url)
        .unwrap_or_default()
}

/// P12: the standard "can't move" lines for a run from `from` to `to` (platform names), for the
/// report the old phone sends.
#[uniffi::export]
pub fn migrate_standard_skips(from: String, to: String) -> Vec<FfiMigrateSkipped> {
    ferry_core::migrate::standard_skips(&from, &to)
        .into_iter()
        .map(|m| FfiMigrateSkipped {
            what: m.what,
            count: m.count,
            reason: m.reason,
            route: m.route,
        })
        .collect()
}

/// P11, phone: the app's camera (Camera2 + MediaCodec, AVCapture + VideoToolbox).
#[uniffi::export(foreign)]
pub trait FfiCameraSource: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    /// Open the camera and encoder and push into `feed`. lens 0 back, 1 front, 2 external;
    /// codec 1 H.264, 2 HEVC. Return "" when started, else the reason shown on the computer.
    fn start(
        &self,
        peer_id: String,
        lens: u8,
        width: u16,
        height: u16,
        fps: u8,
        codec: u8,
        feed: Arc<CameraFeed>,
    ) -> String;
    fn stop(&self);
    fn keyframe(&self);
}

struct CameraSourceAdapter(Arc<dyn FfiCameraSource>);

impl ferry_core::camera::CameraSource for CameraSourceAdapter {
    fn start(
        &self,
        peer: &str,
        req: &ferry_core::camera::CameraStart,
        feed: Arc<ferry_core::camera::CameraFeed>,
    ) -> std::result::Result<(), String> {
        let why = self.0.start(
            peer.to_string(),
            req.lens as u8,
            req.width,
            req.height,
            req.fps,
            req.codec as u8,
            Arc::new(CameraFeed(feed)),
        );
        if why.is_empty() { Ok(()) } else { Err(why) }
    }
    fn stop(&self) {
        self.0.stop()
    }
    fn keyframe(&self) {
        self.0.keyframe()
    }
}

/// P11, phone: where the encoder's output goes. Each call returns false once the session has
/// ended: stop the camera.
#[derive(uniffi::Object)]
pub struct CameraFeed(Arc<ferry_core::camera::CameraFeed>);

#[uniffi::export]
impl CameraFeed {
    /// codec 1 H.264, 2 HEVC; again whenever the size or rotation changes.
    pub fn header(&self, codec: u8, width: u16, height: u16, fps: u8, rotation: u16) -> bool {
        use ferry_core::media::Codec;
        self.0.header(ferry_core::media::Header {
            codec: if codec == 2 { Codec::Hevc } else { Codec::H264 },
            width,
            height,
            fps,
            rotation,
        })
    }

    /// One Annex-B access unit. flags bit0 keyframe, bit1 codec config.
    pub fn frame(&self, pts_us: u64, flags: u8, data: Vec<u8>) -> bool {
        self.0.frame(ferry_core::media::Frame {
            pts_us,
            flags,
            data,
        })
    }

    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    /// The camera stopped on its own (another app took it): the computer is told why. (Not
    /// `close`: generated Kotlin objects already have that, for freeing them.)
    pub fn finish(&self, why: String) {
        self.0.finish(&why)
    }
}

/// P11, desktop: a phone camera's video, record by record, and why it ended.
#[uniffi::export(foreign)]
pub trait FfiCameraSink: Send + Sync {
    fn on_header(&self, codec: u8, width: u16, height: u16, rotation: u16);
    fn on_frame(&self, pts_us: u64, flags: u8, data: Vec<u8>);
    /// The phone ended it (camera turned off, app closed); not called after `stop`.
    fn on_end(&self, reason: String);
}

/// P11, desktop: a running phone-camera session.
#[derive(uniffi::Object)]
pub struct CameraSession(ferry_core::camera::CameraSession);

#[uniffi::export(async_runtime = "tokio")]
impl CameraSession {
    pub async fn keyframe(&self) -> Result<()> {
        Ok(self.0.keyframe().await?)
    }

    pub async fn stop(&self) {
        self.0.stop().await
    }
}

/// Phone audio, phone side: the app's capture (Android: AudioPlaybackCapture after the person
/// allows it). Called off the network task; it may wait for the person's answer.
#[uniffi::export(foreign)]
pub trait FfiAudioSource: Send + Sync {
    /// Start capturing and push into `feed`. Return "" when started, else the reason shown on
    /// the computer.
    fn start(
        &self,
        peer_id: String,
        sample_rate: u32,
        channels: u8,
        feed: Arc<AudioFeed>,
    ) -> String;
    fn stop(&self);
}

struct AudioSourceAdapter(Arc<dyn FfiAudioSource>);

impl ferry_core::audio::AudioSource for AudioSourceAdapter {
    fn start(
        &self,
        peer: &str,
        req: &ferry_core::audio::AudioStart,
        feed: Arc<ferry_core::audio::AudioFeed>,
    ) -> std::result::Result<(), String> {
        let why = self.0.start(
            peer.to_string(),
            req.sample_rate,
            req.channels,
            Arc::new(AudioFeed(feed)),
        );
        if why.is_empty() { Ok(()) } else { Err(why) }
    }
    fn stop(&self) {
        self.0.stop()
    }
}

/// Phone audio, phone side: where captured samples go. Each call returns false once the
/// session has ended: stop capturing.
#[derive(uniffi::Object)]
pub struct AudioFeed(Arc<ferry_core::audio::AudioFeed>);

#[uniffi::export]
impl AudioFeed {
    /// Signed 16-bit little-endian PCM, interleaved; before the first chunk and on a change.
    pub fn format(&self, sample_rate: u32, channels: u8) -> bool {
        self.0.format(ferry_core::audio::Format {
            sample_rate,
            channels,
            encoding: ferry_core::audio::PCM_S16LE,
        })
    }

    pub fn chunk(&self, pts_us: u64, data: Vec<u8>) -> bool {
        self.0.chunk(ferry_core::audio::Chunk { pts_us, data })
    }

    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    /// The app stopped on its own (the person ended sharing): the computer is told. (Not
    /// `close`: generated Kotlin objects already have that, for freeing them.)
    pub fn finish(&self) {
        self.0.close()
    }
}

/// Phone audio, computer side: the phone's sound, record by record, and why it ended.
#[uniffi::export(foreign)]
pub trait FfiAudioSink: Send + Sync {
    /// Signed 16-bit little-endian PCM, interleaved.
    fn on_format(&self, sample_rate: u32, channels: u8);
    fn on_chunk(&self, pts_us: u64, data: Vec<u8>);
    /// The phone ended it; not called after `stop`.
    fn on_end(&self, reason: String);
}

/// Phone audio, computer side: the phone's sound playing here.
#[derive(uniffi::Object)]
pub struct AudioSession(ferry_core::audio::AudioSession);

#[uniffi::export(async_runtime = "tokio")]
impl AudioSession {
    pub async fn stop(&self) {
        self.0.stop().await
    }
}

/// P13.3, receiving from anyone: the app asks its person about each offer and hears what was
/// saved. Called from Rust worker threads.
#[uniffi::export(foreign)]
#[async_trait::async_trait]
pub trait FfiDropHandler: Send + Sync {
    /// `from` is the name the sender typed (unverified); `browser` = sent from the share page.
    /// Names are already cleaned. No answer in 2 minutes counts as no.
    async fn ask(&self, from: String, browser: bool, names: Vec<String>, total_bytes: u64) -> bool;
    fn on_saved(&self, from: String, path: String);
    fn on_failed(&self, from: String, error: String);
    /// The window closed (time up or turned off).
    fn on_closed(&self);
}

/// P13.3: the open window: links for a browser, when it closes, files shared by link.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiDropWindow {
    pub urls: Vec<String>,
    pub until_unix_ms: u64,
    pub shared: Vec<String>,
    pub port: u16,
    pub key: String,
}

impl From<ferry_core::drop::DropWindow> for FfiDropWindow {
    fn from(w: ferry_core::drop::DropWindow) -> Self {
        Self {
            urls: w.urls,
            until_unix_ms: w.until_unix_ms,
            shared: w.shared.into_iter().map(|f| f.name).collect(),
            port: w.port,
            key: w.key,
        }
    }
}

/// P10: the remote-phone video, record by record (core/src/media.rs).
#[uniffi::export(foreign)]
pub trait FfiRemoteVideo: Send + Sync {
    /// codec 1 = H.264; sent first and again when the size or rotation changes.
    fn on_header(&self, codec: u8, width: u16, height: u16, rotation: u16);
    /// One Annex-B access unit. flags bit0 keyframe, bit1 codec config (SPS/PPS).
    fn on_frame(&self, pts_us: u64, flags: u8, data: Vec<u8>);
}

/// P10: a running remote-phone session (computer side).
#[derive(uniffi::Object)]
pub struct RemoteSession {
    phone: tokio::sync::Mutex<Option<ferry_core::remote::RemotePhone>>,
}

impl RemoteSession {
    async fn send(&self, c: ferry_core::remote::Control) -> Result<()> {
        match self.phone.lock().await.as_ref() {
            Some(p) => Ok(p.send(&c).await?),
            None => Err(FerryError::msg("the remote session ended")),
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl RemoteSession {
    /// action 0 down, 1 up, 2 move; x, y 0…1 of the video.
    pub async fn touch(&self, action: u8, x: f32, y: f32) -> Result<()> {
        use ferry_core::remote::TouchAction as A;
        let action = match action {
            0 => A::Down,
            1 => A::Up,
            _ => A::Move,
        };
        self.send(ferry_core::remote::Control::Touch { action, x, y })
            .await
    }

    /// A key by USB HID usage and HID modifier bits (mapped to Android here).
    pub async fn key(&self, hid_usage: u16, down: bool, modifiers: u8) -> Result<()> {
        let Some(code) = ferry_core::keymap::hid_to_android(hid_usage) else {
            return Ok(());
        };
        let meta = ferry_core::keymap::android_meta(modifiers);
        self.send(ferry_core::remote::Control::Key { code, down, meta })
            .await
    }

    pub async fn scroll(&self, x: f32, y: f32, dx: f32, dy: f32) -> Result<()> {
        self.send(ferry_core::remote::Control::Scroll { x, y, dx, dy })
            .await
    }

    pub async fn text(&self, text: String) -> Result<()> {
        self.send(ferry_core::remote::Control::Text(text)).await
    }

    /// 0 back, 1 home, 2 recents, 3 power.
    pub async fn button(&self, button: u8) -> Result<()> {
        use ferry_core::remote::PhoneButton as B;
        let b = match button {
            0 => B::Back,
            1 => B::Home,
            2 => B::Recents,
            _ => B::Power,
        };
        self.send(ferry_core::remote::Control::Button(b)).await
    }

    /// The phone's own screen on or off (the video keeps going).
    pub async fn screen(&self, on: bool) -> Result<()> {
        self.send(ferry_core::remote::Control::Screen { on }).await
    }

    pub async fn keyframe(&self) -> Result<()> {
        self.send(ferry_core::remote::Control::Keyframe).await
    }

    /// Ends the session; wireless debugging is turned off on the phone.
    pub async fn stop(&self) {
        if let Some(p) = self.phone.lock().await.take() {
            p.stop().await;
        }
    }
}

/// One form of a copied item (P8.3): `text/plain` or `image/png`, at most 1 MiB.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiClipRep {
    pub mime: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiHosted {
    pub channel_mhz: u32,
    /// This device's IP addresses on the hosted network.
    pub ips: Vec<String>,
}

/// The app's radios for the direct Wi-Fi link (P5, see `ferry_core::upgrade::DirectLink`).
/// Android: LocalOnlyHotspot (Android 16+) or Wi-Fi Direct (10 to 15) to host, a network
/// request without internet to join. Mac: CoreWLAN to join (never hosts). Called from Rust
/// worker threads; every method may take seconds.
#[uniffi::export(foreign)]
#[async_trait::async_trait]
pub trait FfiDirectLink: Send + Sync {
    /// Start a network named `ssid` with `passphrase` for a peer on `peer_platform`
    /// (`android`: a Wi-Fi Direct group it joins without leaving its Wi-Fi; else a hotspot).
    async fn host(
        &self,
        ssid: String,
        passphrase: String,
        peer_platform: String,
    ) -> Result<FfiHosted>;
    /// Stop the hosted network (idempotent).
    fn stop_host(&self);
    /// Ask the user (Allow once, Always for this device, Decline) whether to leave the
    /// current Wi-Fi for `peer_name`'s network; true without asking if they chose Always.
    async fn allow_join(
        &self,
        peer_id: String,
        peer_name: String,
        bytes: u64,
        purpose: FfiPurpose,
    ) -> bool;
    /// Join with no default route and no DNS; remember the previous Wi-Fi, also across a
    /// crash, to restore it in `leave` or on the next start.
    async fn join(&self, ssid: String, passphrase: String, channel_mhz: u32) -> Result<()>;
    /// Leave and restore the previous Wi-Fi (idempotent).
    fn leave(&self);
}

struct AppDirect(Arc<dyn FfiDirectLink>);

impl ferry_core::upgrade::DirectLink for AppDirect {
    fn host<'a>(
        &'a self,
        ssid: &'a str,
        passphrase: &'a str,
        peer_platform: &'a str,
    ) -> ferry_core::upgrade::BoxFuture<'a, anyhow::Result<ferry_core::upgrade::Hosted>> {
        Box::pin(async move {
            let h = self
                .0
                .host(ssid.into(), passphrase.into(), peer_platform.into())
                .await
                .map_err(|e| anyhow::anyhow!("host: {e}"))?;
            Ok(ferry_core::upgrade::Hosted {
                channel_mhz: h.channel_mhz,
                ips: h.ips.iter().filter_map(|i| i.parse().ok()).collect(),
            })
        })
    }
    fn stop_host(&self) {
        self.0.stop_host();
    }
    fn allow_join<'a>(
        &'a self,
        peer_id: &'a str,
        peer_name: &'a str,
        bytes: u64,
        purpose: ferry_core::upgrade::Purpose,
    ) -> ferry_core::upgrade::BoxFuture<'a, bool> {
        Box::pin(
            self.0
                .allow_join(peer_id.into(), peer_name.into(), bytes, purpose.into()),
        )
    }
    fn join<'a>(
        &'a self,
        ssid: &'a str,
        passphrase: &'a str,
        channel_mhz: u32,
    ) -> ferry_core::upgrade::BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            self.0
                .join(ssid.into(), passphrase.into(), channel_mhz)
                .await
                .map_err(|e| anyhow::anyhow!("join: {e}"))
        })
    }
    fn leave(&self) {
        self.0.leave();
    }
}

/// A device showing a typed pairing code nearby.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiPairingDevice {
    pub id: String,
    pub name: String,
    /// "ip:port"; may be empty when found by a record without addresses
    pub addrs: Vec<String>,
}

/// One FSP1 byte pipe (docs/screen-protocol.md) over a QUIC bi stream.
#[derive(uniffi::Object)]
pub struct ScreenStream {
    send: tokio::sync::Mutex<Option<ferry_core::node::SendStream>>,
    recv: tokio::sync::Mutex<Option<ferry_core::node::RecvStream>>,
    live: std::sync::Mutex<Option<ferry_core::node::ScreenLive>>,
    version: u8,
    motion: std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<ferry_core::fsp2::Motion>>>,
}

impl From<ferry_core::node::Screen> for ScreenStream {
    fn from(s: ferry_core::node::Screen) -> Self {
        Self {
            send: tokio::sync::Mutex::new(Some(s.send)),
            recv: tokio::sync::Mutex::new(Some(s.recv)),
            live: std::sync::Mutex::new(Some(s.live)),
            version: s.version,
            motion: std::sync::Mutex::new(s.motion),
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl ScreenStream {
    /// The next chunk of bytes; empty once the other side has finished.
    pub async fn read(&self) -> Result<Vec<u8>> {
        let mut recv = self.recv.lock().await;
        let recv = recv
            .as_mut()
            .ok_or_else(|| FerryError::msg("screen stream taken by serve_control"))?;
        // read_chunk hands over QUIC's own buffer: no zeroed 64 KiB per call on the frame path
        let chunk = (recv.read_chunk(64 * 1024).await).map_err(anyhow::Error::from)?;
        Ok(chunk.map(|b| b.to_vec()).unwrap_or_default())
    }

    /// 1: FSP1 (Share Cursor to a phone), 2: FSP2 (cursor and keyboard from a computer, P9).
    pub fn version(&self) -> u8 {
        self.version
    }

    /// P9 target side of an FSP2 stream: plays the other computer's mouse and keyboard through
    /// `injector` until the session ends. With `allowed` false (remote input is off for this
    /// device, the default) it tells the other side and ends.
    pub async fn serve_control(&self, injector: Arc<dyn FfiInjector>, allowed: bool) -> Result<()> {
        let screen = ferry_core::node::Screen {
            send: (self.send.lock().await.take())
                .ok_or_else(|| FerryError::msg("screen stream finished"))?,
            recv: (self.recv.lock().await.take())
                .ok_or_else(|| FerryError::msg("screen stream finished"))?,
            live: (self.live.lock().unwrap().take())
                .ok_or_else(|| FerryError::msg("screen stream finished"))?,
            version: self.version,
            motion: self.motion.lock().unwrap().take(),
        };
        Ok(
            ferry_core::fsp2::serve_target(screen, Arc::new(InjectorBridge(injector)), allowed)
                .await?,
        )
    }

    pub async fn write(&self, data: Vec<u8>) -> Result<()> {
        let mut send = self.send.lock().await;
        let send = send
            .as_mut()
            .ok_or_else(|| FerryError::msg("screen stream finished"))?;
        Ok(send.write_all(&data).await.map_err(anyhow::Error::from)?)
    }

    /// Ends our side; the peer sees EOF and finishes its side, which ends our `read`.
    pub async fn finish(&self) {
        if let Some(mut s) = self.send.lock().await.take() {
            let _ = s.finish();
        }
        self.live.lock().unwrap().take();
    }
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiNotifButton {
    pub id: String,
    pub title: String,
    /// Takes text input (a reply action).
    pub reply: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, uniffi::Enum)]
pub enum FfiMediaCmd {
    PlayPause,
    Next,
    Previous,
}

/// Mirror of the protobuf `Event` oneof (proto/ferry.proto) for Swift and Kotlin.
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum FfiEvent {
    /// phone → Mac; the same key again is an update
    Notification {
        key: String,
        app_name: String,
        package: String,
        title: String,
        text: String,
        buttons: Vec<FfiNotifButton>,
    },
    NotificationRemoved {
        key: String,
    },
    /// Mac → phone: press a button (with optional reply text) or dismiss
    NotificationAction {
        key: String,
        button_id: String,
        reply_text: String,
        dismiss: bool,
    },
    Clipboard {
        text: String,
    },
    /// phone → Mac; active = false clears it
    NowPlaying {
        active: bool,
        app_name: String,
        title: String,
        artist: String,
        playing: bool,
    },
    MediaCommand {
        cmd: FfiMediaCmd,
    },
    Battery {
        percent: u32,
        charging: bool,
    },
    /// Mac → phone: find my phone (start = false stops ringing)
    Ring {
        start: bool,
    },
    Link {
        url: String,
    },
    /// Mac → phone; answered with SmsThreads
    SmsThreadsRequest {
        limit: i32,
    },
    SmsThreads {
        threads: Vec<FfiSmsThread>,
    },
    /// Mac → phone; answered with SmsMessages
    SmsMessagesRequest {
        thread_id: i64,
        limit: i32,
    },
    SmsMessages {
        thread_id: i64,
        messages: Vec<FfiSmsMessage>,
    },
    /// phone → Mac: a text just arrived
    SmsNew {
        message: FfiSmsMessage,
    },
    /// Mac → phone: the user pressed Send on the Mac
    SmsSend {
        address: String,
        body: String,
    },
    /// Mac → phone: the user read this conversation on the Mac
    SmsMarkRead {
        thread_id: i64,
    },
    /// phone → Mac: this conversation has no unread texts any more
    SmsRead {
        thread_id: i64,
    },
    /// phone → Mac: Ferry was stopped on the phone, or is back
    PhoneRunning {
        running: bool,
    },
    /// Mac → phone: place a call to this number
    CallDial {
        number: String,
    },
    /// P8.3: one copy in one or more forms; replaces Clipboard (receivers take both)
    ClipboardItem {
        id: Vec<u8>,
        reps: Vec<FfiClipRep>,
        /// a password or code: keep it out of clipboard history and managers
        sensitive: bool,
        /// clear it this many seconds later if it is still there (60 when sensitive)
        expire_s: u32,
    },
    /// P8.2: phone → computer: a one-time code from a text; offer Copy, clear after expire_s
    Code {
        code: String,
        sender: String,
        received_ms: i64,
        expire_s: u32,
    },
    /// P8.4: Windows → phone: Phone Link handles notifications, texts and calls for this computer
    PhoneLinkState {
        linked: bool,
    },
    /// Instant hotspot, phone → computer: the phone's hotspot (empty ssid = forget it).
    HotspotDetails {
        ssid: String,
        password: String,
    },
    /// Instant hotspot, computer → phone: no internet here, please turn the hotspot on.
    /// `automatic`: sent by itself when the internet dropped, not by the person.
    HotspotRequest {
        automatic: bool,
    },
    /// Photos and scans, computer → phone: list recent photos (at most 24).
    PhotoListRequest {
        limit: u32,
    },
    /// Phone → computer: recent photos with previews (empty with a note when not allowed).
    PhotoList {
        photos: Vec<FfiPhoto>,
        note: String,
    },
    /// Computer → phone: send these photos (they come as a file transfer).
    PhotoGet {
        ids: Vec<String>,
    },
    /// Computer → phone: take a photo (or scan a document, as a PDF) for me, named `name`.
    CaptureRequest {
        scan: bool,
        id: String,
        name: String,
    },
    /// Phone → computer: the capture was sent (ok), or won't come (`detail` says why).
    CaptureResult {
        id: String,
        ok: bool,
        detail: String,
    },
    /// Unlocking with the phone, phone → computer: its public unlock key (SPKI DER); empty = withdrawn.
    UnlockEnroll {
        public_key: Vec<u8>,
    },
    /// Computer → phone: please confirm and sign this challenge (see `unlock_message`).
    UnlockRequest {
        challenge: Vec<u8>,
        account: String,
        time_ms: i64,
    },
    /// Phone → computer: the signature, or why not.
    UnlockAnswer {
        challenge: Vec<u8>,
        ok: bool,
        signature: Vec<u8>,
        detail: String,
    },
    /// P12: old phone → new phone, the end (or a stop) of a new-phone run.
    MigrateReport {
        moved: Vec<FfiMigrateMoved>,
        skipped: Vec<FfiMigrateSkipped>,
        finished: bool,
    },
    /// Phone as a remote, phone → computer: which saved commands may I run?
    CommandListRequest,
    /// Computer → phone: the commands this phone may run (empty with a note when it may not).
    CommandList {
        commands: Vec<FfiSavedCommand>,
        note: String,
    },
    /// Phone → computer: run this saved command (by id; the computer runs only its own).
    RunCommand {
        id: String,
    },
    /// Computer → phone: how it went.
    CommandResult {
        id: String,
        ok: bool,
        detail: String,
    },
    Call {
        state: FfiCallState,
        number: String,
        name: String,
    },
    CallCommand {
        cmd: FfiCallCmd,
    },
    CallLogRequest {
        limit: i32,
    },
    CallLog {
        calls: Vec<FfiCallEntry>,
    },
    /// Mac → phone; answered with FsList. `path` is relative to the phone's storage root.
    FsListRequest {
        path: String,
    },
    FsList {
        path: String,
        entries: Vec<FfiFsEntry>,
        error: String,
    },
    /// Mac → phone: send these files back over the file channel
    FsGet {
        paths: Vec<String>,
    },
    /// Mac → phone: offer to add this Wi-Fi network
    WifiNetwork {
        ssid: String,
        password: String,
    },
    Dnd {
        on: bool,
    },
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiFsEntry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub modified_ms: i64,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiSmsThread {
    pub thread_id: i64,
    pub address: String,
    pub name: String,
    pub snippet: String,
    pub date_ms: i64,
    pub unread: i32,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiSmsMessage {
    pub id: i64,
    pub thread_id: i64,
    pub address: String,
    pub name: String,
    pub body: String,
    pub date_ms: i64,
    pub outgoing: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, uniffi::Enum)]
pub enum FfiCallState {
    Idle,
    Ringing,
    Active,
}

#[derive(Debug, Clone, Copy, PartialEq, uniffi::Enum)]
pub enum FfiCallCmd {
    Answer,
    Decline,
}

#[derive(Debug, Clone, Copy, PartialEq, uniffi::Enum)]
pub enum FfiCallKind {
    Incoming,
    Outgoing,
    Missed,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiCallEntry {
    pub number: String,
    pub name: String,
    pub date_ms: i64,
    pub duration_s: i32,
    pub kind: FfiCallKind,
}

impl From<proto::SmsThread> for FfiSmsThread {
    fn from(t: proto::SmsThread) -> Self {
        let proto::SmsThread {
            thread_id,
            address,
            name,
            snippet,
            date_ms,
            unread,
        } = t;
        Self {
            thread_id,
            address,
            name,
            snippet,
            date_ms,
            unread,
        }
    }
}

impl From<FfiSmsThread> for proto::SmsThread {
    fn from(t: FfiSmsThread) -> Self {
        let FfiSmsThread {
            thread_id,
            address,
            name,
            snippet,
            date_ms,
            unread,
        } = t;
        Self {
            thread_id,
            address,
            name,
            snippet,
            date_ms,
            unread,
        }
    }
}

impl From<proto::SmsMessage> for FfiSmsMessage {
    fn from(m: proto::SmsMessage) -> Self {
        let proto::SmsMessage {
            id,
            thread_id,
            address,
            name,
            body,
            date_ms,
            outgoing,
        } = m;
        Self {
            id,
            thread_id,
            address,
            name,
            body,
            date_ms,
            outgoing,
        }
    }
}

impl From<FfiSmsMessage> for proto::SmsMessage {
    fn from(m: FfiSmsMessage) -> Self {
        let FfiSmsMessage {
            id,
            thread_id,
            address,
            name,
            body,
            date_ms,
            outgoing,
        } = m;
        Self {
            id,
            thread_id,
            address,
            name,
            body,
            date_ms,
            outgoing,
        }
    }
}

impl FfiEvent {
    /// None for event kinds this version doesn't know.
    fn from_proto(e: proto::Event) -> Option<Self> {
        use proto::event::Kind;
        Some(match e.kind? {
            Kind::Notification(n) => Self::Notification {
                key: n.key,
                app_name: n.app_name,
                package: n.package,
                title: n.title,
                text: n.text,
                buttons: (n.buttons.into_iter())
                    .map(|b| FfiNotifButton {
                        id: b.id,
                        title: b.title,
                        reply: b.reply,
                    })
                    .collect(),
            },
            Kind::NotificationRemoved(n) => Self::NotificationRemoved { key: n.key },
            Kind::NotificationAction(a) => Self::NotificationAction {
                key: a.key,
                button_id: a.button_id,
                reply_text: a.reply_text,
                dismiss: a.dismiss,
            },
            Kind::Clipboard(c) => Self::Clipboard { text: c.text },
            Kind::NowPlaying(n) => Self::NowPlaying {
                active: n.active,
                app_name: n.app_name,
                title: n.title,
                artist: n.artist,
                playing: n.playing,
            },
            Kind::MediaCommand(m) => Self::MediaCommand {
                cmd: match proto::media_command::Cmd::try_from(m.cmd).ok()? {
                    proto::media_command::Cmd::PlayPause => FfiMediaCmd::PlayPause,
                    proto::media_command::Cmd::Next => FfiMediaCmd::Next,
                    proto::media_command::Cmd::Previous => FfiMediaCmd::Previous,
                },
            },
            Kind::Battery(b) => Self::Battery {
                percent: b.percent,
                charging: b.charging,
            },
            Kind::Ring(r) => Self::Ring { start: r.start },
            Kind::Link(l) => Self::Link { url: l.url },
            Kind::SmsThreadsRequest(r) => Self::SmsThreadsRequest { limit: r.limit },
            Kind::SmsThreads(t) => Self::SmsThreads {
                threads: t.threads.into_iter().map(Into::into).collect(),
            },
            Kind::SmsMessagesRequest(r) => Self::SmsMessagesRequest {
                thread_id: r.thread_id,
                limit: r.limit,
            },
            Kind::SmsMessages(m) => Self::SmsMessages {
                thread_id: m.thread_id,
                messages: m.messages.into_iter().map(Into::into).collect(),
            },
            Kind::SmsNew(m) => Self::SmsNew { message: m.into() },
            Kind::SmsSend(m) => Self::SmsSend {
                address: m.address,
                body: m.body,
            },
            Kind::Call(c) => Self::Call {
                state: match proto::call::State::try_from(c.state).ok()? {
                    proto::call::State::Idle => FfiCallState::Idle,
                    proto::call::State::Ringing => FfiCallState::Ringing,
                    proto::call::State::Active => FfiCallState::Active,
                },
                number: c.number,
                name: c.name,
            },
            Kind::CallCommand(c) => Self::CallCommand {
                cmd: match proto::call_command::Cmd::try_from(c.cmd).ok()? {
                    proto::call_command::Cmd::Answer => FfiCallCmd::Answer,
                    proto::call_command::Cmd::Decline => FfiCallCmd::Decline,
                },
            },
            Kind::CallLogRequest(r) => Self::CallLogRequest { limit: r.limit },
            Kind::CallLog(l) => Self::CallLog {
                calls: (l.calls.into_iter())
                    .filter_map(|c| {
                        Some(FfiCallEntry {
                            kind: match proto::call_entry::Kind::try_from(c.kind).ok()? {
                                proto::call_entry::Kind::Incoming => FfiCallKind::Incoming,
                                proto::call_entry::Kind::Outgoing => FfiCallKind::Outgoing,
                                proto::call_entry::Kind::Missed => FfiCallKind::Missed,
                            },
                            number: c.number,
                            name: c.name,
                            date_ms: c.date_ms,
                            duration_s: c.duration_s,
                        })
                    })
                    .collect(),
            },
            Kind::FsListRequest(r) => Self::FsListRequest { path: r.path },
            Kind::FsList(l) => Self::FsList {
                path: l.path,
                entries: (l.entries.into_iter())
                    .map(|e| FfiFsEntry {
                        name: e.name,
                        dir: e.dir,
                        size: e.size,
                        modified_ms: e.modified_ms,
                    })
                    .collect(),
                error: l.error,
            },
            Kind::FsGet(g) => Self::FsGet { paths: g.paths },
            Kind::WifiNetwork(w) => Self::WifiNetwork {
                ssid: w.ssid,
                password: w.password,
            },
            Kind::Dnd(d) => Self::Dnd { on: d.on },
            Kind::SmsMarkRead(r) => Self::SmsMarkRead {
                thread_id: r.thread_id,
            },
            Kind::SmsRead(r) => Self::SmsRead {
                thread_id: r.thread_id,
            },
            Kind::PhoneRunning(r) => Self::PhoneRunning { running: r.running },
            Kind::CallDial(c) => Self::CallDial { number: c.number },
            Kind::ClipboardItem(c) => Self::ClipboardItem {
                id: c.id,
                reps: (c.reps.into_iter())
                    .map(|r| FfiClipRep {
                        mime: r.mime,
                        data: r.data,
                    })
                    .collect(),
                sensitive: c.sensitive,
                expire_s: c.expire_s,
            },
            Kind::Code(c) => Self::Code {
                code: c.code,
                sender: c.sender,
                received_ms: c.received_ms,
                expire_s: c.expire_s,
            },
            Kind::PhoneLink(p) => Self::PhoneLinkState { linked: p.linked },
            Kind::HotspotDetails(h) => Self::HotspotDetails {
                ssid: h.ssid,
                password: h.password,
            },
            Kind::HotspotRequest(r) => Self::HotspotRequest {
                automatic: r.automatic,
            },
            Kind::PhotoListRequest(r) => Self::PhotoListRequest { limit: r.limit },
            Kind::PhotoList(l) => {
                let l = ferry_core::photos::clean_list(l);
                Self::PhotoList {
                    photos: (l.photos.into_iter())
                        .map(|p| FfiPhoto {
                            id: p.id,
                            name: p.name,
                            taken_ms: p.taken_ms,
                            size: p.size,
                            preview: p.preview,
                        })
                        .collect(),
                    note: l.note,
                }
            }
            Kind::PhotoGet(g) => Self::PhotoGet { ids: g.ids },
            Kind::CaptureRequest(c) => Self::CaptureRequest {
                scan: c.kind == proto::capture_request::Kind::Scan as i32,
                id: c.id,
                name: c.name,
            },
            Kind::CaptureResult(r) => Self::CaptureResult {
                id: r.id,
                ok: r.ok,
                detail: r.detail,
            },
            Kind::UnlockEnroll(e) => Self::UnlockEnroll {
                public_key: e.public_key,
            },
            Kind::UnlockRequest(r) => Self::UnlockRequest {
                challenge: r.challenge,
                account: r.account,
                time_ms: r.time_ms,
            },
            Kind::UnlockAnswer(a) => Self::UnlockAnswer {
                challenge: a.challenge,
                ok: a.ok,
                signature: a.signature,
                detail: a.detail,
            },
            Kind::MigrateReport(r) => Self::MigrateReport {
                moved: (r.moved.into_iter())
                    .map(|m| FfiMigrateMoved {
                        category: m.category,
                        count: m.count,
                        bytes: m.bytes,
                    })
                    .collect(),
                skipped: (r.skipped.into_iter())
                    .map(|m| FfiMigrateSkipped {
                        what: m.what,
                        count: m.count,
                        reason: m.reason,
                        route: m.route,
                    })
                    .collect(),
                finished: r.finished,
            },
            Kind::CommandListRequest(_) => Self::CommandListRequest,
            Kind::CommandList(l) => Self::CommandList {
                commands: (l.commands.into_iter())
                    .map(|c| FfiSavedCommand {
                        id: c.id,
                        name: c.name,
                    })
                    .collect(),
                note: l.note,
            },
            Kind::RunCommand(r) => Self::RunCommand { id: r.id },
            Kind::CommandResult(r) => Self::CommandResult {
                id: r.id,
                ok: r.ok,
                detail: r.detail,
            },
        })
    }

    fn into_proto(self) -> proto::Event {
        use proto::event::Kind;
        let kind = match self {
            Self::Notification {
                key,
                app_name,
                package,
                title,
                text,
                buttons,
            } => Kind::Notification(proto::Notification {
                key,
                app_name,
                package,
                title,
                text,
                buttons: (buttons.into_iter())
                    .map(|b| proto::NotifButton {
                        id: b.id,
                        title: b.title,
                        reply: b.reply,
                    })
                    .collect(),
            }),
            Self::NotificationRemoved { key } => {
                Kind::NotificationRemoved(proto::NotificationRemoved { key })
            }
            Self::NotificationAction {
                key,
                button_id,
                reply_text,
                dismiss,
            } => Kind::NotificationAction(proto::NotificationAction {
                key,
                button_id,
                reply_text,
                dismiss,
            }),
            Self::Clipboard { text } => Kind::Clipboard(proto::Clipboard { text }),
            Self::NowPlaying {
                active,
                app_name,
                title,
                artist,
                playing,
            } => Kind::NowPlaying(proto::NowPlaying {
                active,
                app_name,
                title,
                artist,
                playing,
            }),
            Self::MediaCommand { cmd } => Kind::MediaCommand(proto::MediaCommand {
                cmd: match cmd {
                    FfiMediaCmd::PlayPause => proto::media_command::Cmd::PlayPause,
                    FfiMediaCmd::Next => proto::media_command::Cmd::Next,
                    FfiMediaCmd::Previous => proto::media_command::Cmd::Previous,
                }
                .into(),
            }),
            Self::Battery { percent, charging } => {
                Kind::Battery(proto::Battery { percent, charging })
            }
            Self::Ring { start } => Kind::Ring(proto::Ring { start }),
            Self::Link { url } => Kind::Link(proto::Link { url }),
            Self::SmsThreadsRequest { limit } => {
                Kind::SmsThreadsRequest(proto::SmsThreadsRequest { limit })
            }
            Self::SmsThreads { threads } => Kind::SmsThreads(proto::SmsThreads {
                threads: threads.into_iter().map(Into::into).collect(),
            }),
            Self::SmsMessagesRequest { thread_id, limit } => {
                Kind::SmsMessagesRequest(proto::SmsMessagesRequest { thread_id, limit })
            }
            Self::SmsMessages {
                thread_id,
                messages,
            } => Kind::SmsMessages(proto::SmsMessages {
                thread_id,
                messages: messages.into_iter().map(Into::into).collect(),
            }),
            Self::SmsNew { message } => Kind::SmsNew(message.into()),
            Self::SmsSend { address, body } => Kind::SmsSend(proto::SmsSend { address, body }),
            Self::Call {
                state,
                number,
                name,
            } => Kind::Call(proto::Call {
                state: match state {
                    FfiCallState::Idle => proto::call::State::Idle,
                    FfiCallState::Ringing => proto::call::State::Ringing,
                    FfiCallState::Active => proto::call::State::Active,
                }
                .into(),
                number,
                name,
            }),
            Self::CallCommand { cmd } => Kind::CallCommand(proto::CallCommand {
                cmd: match cmd {
                    FfiCallCmd::Answer => proto::call_command::Cmd::Answer,
                    FfiCallCmd::Decline => proto::call_command::Cmd::Decline,
                }
                .into(),
            }),
            Self::CallLogRequest { limit } => Kind::CallLogRequest(proto::CallLogRequest { limit }),
            Self::CallLog { calls } => Kind::CallLog(proto::CallLog {
                calls: (calls.into_iter())
                    .map(|c| proto::CallEntry {
                        number: c.number,
                        name: c.name,
                        date_ms: c.date_ms,
                        duration_s: c.duration_s,
                        kind: match c.kind {
                            FfiCallKind::Incoming => proto::call_entry::Kind::Incoming,
                            FfiCallKind::Outgoing => proto::call_entry::Kind::Outgoing,
                            FfiCallKind::Missed => proto::call_entry::Kind::Missed,
                        }
                        .into(),
                    })
                    .collect(),
            }),
            Self::FsListRequest { path } => Kind::FsListRequest(proto::FsListRequest { path }),
            Self::FsList {
                path,
                entries,
                error,
            } => Kind::FsList(proto::FsList {
                path,
                entries: (entries.into_iter())
                    .map(|e| proto::FsEntry {
                        name: e.name,
                        dir: e.dir,
                        size: e.size,
                        modified_ms: e.modified_ms,
                    })
                    .collect(),
                error,
            }),
            Self::FsGet { paths } => Kind::FsGet(proto::FsGet { paths }),
            Self::WifiNetwork { ssid, password } => {
                Kind::WifiNetwork(proto::WifiNetwork { ssid, password })
            }
            Self::Dnd { on } => Kind::Dnd(proto::Dnd { on }),
            Self::SmsMarkRead { thread_id } => Kind::SmsMarkRead(proto::SmsMarkRead { thread_id }),
            Self::SmsRead { thread_id } => Kind::SmsRead(proto::SmsRead { thread_id }),
            Self::PhoneRunning { running } => Kind::PhoneRunning(proto::PhoneRunning { running }),
            Self::CallDial { number } => Kind::CallDial(proto::CallDial { number }),
            Self::ClipboardItem {
                id,
                reps,
                sensitive,
                expire_s,
            } => Kind::ClipboardItem(proto::ClipboardItem {
                id,
                reps: (reps.into_iter())
                    .map(|r| proto::Representation {
                        mime: r.mime,
                        data: r.data,
                    })
                    .collect(),
                sensitive,
                expire_s,
            }),
            Self::Code {
                code,
                sender,
                received_ms,
                expire_s,
            } => Kind::Code(proto::Code {
                code,
                sender,
                received_ms,
                expire_s,
            }),
            Self::PhoneLinkState { linked } => Kind::PhoneLink(proto::PhoneLinkState { linked }),
            Self::HotspotDetails { ssid, password } => {
                Kind::HotspotDetails(proto::HotspotDetails { ssid, password })
            }
            Self::HotspotRequest { automatic } => {
                Kind::HotspotRequest(proto::HotspotRequest { automatic })
            }
            Self::PhotoListRequest { limit } => {
                Kind::PhotoListRequest(proto::PhotoListRequest { limit })
            }
            Self::PhotoList { photos, note } => Kind::PhotoList(proto::PhotoList {
                photos: (photos.into_iter())
                    .map(|p| ferry_core::photos::photo(p.id, p.name, p.taken_ms, p.size, p.preview))
                    .collect(),
                note,
            }),
            Self::PhotoGet { ids } => Kind::PhotoGet(proto::PhotoGet { ids }),
            Self::CaptureRequest { scan, id, name } => {
                Kind::CaptureRequest(proto::CaptureRequest {
                    kind: if scan {
                        proto::capture_request::Kind::Scan
                    } else {
                        proto::capture_request::Kind::Photo
                    } as i32,
                    id,
                    name,
                })
            }
            Self::CaptureResult { id, ok, detail } => {
                Kind::CaptureResult(proto::CaptureResult { id, ok, detail })
            }
            Self::UnlockEnroll { public_key } => {
                Kind::UnlockEnroll(proto::UnlockEnroll { public_key })
            }
            Self::UnlockRequest {
                challenge,
                account,
                time_ms,
            } => Kind::UnlockRequest(proto::UnlockRequest {
                challenge,
                account,
                time_ms,
            }),
            Self::UnlockAnswer {
                challenge,
                ok,
                signature,
                detail,
            } => Kind::UnlockAnswer(proto::UnlockAnswer {
                challenge,
                ok,
                signature,
                detail,
            }),
            Self::MigrateReport {
                moved,
                skipped,
                finished,
            } => Kind::MigrateReport(proto::MigrateReport {
                moved: (moved.into_iter())
                    .map(|m| proto::MigrateMoved {
                        category: m.category,
                        count: m.count,
                        bytes: m.bytes,
                    })
                    .collect(),
                skipped: (skipped.into_iter())
                    .map(|m| proto::MigrateSkipped {
                        what: m.what,
                        count: m.count,
                        reason: m.reason,
                        route: m.route,
                    })
                    .collect(),
                finished,
            }),
            Self::CommandListRequest => Kind::CommandListRequest(proto::CommandListRequest {}),
            Self::CommandList { commands, note } => Kind::CommandList(proto::CommandList {
                commands: (commands.into_iter())
                    .map(|c| proto::SavedCommand {
                        id: c.id,
                        name: c.name,
                    })
                    .collect(),
                note,
            }),
            Self::RunCommand { id } => Kind::RunCommand(proto::RunCommand { id }),
            Self::CommandResult { id, ok, detail } => {
                Kind::CommandResult(proto::CommandResult { id, ok, detail })
            }
        };
        proto::Event { kind: Some(kind) }
    }
}

/// Phone as a remote: a command saved on a computer, as the phone lists it.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiSavedCommand {
    pub id: String,
    pub name: String,
}

/// Phone as a remote: one key press for a typed character (US layout), see `text_keys`.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiKeyStroke {
    pub hid: u16,
    pub modifiers: u8,
}

/// Phone as a remote: the key presses that type `text` on a computer (US layout; characters
/// with no key are left out).
#[uniffi::export]
pub fn text_keys(text: String) -> Vec<FfiKeyStroke> {
    text.chars()
        .filter_map(ferry_core::keymap::char_to_hid)
        .map(|(hid, modifiers)| FfiKeyStroke { hid, modifiers })
        .collect()
}

/// Instant hotspot on a computer: what to do now (see `HotspotWatch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiHotspotStep {
    Nothing,
    /// Send `FfiEvent::HotspotRequest { automatic }` to the phone, then try to join.
    AskPhone {
        automatic: bool,
    },
    /// Try to join the phone's hotspot now.
    TryJoin,
}

/// Instant hotspot on a computer: when to ask the phone and when to try joining its hotspot
/// (the rules in `ferry_core::hotspot`). Call `tick` every few seconds and on network changes.
#[derive(uniffi::Object, Default)]
pub struct HotspotWatch(std::sync::Mutex<ferry_core::hotspot::Watch>);

#[uniffi::export]
impl HotspotWatch {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// `now_ms`: a monotonic clock in milliseconds.
    pub fn tick(
        &self,
        online: bool,
        phone_reachable: bool,
        has_details: bool,
        automatic: bool,
        now_ms: u64,
    ) -> FfiHotspotStep {
        use ferry_core::hotspot::{Inputs, Step};
        let step = self.0.lock().unwrap().tick(Inputs {
            online,
            phone_reachable,
            has_details,
            automatic,
            now_ms,
        });
        match step {
            Step::Nothing => FfiHotspotStep::Nothing,
            Step::AskPhone { automatic } => FfiHotspotStep::AskPhone { automatic },
            Step::TryJoin => FfiHotspotStep::TryJoin,
        }
    }

    /// The person asked for the phone's hotspot.
    pub fn use_now(&self, now_ms: u64) {
        self.0.lock().unwrap().use_now(now_ms)
    }

    /// The person left the phone's hotspot: no automatic asks until back online another way.
    pub fn left_by_hand(&self) {
        self.0.lock().unwrap().left_by_hand()
    }

    /// True while joining is being tried.
    pub fn trying(&self, now_ms: u64) -> bool {
        self.0.lock().unwrap().trying(now_ms)
    }
}

/// Instant hotspot: why a hotspot name and password can't be used, or None when they can.
#[uniffi::export]
pub fn hotspot_details_problem(ssid: String, password: String) -> Option<String> {
    ferry_core::hotspot::valid_details(&ssid, &password)
        .err()
        .map(str::to_string)
}

/// Photos and scans: one of the phone's recent photos.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPhoto {
    pub id: String,
    pub name: String,
    /// Unix ms, 0 = unknown.
    pub taken_ms: i64,
    pub size: u64,
    /// JPEG, at most `photo_preview_px` on the long side and `photo_preview_max_bytes`; empty = none.
    pub preview: Vec<u8>,
}

/// Photos and scans: how many photos to list for a request of `limit` (0 = the most).
#[uniffi::export]
pub fn photo_list_len(limit: u32) -> u32 {
    ferry_core::photos::list_len(limit) as u32
}

/// Photos and scans: the longest side of a preview, in pixels.
#[uniffi::export]
pub fn photo_preview_px() -> u32 {
    ferry_core::photos::PREVIEW_PX
}

/// Photos and scans: the largest preview, in bytes.
#[uniffi::export]
pub fn photo_preview_max_bytes() -> u32 {
    ferry_core::photos::MAX_PREVIEW_BYTES as u32
}

/// Photos and scans: the file name a computer asks for ("Scan from Pixel 18.20.31.pdf").
#[uniffi::export]
pub fn capture_name(scan: bool, phone: String, time: String) -> String {
    ferry_core::photos::capture_name(scan, &phone, &time)
}

/// Photos and scans: `saved` is the capture named `expected` (maybe numbered "… (2)").
#[uniffi::export]
pub fn is_capture(saved: String, expected: String) -> bool {
    ferry_core::photos::is_capture(&saved, &expected)
}

/// Unlocking with the phone: the bytes the phone signs for one challenge.
#[uniffi::export]
pub fn unlock_message(
    computer_id: String,
    phone_id: String,
    account: String,
    challenge: Vec<u8>,
    time_ms: i64,
) -> Vec<u8> {
    ferry_core::unlock::message(&computer_id, &phone_id, &account, &challenge, time_ms)
}

/// Unlocking with the phone: the six digits both screens show for an unlock key.
#[uniffi::export]
pub fn unlock_code(public_key: Vec<u8>) -> String {
    ferry_core::unlock::code(&public_key)
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum FfiFileEvent {
    /// `peer` offered files.
    Offered {
        transfer_id: String,
        names: Vec<String>,
        total_bytes: u64,
        peer: String,
    },
    Progress {
        transfer_id: String,
        index: u32,
        done: u64,
        total: u64,
    },
    Saved {
        transfer_id: String,
        index: u32,
        path: String,
    },
    Failed {
        transfer_id: String,
        index: u32,
        error: String,
    },
    /// Our own send is starting (the receiver gets `Offered`).
    Sending {
        transfer_id: String,
        names: Vec<String>,
        total_bytes: u64,
    },
    /// Last event of a transfer a user cancelled, on either device.
    Cancelled { transfer_id: String, by_peer: bool },
}

impl From<FileEvent> for FfiFileEvent {
    fn from(e: FileEvent) -> Self {
        match e {
            FileEvent::Offered {
                transfer_id,
                peer,
                names,
                total_bytes,
            } => Self::Offered {
                transfer_id: hex::encode(transfer_id),
                names,
                total_bytes,
                peer,
            },
            FileEvent::Progress {
                transfer_id,
                index,
                done,
                total,
            } => Self::Progress {
                transfer_id: hex::encode(transfer_id),
                index,
                done,
                total,
            },
            FileEvent::Saved {
                transfer_id,
                index,
                path,
            } => Self::Saved {
                transfer_id: hex::encode(transfer_id),
                index,
                path: path.to_string_lossy().into_owned(),
            },
            FileEvent::Failed {
                transfer_id,
                index,
                error,
            } => Self::Failed {
                transfer_id: hex::encode(transfer_id),
                index,
                error,
            },
            FileEvent::Sending {
                transfer_id,
                names,
                total_bytes,
            } => Self::Sending {
                transfer_id: hex::encode(transfer_id),
                names,
                total_bytes,
            },
            FileEvent::Cancelled {
                transfer_id,
                by_peer,
            } => Self::Cancelled {
                transfer_id: hex::encode(transfer_id),
                by_peer,
            },
        }
    }
}

/// This device's links, from the app's network-change callback (P1, T6).
#[derive(Debug, Clone, Default, uniffi::Record)]
pub struct FfiLinkInfo {
    /// "wifi_2g", "wifi_5g", "wifi_6g", "bt_le", "usb", "ethernet"; unknown strings are ignored.
    pub radios: Vec<String>,
    /// Current Wi-Fi BSSID ("aa:bb:cc:dd:ee:ff"), if the OS gives it; only a keyed hash leaves.
    pub bssid: Option<String>,
    pub channels_mhz: Vec<u32>,
    pub can_host: bool,
    pub can_join: bool,
}

impl From<FfiLinkInfo> for ferry_core::node::LocalLink {
    fn from(l: FfiLinkInfo) -> Self {
        use ferry_core::proto::Radio;
        let radios = (l.radios.iter())
            .filter_map(|r| match r.as_str() {
                "wifi_2g" => Some(Radio::Wifi2g),
                "wifi_5g" => Some(Radio::Wifi5g),
                "wifi_6g" => Some(Radio::Wifi6g),
                "bt_le" => Some(Radio::BtLe),
                "usb" => Some(Radio::Usb),
                "ethernet" => Some(Radio::Ethernet),
                _ => None,
            })
            .collect();
        let bssid = l.bssid.and_then(|b| {
            let bytes: Vec<u8> = (b.split([':', '-']))
                .filter_map(|x| u8::from_str_radix(x, 16).ok())
                .collect();
            // 02:00:00:00:00:00 is what Android reports without location access
            (bytes.len() == 6 && bytes != [2, 0, 0, 0, 0, 0] && bytes != [0; 6]).then_some(bytes)
        });
        Self {
            radios,
            bssid,
            channels_mhz: l.channels_mhz,
            can_host: l.can_host,
            can_join: l.can_join,
        }
    }
}

/// One row of the capability table with a peer (what the UI may offer).
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiCapability {
    pub id: String,
    pub label: String,
    pub available: bool,
    pub reason: String,
}

/// What the live session says about a peer.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiPeerSession {
    pub platform: String,
    pub os_version: String,
    pub features: Vec<String>,
    pub same_network: bool,
    pub peer_can_host: bool,
    pub auto_accept_files: bool,
    pub allow_input: bool,
    pub allow_camera: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiPeer {
    pub id: String,
    pub name: String,
    pub paired_at_unix: i64,
    pub last_addrs: Vec<String>,
    /// From the peer's last Hello (`ios`, `android`, ...); empty before the first session.
    /// A send to an iPhone that doesn't answer says "Open Ferry on the iPhone" (P7.2).
    pub platform: String,
}

impl From<TrustedPeer> for FfiPeer {
    fn from(p: TrustedPeer) -> Self {
        Self {
            id: p.id,
            name: p.name,
            paired_at_unix: p.paired_at_unix,
            last_addrs: p.last_addrs.iter().map(ToString::to_string).collect(),
            platform: p.platform,
        }
    }
}

const STREAM_BUF: usize = 256 * 1024;
const SLOW_STREAM_BUF: usize = 16 * 1024;
/// Largest write handed to the app's [`ByteSink`].
const SINK_CHUNK: usize = 16 * 1024;

/// Implemented by the app around its socket (e.g. Bluetooth L2CAP).
#[uniffi::export(foreign)]
pub trait ByteSink: Send + Sync {
    /// Write all of `data` to the socket; false if it's closed.
    fn write(&self, data: Vec<u8>) -> bool;
    /// The bridge ended: close the socket.
    fn finish(&self);
}

#[derive(uniffi::Object)]
pub struct StreamBridge {
    to_core: tokio::sync::Mutex<Option<tokio::io::WriteHalf<tokio::io::DuplexStream>>>,
    peer: tokio::sync::Mutex<
        Option<tokio::sync::oneshot::Receiver<std::result::Result<String, String>>>,
    >,
}

#[uniffi::export(async_runtime = "tokio")]
impl StreamBridge {
    /// Bytes read from the socket. Errors once the bridge has ended.
    pub async fn push(&self, data: Vec<u8>) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        let mut w = self.to_core.lock().await;
        let w = w.as_mut().ok_or_else(|| FerryError::msg("bridge closed"))?;
        Ok(w.write_all(&data).await.map_err(anyhow::Error::from)?)
    }

    /// The socket closed (or the app is done): ends the bridge.
    pub async fn finish(&self) {
        use tokio::io::AsyncWriteExt;
        // Dropping a split half alone doesn't close the duplex (the read half keeps it
        // alive), so shut down explicitly: the core then reads EOF and tears the bridge down.
        if let Some(mut w) = self.to_core.lock().await.take() {
            let _ = w.shutdown().await;
        }
    }

    /// The paired device on the other end, once the bridge hello completes (first call only).
    pub async fn wait_peer(&self) -> Result<String> {
        let rx = self
            .peer
            .lock()
            .await
            .take()
            .ok_or_else(|| FerryError::msg("already awaited"))?;
        rx.await
            .map_err(|_| FerryError::msg("bridge task ended"))?
            .map_err(FerryError::msg)
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiUsbLink {
    pub serial: String,
    pub peer_id: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSource {
    pub path: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiTxt {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSendReport {
    pub files_sent: u32,
    pub bytes_sent: u64,
    pub elapsed_ms: u64,
    /// Files the other device couldn't save, as "name: reason" (end screen).
    pub failed: Vec<String>,
}

/// A transfer id as the app sees it: 32 hex chars (dashes ignored, so a UUID string works).
fn parse_tid(s: &str) -> Result<[u8; 16]> {
    let hex: String = s.chars().filter(|&c| c != '-').collect();
    hex::decode(&hex)
        .ok()
        .and_then(|b| <[u8; 16]>::try_from(b).ok())
        .ok_or_else(|| FerryError::msg(format!("bad transfer id {s:?}")))
}

fn confirm_fn(delegate: Arc<dyn FerryDelegate>) -> ConfirmFn {
    Arc::new(move |p: PairingPrompt| {
        let d = delegate.clone();
        Box::pin(async move { d.confirm_pairing(p.peer_name, p.code).await })
    })
}

#[derive(uniffi::Object)]
pub struct FerryNode {
    node: Arc<Node>,
    delegate: Arc<dyn FerryDelegate>,
}

#[uniffi::export(async_runtime = "tokio")]
impl FerryNode {
    #[uniffi::constructor]
    /// `key_store`: where keys live (P3). With one, pre-P3 key files in `data_dir` are moved
    /// into it on the first start and deleted; without one they stay 0600 files there.
    pub async fn start(
        data_dir: String,
        device_name: String,
        download_dir: String,
        delegate: Arc<dyn FerryDelegate>,
        key_store: Option<Arc<dyn FfiKeyStore>>,
    ) -> Result<Arc<Self>> {
        let d = delegate.clone();
        let events: EventSink = Arc::new(move |e| d.on_file_event(e.into()));
        // Phase 0: accept every item; the core only lets paired peers open a session.
        let accept: AcceptFn = Arc::new(|offer| vec![true; offer.items.len()]);
        let node = Node::start(NodeConfig {
            data_dir: data_dir.into(),
            device_name,
            download_dir: download_dir.into(),
            accept,
            events,
            confirm_pairing: confirm_fn(delegate.clone()),
            on_screen: {
                let d = delegate.clone();
                Arc::new(move |peer, s| d.on_screen_stream(peer, Arc::new(s.into())))
            },
            on_event: {
                let d = delegate.clone();
                Arc::new(move |peer, ev| {
                    if let Some(ev) = FfiEvent::from_proto(ev) {
                        d.on_event(peer, ev);
                    }
                })
            },
            device: Default::default(),
            key_store: key_store
                .map(|k| Arc::new(AppKeys(k)) as Arc<dyn ferry_core::keystore::KeyStore>),
            notices: {
                let d = delegate.clone();
                Arc::new(move |n| d.on_notice(n.into()))
            },
        })
        .await?;
        Ok(Arc::new(Self { node, delegate }))
    }

    pub fn device_name(&self) -> String {
        self.node.device_name()
    }

    /// This device's id, as other devices know it (for `unlock_message`).
    pub fn device_id(&self) -> String {
        self.node.device_id()
    }

    /// `ferry://pair?...` ticket for a QR code; valid 10 minutes, single use.
    pub fn new_pairing_ticket(&self) -> Result<String> {
        Ok(self.node.new_pairing_ticket()?)
    }

    /// Scanner side. The delegate's `confirm_pairing` is asked to compare codes.
    pub async fn pair_with_ticket(&self, ticket: String) -> Result<FfiPeer> {
        let peer = self
            .node
            .pair_with_ticket(&ticket, confirm_fn(self.delegate.clone()))
            .await?;
        Ok(peer.into())
    }

    /// The pairing screen closed: the ticket stops working at once.
    pub fn cancel_pairing_ticket(&self) {
        self.node.cancel_pairing_ticket();
    }

    /// Typed-code pairing, showing side: 8 digits to show, valid 10 minutes, single use.
    /// Advertise `pairing_txt()` (Bonjour / NsdManager) while it is shown.
    pub fn start_pairing_code(&self) -> String {
        self.node.start_pairing_code()
    }

    pub fn stop_pairing_code(&self) {
        self.node.stop_pairing_code();
    }

    pub fn pairing_code_live(&self) -> bool {
        self.node.pairing_code_live()
    }

    /// TXT record of the pairing-mode advert (v=1, p=1, id, name; no part of the code).
    pub fn pairing_txt(&self) -> Vec<FfiTxt> {
        self.node
            .pairing_txt()
            .into_iter()
            .map(|(key, value)| FfiTxt { key, value })
            .collect()
    }

    /// A natively discovered TXT record, if it is a pairing-mode advert (addrs left empty).
    pub fn parse_pairing_txt(&self, txt: Vec<FfiTxt>) -> Option<FfiPairingDevice> {
        let get = |k: &str| txt.iter().find(|t| t.key == k).map(|t| t.value.as_str());
        let (id, name) = ferry_core::discovery::parse_pairing_txt(get)?;
        (id.to_z32() != self.node.device_id()).then(|| FfiPairingDevice {
            id: id.to_z32(),
            name,
            addrs: Vec::new(),
        })
    }

    /// P13.3: a natively discovered TXT record, if its device receives from anyone (addrs left
    /// empty).
    pub fn parse_drop_txt(&self, txt: Vec<FfiTxt>) -> Option<FfiPairingDevice> {
        let get = |k: &str| txt.iter().find(|t| t.key == k).map(|t| t.value.as_str());
        let (id, name) = ferry_core::discovery::parse_drop_txt(get)?;
        (id.to_z32() != self.node.device_id()).then(|| FfiPairingDevice {
            id: id.to_z32(),
            name,
            addrs: Vec::new(),
        })
    }

    /// P13.3: devices the core's own mDNS saw receiving from anyone (Mac).
    pub fn drop_targets(&self) -> Vec<FfiPairingDevice> {
        self.node
            .drop_targets()
            .into_iter()
            .map(|d| FfiPairingDevice {
                id: d.id,
                name: d.name,
                addrs: d.addrs.iter().map(ToString::to_string).collect(),
            })
            .collect()
    }

    /// P13.3: who decides about offers from devices that aren't paired.
    pub fn set_drop_handler(&self, handler: Arc<dyn FfiDropHandler>) {
        let (a, e) = (handler.clone(), handler);
        self.node.set_drop_handler(
            Arc::new(move |o: ferry_core::drop::DropOffer| {
                let a = a.clone();
                Box::pin(async move {
                    a.ask(
                        o.from,
                        o.via == ferry_core::drop::Via::Browser,
                        o.files.into_iter().map(|f| f.name).collect(),
                        o.total,
                    )
                    .await
                })
            }),
            Arc::new(move |ev| match ev {
                ferry_core::drop::DropEvent::Saved { from, path } => {
                    e.on_saved(from, path.to_string_lossy().into_owned())
                }
                ferry_core::drop::DropEvent::Failed { from, error } => e.on_failed(from, error),
                ferry_core::drop::DropEvent::Closed => e.on_closed(),
            }),
        );
    }

    /// P13.3: receive from anyone for 10 minutes (again = 10 more). Register the pairing-mode
    /// record (`pairing_txt`, which now carries `r=1`) while it's open, where discovery is native.
    pub async fn open_drop(&self) -> Result<FfiDropWindow> {
        Ok(self.node.open_drop().await?.into())
    }

    pub fn close_drop(&self) {
        self.node.close_drop()
    }

    pub fn drop_window(&self) -> Option<FfiDropWindow> {
        self.node.drop_window().map(Into::into)
    }

    /// P13.3: share files on the share page (opens the window if needed).
    pub async fn share_files(&self, paths: Vec<String>) -> Result<FfiDropWindow> {
        let paths: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
        Ok(self.node.share_files(&paths).await?.into())
    }

    /// P13.3: send files to a device receiving from anyone; its person says yes first. Returns
    /// the names it saved them as.
    pub async fn send_drop(
        &self,
        peer_id: String,
        addrs: Vec<String>,
        paths: Vec<String>,
    ) -> Result<Vec<String>> {
        let addrs = addrs.iter().filter_map(|a| a.parse().ok()).collect();
        let paths: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
        Ok(self.node.send_drop(&peer_id, addrs, &paths).await?)
    }

    /// Devices the core's own mDNS saw in pairing mode (Mac); Android lists them natively.
    pub fn pairing_devices(&self) -> Vec<FfiPairingDevice> {
        self.node
            .pairing_devices()
            .into_iter()
            .map(|d| FfiPairingDevice {
                id: d.id,
                name: d.name,
                addrs: d.addrs.iter().map(ToString::to_string).collect(),
            })
            .collect()
    }

    /// Typed-code pairing, typing side. Errors `WrongCode` / `CodeBurnt` for the UI.
    pub async fn pair_with_code(
        &self,
        peer_id: String,
        addrs: Vec<String>,
        code: String,
    ) -> Result<FfiPeer> {
        let addrs: Vec<SocketAddr> = addrs.iter().filter_map(|a| a.parse().ok()).collect();
        Ok(self
            .node
            .pair_with_code(&peer_id, addrs, &code)
            .await?
            .into())
    }

    pub fn peers(&self) -> Vec<FfiPeer> {
        self.node.peers().into_iter().map(Into::into).collect()
    }

    pub fn forget_peer(&self, peer_id: String) -> Result<()> {
        Ok(self.node.forget_peer(&peer_id)?)
    }

    /// `addrs` are "ip:port" strings from Bonjour / NsdManager.
    pub fn add_peer_addrs(&self, peer_id: String, addrs: Vec<String>) -> Result<()> {
        let addrs = addrs
            .iter()
            .map(|a| {
                a.parse::<SocketAddr>()
                    .map_err(|e| anyhow::anyhow!("bad address {a:?}: {e}"))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(self.node.add_peer_addrs(&peer_id, addrs)?)
    }

    pub fn presence_txt(&self) -> Vec<FfiTxt> {
        self.node
            .presence_txt()
            .into_iter()
            .map(|(key, value)| FfiTxt { key, value })
            .collect()
    }

    pub fn port(&self) -> u16 {
        self.node.port()
    }

    /// Bluetooth service UUID to advertise (Mac); rotates every 15 min, so re-read it then.
    pub fn presence_ble_uuid(&self) -> String {
        self.node.presence_ble_uuid()
    }

    /// P7: serve this (16 bytes, nonce || tag) as the presence characteristic in the fixed
    /// Ferry service, so a backgrounded iPhone can tell which paired device it found. Rotates
    /// with the presence UUID.
    pub fn presence_char_value(&self) -> Vec<u8> {
        self.node.presence_char_value()
    }

    /// P7 (iPhone): the paired peer serving this presence characteristic value.
    pub fn match_presence_char(&self, value: Vec<u8>) -> Option<String> {
        self.node.match_presence_char(&value)
    }

    /// P7: an iPhone or iPad is paired, so advertise the fixed Ferry service UUID too.
    pub fn apple_phone_paired(&self) -> bool {
        self.node.apple_phone_paired()
    }

    /// Paired peer that advertised this Bluetooth service UUID (phone scan results).
    pub fn match_presence_ble(&self, uuid: String) -> Option<String> {
        self.node.match_presence_ble(&uuid)
    }

    /// Fixed first 4 bytes of every Ferry Bluetooth UUID, as hex: the phone's scan-filter mask.
    pub fn ble_prefix(&self) -> String {
        hex::encode(ferry_core::discovery::BLE_PREFIX)
    }

    /// Paired peer a natively discovered TXT record belongs to (Android NsdManager).
    pub fn match_presence(&self, txt: Vec<FfiTxt>) -> Option<String> {
        let txt: Vec<(String, String)> = txt.into_iter().map(|t| (t.key, t.value)).collect();
        self.node.match_presence(&txt)
    }

    /// `transfer_id`: 32 hex chars chosen by the app (e.g. a UUID without dashes), so it can
    /// match events and `cancel_transfer` to this send; `None` = random.
    pub async fn send_files(
        &self,
        peer_id: String,
        paths: Vec<String>,
        transfer_id: Option<String>,
    ) -> Result<FfiSendReport> {
        let files = paths
            .into_iter()
            .map(|p| FfiSource {
                path: p,
                name: None,
            })
            .collect();
        self.send_named(peer_id, files, transfer_id).await
    }

    /// Cancel a live transfer (either direction) by its hex id; false if none has it. Both
    /// devices then get a `Cancelled` event, and the receiver deletes the partial files.
    pub fn cancel_transfer(&self, transfer_id: String) -> bool {
        parse_tid(&transfer_id).is_ok_and(|id| self.node.cancel_transfer(&id))
    }

    /// Send with display names (Android: path `/proc/self/fd/N` + the document's name).
    /// Carry the session over an app-owned byte stream (Bluetooth L2CAP). Feed bytes read from
    /// the socket to `push`; the core writes outgoing bytes through `sink`. `label` e.g. "ble:<addr>".
    /// Async so it runs on the tokio runtime: it spawns the bridge tasks.
    pub async fn open_stream_bridge(
        &self,
        label: String,
        sink: Arc<dyn ByteSink>,
    ) -> Arc<StreamBridge> {
        // Bluetooth (P4.3): a small pipe, so the core's capped queue (not this buffer) decides
        // what waits for the radio and events aren't stuck behind file data
        let buf = if label.starts_with("ble:") {
            SLOW_STREAM_BUF
        } else {
            STREAM_BUF
        };
        let (core_end, app_end) = tokio::io::duplex(buf);
        let (mut from_core, to_core) = tokio::io::split(app_end);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let node = self.node.clone();
        tokio::spawn(async move {
            let _ = done_tx.send(
                node.attach_stream(core_end, label)
                    .await
                    .map_err(|e| format!("{e:#}")),
            );
        });
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            // core → socket; the sink may block on the radio, so call it off the async workers
            loop {
                let mut chunk = Vec::with_capacity(SINK_CHUNK);
                if !matches!(from_core.read_buf(&mut chunk).await, Ok(n) if n > 0) {
                    break;
                }
                let s = sink.clone();
                if !tokio::task::spawn_blocking(move || s.write(chunk))
                    .await
                    .unwrap_or(false)
                {
                    break;
                }
            }
            sink.finish();
        });
        Arc::new(StreamBridge {
            to_core: tokio::sync::Mutex::new(Some(to_core)),
            peer: tokio::sync::Mutex::new(Some(done_rx)),
        })
    }

    /// Re-announce our addresses to a paired peer after a network change (fresh session).
    /// Call on every OS network-change signal (T6). Updates peers in place where they speak
    /// control.v2/1, re-handshakes with the others, and probes the subnet 30 s later for peers
    /// nothing has seen.
    pub async fn network_changed(&self, link: Option<FfiLinkInfo>) {
        self.node.network_changed(link.map(Into::into)).await;
    }

    /// This device's links at start, before any session (later: `network_changed`).
    pub fn set_link(&self, link: FfiLinkInfo) {
        self.node.set_link(link.into());
    }

    /// Give the core this device's radios for the direct Wi-Fi link (P5). Call right after
    /// `start`: only sessions that begin afterwards offer the link to peers.
    pub fn set_direct_link(&self, link: Option<Arc<dyn FfiDirectLink>>) {
        self.node.set_direct_link(
            link.map(|l| Arc::new(AppDirect(l)) as Arc<dyn ferry_core::upgrade::DirectLink>),
        );
    }

    /// Ask for a direct Wi-Fi link with `peer_id` and wait until it is up or has failed.
    /// Big transfers ask on their own; call this before screen control or the camera.
    pub async fn request_direct_link(
        &self,
        peer_id: String,
        purpose: FfiPurpose,
        bytes: u64,
    ) -> FfiUpgradeOutcome {
        match self
            .node
            .request_direct_link(&peer_id, purpose.into(), bytes)
            .await
        {
            Ok(()) => FfiUpgradeOutcome::Up,
            Err(r) => r.into(),
        }
    }

    /// The direct link with `peer_id`, if one is starting or up.
    pub fn direct_link_status(&self, peer_id: String) -> Option<FfiDirectStatus> {
        use ferry_core::upgrade::{Role, Status};
        self.node.direct_link_status(&peer_id).map(|s| match s {
            Status::Starting(r) => FfiDirectStatus {
                hosting: r == Role::Host,
                up: false,
            },
            Status::Up(r) => FfiDirectStatus {
                hosting: r == Role::Host,
                up: true,
            },
        })
    }

    /// `ios` or `ipados` on Apple mobile; the OS version is shown to peers. From the next session on.
    pub fn set_platform(&self, platform: String, os_version: String) {
        self.node.set_platform(&platform, &os_version);
    }

    /// What this device and `peer_id` can do together; offer only rows with `available`.
    pub fn capabilities(&self, peer_id: String) -> Vec<FfiCapability> {
        (self.node.capabilities(&peer_id).into_iter())
            .map(|c| FfiCapability {
                id: c.id.into(),
                label: c.label.into(),
                available: c.available,
                reason: c.reason,
            })
            .collect()
    }

    /// Unlocking with the phone: `peer_id` is reached over USB, Bluetooth or the same local
    /// network right now (never only over the relay).
    pub fn nearby(&self, peer_id: String) -> bool {
        self.node.nearby(&peer_id)
    }

    /// What the live connection to `peer_id` runs over; none while it isn't connected.
    pub fn route(&self, peer_id: String) -> Option<FfiRoute> {
        self.node.route(&peer_id).map(Into::into)
    }

    /// The live session's view of `peer_id`; none while not connected.
    pub fn peer_session(&self, peer_id: String) -> Option<FfiPeerSession> {
        self.node.peer_session(&peer_id).map(|p| FfiPeerSession {
            platform: p.platform,
            os_version: p.os_version,
            features: p.features,
            same_network: p.same_network,
            peer_can_host: p.link.can_host,
            auto_accept_files: p.settings.auto_accept_files,
            allow_input: p.settings.allow_input,
            allow_camera: p.settings.allow_camera,
        })
    }

    pub async fn check_in(&self, peer_id: String) -> Result<()> {
        Ok(self.node.check_in(&peer_id).await?)
    }

    /// P10, computer: use a paired Android phone remotely (developer mode). `adb_path` empty =
    /// find adb. The video goes to `video`.
    pub async fn open_remote_phone(
        &self,
        peer_id: String,
        adb_path: String,
        max_size: u16,
        screen_off: bool,
        video: Arc<dyn FfiRemoteVideo>,
    ) -> Result<Arc<RemoteSession>> {
        #[cfg(target_os = "android")]
        {
            let _ = (peer_id, adb_path, max_size, screen_off, video);
            Err(FerryError::msg("a phone can't control another phone"))
        }
        #[cfg(not(target_os = "android"))]
        {
            let explicit = (!adb_path.is_empty()).then(|| std::path::PathBuf::from(&adb_path));
            let adb = ferry_core::adb::find_adb(explicit.as_deref())?;
            let options = ferry_core::remote::Options {
                max_size,
                screen_off,
                ..Default::default()
            };
            let phone = ferry_core::remote::RemotePhone::start(
                &self.node,
                &peer_id,
                &adb,
                &options,
                move |r| {
                    use ferry_core::media::Record;
                    match r {
                        Record::Header(h) => {
                            video.on_header(h.codec as u8, h.width, h.height, h.rotation)
                        }
                        Record::Frame(f) => video.on_frame(f.pts_us, f.flags, f.data),
                    }
                },
            )
            .await?;
            Ok(Arc::new(RemoteSession {
                phone: tokio::sync::Mutex::new(Some(phone)),
            }))
        }
    }

    /// P10.1, phone: this phone's wireless debugging port (`port` 0 turns the tunnel off).
    pub fn set_adb_target(&self, port: u16) {
        let target = (port != 0).then(|| std::net::SocketAddr::from(([127, 0, 0, 1], port)));
        self.node.set_adb_target(target);
    }

    /// P10.1, phone: the computers with Remote phone turned on (off by default).
    pub fn set_remote_phone_peers(&self, peer_ids: Vec<String>) {
        self.node.set_remote_phone_peers(peer_ids);
    }

    /// P11, phone: the app's camera; `None` when the app can't capture (iPhone in the
    /// background), which ends a running session.
    pub fn set_camera_source(&self, source: Option<Arc<dyn FfiCameraSource>>) {
        self.node.set_camera_source(source.map(|s| {
            Arc::new(CameraSourceAdapter(s)) as Arc<dyn ferry_core::camera::CameraSource>
        }));
    }

    /// P12, new phone: accept and import `from`'s new-phone batches (`None` ends the mode).
    pub fn set_migrate_from(
        &self,
        from: Option<String>,
        importer: Option<Arc<dyn FfiMigrateImporter>>,
    ) -> Result<()> {
        let import: ferry_core::migrate::ImportFn = match importer {
            Some(i) => Arc::new(move |p: &std::path::Path, c, ms| {
                i.import_file(p.to_string_lossy().into_owned(), c.name().to_string(), ms)
            }),
            None => Arc::new(|_: &std::path::Path, _, _| false),
        };
        Ok(self.node.set_migrate_from(from.as_deref(), import)?)
    }

    /// P12, old phone: which of `ids` haven't moved to `peer_id` yet (a stopped run resumes).
    pub fn migrate_pending(&self, peer_id: String, ids: Vec<String>) -> Result<Vec<String>> {
        Ok(self.node.migrate_pending(&peer_id, &ids)?)
    }

    /// P12, old phone: start over with `peer_id`.
    pub fn migrate_reset(&self, peer_id: String) -> Result<()> {
        Ok(self.node.migrate_reset(&peer_id)?)
    }

    /// P12, old phone: send one chunk of exported items; send the report with `send_event`
    /// (FfiEvent::MigrateReport) at the end.
    pub async fn send_migrate(
        &self,
        peer_id: String,
        items: Vec<FfiMigrateItem>,
    ) -> Result<FfiMigrateSent> {
        let items: Vec<ferry_core::migrate::MigrateItem> = items
            .into_iter()
            .map(|i| ferry_core::migrate::MigrateItem {
                id: i.id,
                category: ferry_core::migrate::Category::from_name(&i.category)
                    .unwrap_or(ferry_core::migrate::Category::Files),
                path: i.path.into(),
                name: i.name,
            })
            .collect();
        let r = self.node.send_migrate(&peer_id, &items).await?;
        Ok(FfiMigrateSent {
            arrived: r.arrived,
            failed: r
                .failed
                .into_iter()
                .map(|(i, w)| format!("{i}: {w}"))
                .collect(),
            bytes: r.bytes,
        })
    }

    /// Phone audio, phone side: the app's capture; `None` ends a running session.
    pub fn set_audio_source(&self, source: Option<Arc<dyn FfiAudioSource>>) {
        self.node.set_audio_source(
            source.map(|s| {
                Arc::new(AudioSourceAdapter(s)) as Arc<dyn ferry_core::audio::AudioSource>
            }),
        );
    }

    /// Phone audio, phone side: the computers with Sound turned on (off by default).
    pub fn set_audio_peers(&self, peer_ids: Vec<String>) {
        self.node.set_audio_peers(peer_ids);
    }

    /// Phone audio, computer side: play a paired phone's sound here (48 kHz stereo asked; the
    /// first `on_format` says what comes). Waits while the phone asks its person.
    pub async fn open_audio(
        &self,
        peer_id: String,
        sink: Arc<dyn FfiAudioSink>,
    ) -> Result<Arc<AudioSession>> {
        use ferry_core::audio::Record;
        let samples = sink.clone();
        let s = self
            .node
            .open_audio(
                &peer_id,
                ferry_core::audio::AudioStart::default(),
                move |r| match r {
                    Record::Format(f) => samples.on_format(f.sample_rate, f.channels),
                    Record::Chunk(c) => samples.on_chunk(c.pts_us, c.data),
                },
                move |why| sink.on_end(why),
            )
            .await?;
        Ok(Arc::new(AudioSession(s)))
    }

    /// P11, phone: the computers with Camera turned on (off by default).
    pub fn set_camera_peers(&self, peer_ids: Vec<String>) {
        self.node.set_camera_peers(peer_ids);
    }

    /// P11, desktop: start a paired phone's camera. lens 0 back, 1 front, 2 external; codec 1
    /// H.264, 2 HEVC. The phone picks the nearest size it can do (the first header says which).
    #[allow(clippy::too_many_arguments)]
    pub async fn open_camera(
        &self,
        peer_id: String,
        lens: u8,
        width: u16,
        height: u16,
        fps: u8,
        codec: u8,
        sink: Arc<dyn FfiCameraSink>,
    ) -> Result<Arc<CameraSession>> {
        use ferry_core::media::{Codec, Record};
        let req = ferry_core::camera::CameraStart {
            session: 0,
            lens: ferry_core::camera::Lens::from_u8(lens),
            width,
            height,
            fps,
            codec: if codec == 2 { Codec::Hevc } else { Codec::H264 },
        };
        let frames = sink.clone();
        let s = self
            .node
            .open_camera(
                &peer_id,
                req,
                move |r| match r {
                    Record::Header(h) => {
                        frames.on_header(h.codec as u8, h.width, h.height, h.rotation)
                    }
                    Record::Frame(f) => frames.on_frame(f.pts_us, f.flags, f.data),
                },
                move |why| sink.on_end(why),
            )
            .await?;
        Ok(Arc::new(CameraSession(s)))
    }

    /// P9: use this computer's mouse and keyboard on a paired computer (FSP2).
    pub async fn open_control(
        &self,
        peer_id: String,
        listener: Arc<dyn FfiControlListener>,
    ) -> Result<Arc<ControlLink>> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let link = ferry_core::fsp2::SourceLink::connect(&self.node, &peer_id, tx).await?;
        let (width, height) = link.target_size;
        tokio::spawn(async move {
            use ferry_core::fsp2::SourceEvent;
            while let Some(ev) = rx.recv().await {
                match ev {
                    SourceEvent::Returned { edge, fraction } => {
                        listener.on_returned(edge.into(), fraction)
                    }
                    SourceEvent::Ended { reason, detail } => listener.on_ended(reason, detail),
                    SourceEvent::CrossAcked { .. } => {}
                }
            }
        });
        Ok(Arc::new(ControlLink {
            link: std::sync::Mutex::new(Some(link)),
            width,
            height,
        }))
    }

    /// Mac: open a screen stream (Share Cursor control) to a paired phone.
    pub async fn open_screen(&self, peer_id: String) -> Result<Arc<ScreenStream>> {
        Ok(Arc::new(self.node.open_screen(&peer_id).await?.into()))
    }

    /// Send one event to a paired peer over the shared session.
    pub async fn send_event(&self, peer_id: String, event: FfiEvent) -> Result<()> {
        Ok(self.node.send_event(&peer_id, &event.into_proto()).await?)
    }

    // The doc for send_named sits on open_stream_bridge above; UniFFI hashes doc comments
    // into the API checksums, so moving it means regenerating the app bindings.
    pub async fn send_named(
        &self,
        peer_id: String,
        files: Vec<FfiSource>,
        transfer_id: Option<String>,
    ) -> Result<FfiSendReport> {
        let files: Vec<(PathBuf, Option<String>)> = files
            .into_iter()
            .map(|f| (PathBuf::from(f.path), f.name))
            .collect();
        let tid = transfer_id.as_deref().map(parse_tid).transpose()?;
        let r = self.node.send_named(&peer_id, &files, tid).await?;
        Ok(FfiSendReport {
            files_sent: r.files_sent,
            bytes_sent: r.bytes_sent,
            elapsed_ms: r.elapsed.as_millis() as u64,
            failed: r
                .failed
                .into_iter()
                .map(|(n, why)| format!("{n}: {why}"))
                .collect(),
        })
    }

    /// Pauses (true) or continues (false) a send: paused, no new file starts and the other
    /// device keeps what it has. False if no such send is running (or the peer is older).
    pub fn pause_transfer(&self, transfer_id: String, paused: bool) -> Result<bool> {
        Ok(self.node.pause_transfer(&parse_tid(&transfer_id)?, paused))
    }

    /// Per-device choice: accept files from `peer_id` without asking (true) or ask (false).
    pub fn set_auto_accept(&self, peer_id: String, on: bool) {
        self.node.files().set_auto_accept(&peer_id, on);
    }

    /// Phone side: listen for the Mac's USB bridge (127.0.0.1:47100 through adb forward).
    pub async fn usb_serve(&self) -> Result<()> {
        Ok(self.node.usb_serve(ferry_core::usb::USB_PORT).await?)
    }

    /// Mac side: watch adb for plugged-in phones and attach them. `adb_path` empty = auto.
    /// Async so it runs on the tokio runtime: the watcher spawns tasks.
    pub async fn usb_watch(&self, adb_path: Option<String>) -> Result<()> {
        Ok(self.node.usb_watch(adb_path.map(PathBuf::from))?)
    }

    pub fn usb_links(&self) -> Vec<FfiUsbLink> {
        self.node
            .usb_links()
            .into_iter()
            .map(|l| FfiUsbLink {
                serial: l.serial,
                peer_id: l.peer_id,
            })
            .collect()
    }

    /// Mac side: open a fresh pairing ticket on the USB phone (no QR scan).
    pub async fn usb_push_ticket(&self, serial: Option<String>) -> Result<()> {
        Ok(self.node.usb_push_ticket(serial).await?)
    }

    pub async fn shutdown(&self) {
        self.node.shutdown().await;
    }
}

/// The adb the USB bridge uses (same search as `usb_watch(None)`), for the Mac's `adb pull`
/// fast path; `None` if there is none.
#[uniffi::export]
pub fn adb_path() -> Option<String> {
    #[cfg(target_os = "android")]
    return None;
    #[cfg(not(target_os = "android"))]
    ferry_core::adb::find_adb(None)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

#[uniffi::export]
pub fn core_version() -> String {
    format!(
        "{} (protocol {})",
        env!("CARGO_PKG_VERSION"),
        ferry_core::PROTOCOL_VERSION
    )
}

/// P9: a macOS virtual key code (kVK) for a USB HID usage, and back.
#[uniffi::export]
pub fn hid_to_mac_key(hid: u16) -> Option<u16> {
    ferry_core::keymap::hid_to_mac(hid)
}

#[uniffi::export]
pub fn mac_key_to_hid(kvk: u16) -> Option<u16> {
    ferry_core::keymap::mac_to_hid(kvk)
}

/// P8.2: the one-time code in an incoming text, if it carries one (Android sends a Code event).
#[uniffi::export]
pub fn extract_code(text: String) -> Option<String> {
    ferry_core::codes::extract(&text)
}

#[cfg(test)]
mod event_tests {
    use super::*;

    #[test]
    fn every_event_round_trips_through_proto() {
        let sms = FfiSmsMessage {
            id: 1,
            thread_id: 3,
            address: "+911".into(),
            name: "Ann".into(),
            body: "code 123456".into(),
            date_ms: 8,
            outgoing: false,
        };
        let all = [
            FfiEvent::Notification {
                key: "k".into(),
                app_name: "Chat".into(),
                package: "com.chat".into(),
                title: "Ann".into(),
                text: "hi".into(),
                buttons: vec![FfiNotifButton {
                    id: "r".into(),
                    title: "Reply".into(),
                    reply: true,
                }],
            },
            FfiEvent::NotificationRemoved { key: "k".into() },
            FfiEvent::NotificationAction {
                key: "k".into(),
                button_id: "r".into(),
                reply_text: "ok".into(),
                dismiss: false,
            },
            FfiEvent::Clipboard { text: "x".into() },
            FfiEvent::ClipboardItem {
                id: vec![1; 16],
                reps: vec![FfiClipRep {
                    mime: "text/plain".into(),
                    data: b"pw".to_vec(),
                }],
                sensitive: true,
                expire_s: 60,
            },
            FfiEvent::Code {
                code: "123456".into(),
                sender: "Bank".into(),
                received_ms: 5,
                expire_s: 60,
            },
            FfiEvent::PhoneLinkState { linked: true },
            FfiEvent::NowPlaying {
                active: true,
                app_name: "Music".into(),
                title: "Song".into(),
                artist: "Band".into(),
                playing: true,
            },
            FfiEvent::MediaCommand {
                cmd: FfiMediaCmd::Next,
            },
            FfiEvent::Battery {
                percent: 42,
                charging: true,
            },
            FfiEvent::Ring { start: true },
            FfiEvent::Link {
                url: "https://example.com".into(),
            },
            FfiEvent::SmsThreadsRequest { limit: 5 },
            FfiEvent::SmsThreads {
                threads: vec![FfiSmsThread {
                    thread_id: 3,
                    address: "+911".into(),
                    name: "Ann".into(),
                    snippet: "hi".into(),
                    date_ms: 9,
                    unread: 1,
                }],
            },
            FfiEvent::SmsMessagesRequest {
                thread_id: 3,
                limit: 0,
            },
            FfiEvent::SmsMessages {
                thread_id: 3,
                messages: vec![sms.clone()],
            },
            FfiEvent::SmsNew { message: sms },
            FfiEvent::SmsSend {
                address: "+911".into(),
                body: "ok".into(),
            },
            FfiEvent::Call {
                state: FfiCallState::Ringing,
                number: "+911".into(),
                name: "Ann".into(),
            },
            FfiEvent::CallCommand {
                cmd: FfiCallCmd::Decline,
            },
            FfiEvent::CallLogRequest { limit: 0 },
            FfiEvent::CallLog {
                calls: vec![FfiCallEntry {
                    number: "+911".into(),
                    name: String::new(),
                    date_ms: 4,
                    duration_s: 60,
                    kind: FfiCallKind::Missed,
                }],
            },
            FfiEvent::FsListRequest {
                path: "DCIM".into(),
            },
            FfiEvent::FsList {
                path: "DCIM".into(),
                entries: vec![FfiFsEntry {
                    name: "a.jpg".into(),
                    dir: false,
                    size: 5,
                    modified_ms: 6,
                }],
                error: String::new(),
            },
            FfiEvent::FsGet {
                paths: vec!["DCIM/a.jpg".into()],
            },
            FfiEvent::WifiNetwork {
                ssid: "Home".into(),
                password: "pw".into(),
            },
            FfiEvent::Dnd { on: true },
            FfiEvent::SmsMarkRead { thread_id: 3 },
            FfiEvent::SmsRead { thread_id: 3 },
            FfiEvent::PhoneRunning { running: true },
            FfiEvent::CallDial {
                number: "+15551234".into(),
            },
        ];
        for e in all {
            assert_eq!(FfiEvent::from_proto(e.clone().into_proto()), Some(e));
        }
        assert_eq!(FfiEvent::from_proto(proto::Event { kind: None }), None);
    }
}
