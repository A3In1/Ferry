//! The running device: iroh endpoint + trust store + channel routing.
//!
//! Relays and n0 DNS lookups are disabled; two paired devices with public IPv6 addresses can
//! still reach each other directly across the internet. Peer addresses
//! come from mDNS (feature `mdns`), from native discovery via [`Node::add_peer_addrs`],
//! or from the last addresses stored in the trust record. USB bridge addresses live in a
//! separate lookup ([`crate::usb`]) so they come and go without touching the others.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::{
    Connection, Incoming, IncomingAddr, PortmapperConfig, QuicTransportConfig, presets,
};
pub use iroh::endpoint::{RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, TransportAddr};
use tokio::time::timeout;
use tracing::{debug, info, warn};

use crate::capabilities::{self, CONTROL_V2, Capability, EVENTS_ORDERED, FILE_MANIFEST, Side};
use crate::channel::{
    CH_CONTROL, CH_EVENTS, CH_SCREEN, read_msg, read_prefix, write_msg, write_prefix,
};
use crate::file::{self, AcceptFn, EventSink, Receiver, SendReport};
use crate::keystore::{self, FileKeyStore, KeyStore};
use crate::pairing::{self, Guess, Me, PairedPeer, TICKET_TTL, Ticket};
use crate::proto::{Control, Event, Hello, LinkInfo, PeerSettings, control};
use crate::services::{EventService, FileService, ScreenService, Services};
use crate::trust::{TrustStore, TrustedPeer};
use crate::{ALPN_PAIR, ALPN_PAIR_CODE, ALPN_SESSION, PROTOCOL_VERSION, discovery, identity};

/// Shown to the user on both devices during pairing; they confirm the codes match.
#[derive(Debug, Clone)]
pub struct PairingPrompt {
    pub peer_name: String,
    pub code: String, // 6 digits
}

pub type ConfirmFn =
    Arc<dyn Fn(PairingPrompt) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

pub struct NodeConfig {
    pub data_dir: PathBuf,
    pub device_name: String,
    pub download_dir: PathBuf,
    /// Which items of an incoming offer to accept.
    pub accept: AcceptFn,
    pub events: EventSink,
    /// Asked on the ticket-showing side when someone scans our QR.
    pub confirm_pairing: ConfirmFn,
    /// Events from paired peers: (peer id, event).
    pub on_event: EventFn,
    /// A paired peer opened a screen stream (phone side): (peer id, stream).
    pub on_screen: ScreenFn,
    /// Platform, OS version and the features this side offers (sent in Hello).
    pub device: DeviceInfo,
    /// Where key bytes live (S3). `None` = 0600 files in `data_dir` (the CLI). With an app's
    /// store, pre-P3 key files in `data_dir` are moved into it on the first start.
    pub key_store: Option<Arc<dyn KeyStore>>,
    /// Things the app should show or act on that no request asked for.
    pub notices: NoticeFn,
}

/// Unprompted news for the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Notice {
    /// The QR ticket on screen received [`pairing::MAX_TICKET_FAILURES`] invalid proofs and was
    /// replaced (S1): show this one instead.
    TicketReplaced { ticket: String },
    /// Someone typed a wrong pairing code (this is the `attempts`th of 3).
    WrongCode { attempts: u32 },
    /// Three wrong codes: the code no longer works. Warn that someone may have tried to pair.
    CodeBurnt,
    /// Our presence key changed (after forgetting a device, S6): re-advertise now.
    PresenceChanged,
    /// P10, phone: a computer is (or no longer is) using this phone remotely: show the indicator.
    RemotePhone { peer: String, active: bool },
    /// P11, phone: a computer is (or no longer is) using this phone's camera.
    Camera { peer: String, active: bool },
}

pub type NoticeFn = Arc<dyn Fn(Notice) + Send + Sync>;

/// P12: what one [`Node::send_migrate`] chunk did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MigrateSent {
    /// Item ids that arrived (now in the ledger).
    pub arrived: Vec<String>,
    /// Item ids the new phone couldn't place, with its reason.
    pub failed: Vec<(String, String)>,
    pub bytes: u64,
}

/// What this device says about itself in Hello.
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    /// `android | ios | ipados | macos | windows | linux`; detected when empty.
    pub platform: String,
    pub os_version: String,
    /// Optional behaviours offered to peers; `None` = everything this build speaks
    /// ([`capabilities::SUPPORTED`]). `Some(vec![])` behaves like a peer from before negotiation.
    pub features: Option<Vec<String>>,
    /// UDP port to listen on when no port was saved; taken → random (T4).
    pub port: u16,
    /// Port the subnet probe knocks on (other devices' default port).
    pub probe_port: u16,
}

impl Default for DeviceInfo {
    fn default() -> Self {
        Self {
            platform: String::new(),
            os_version: String::new(),
            features: None,
            port: DEFAULT_PORT,
            probe_port: DEFAULT_PORT,
        }
    }
}

/// Ferry's UDP port (T4): fixed so devices on networks without mDNS can still find each other.
pub const DEFAULT_PORT: u16 = 47101;

/// This device's links, as the app sees them (sent in Hello and in Control link updates).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalLink {
    pub radios: Vec<crate::proto::Radio>,
    /// BSSID of the current Wi-Fi access point (6 bytes), if known; never sent as such.
    pub bssid: Option<Vec<u8>>,
    pub channels_mhz: Vec<u32>,
    pub can_host: bool,
    pub can_join: bool,
}

/// What we know about a peer from its live session.
#[derive(Debug, Clone, Default)]
pub struct PeerSession {
    pub platform: String,
    pub os_version: String,
    /// Features both sides speak on this session.
    pub features: Vec<String>,
    pub link: LinkInfo,
    pub settings: PeerSettings,
    /// Both devices are on the same Wi-Fi access point (equal, non-empty network tags).
    pub same_network: bool,
}

pub type EventFn = Arc<dyn Fn(String, Event) + Send + Sync>;
pub type ScreenFn = Arc<dyn Fn(String, Screen) + Send + Sync>;

/// A CH_SCREEN bi stream carrying FSP1 (`version` 1) or FSP2 (`version` 2, see
/// [`crate::fsp2`]) bytes after the channel prefix. While any is alive the idle reaper leaves
/// sessions open (cursor sharing can be silent).
pub struct Screen {
    pub send: SendStream,
    pub recv: RecvStream,
    pub live: ScreenLive,
    pub version: u8,
    /// FSP2: the peer's motion datagrams (newest last; a full queue drops new ones).
    pub motion: Option<tokio::sync::mpsc::Receiver<crate::fsp2::Motion>>,
}

/// Where each peer's FSP2 motion datagrams go (the newest FSP2 session per peer).
pub(crate) type MotionSinks =
    Arc<Mutex<HashMap<String, tokio::sync::mpsc::Sender<crate::fsp2::Motion>>>>;

pub struct ScreenLive(Arc<AtomicUsize>);

impl ScreenLive {
    pub(crate) fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count.clone())
    }
}

impl Drop for ScreenLive {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

const NET_TIMEOUT: Duration = Duration::from_secs(10);
const EVENT_ACK_TIMEOUT: Duration = Duration::from_secs(3);
/// QUIC keep-alive and idle timeout, one value for every session (T3).
pub const KEEP_ALIVE: Duration = Duration::from_secs(15);
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// How a session reaches its peer ([`Node::route`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The local network, or a direct link.
    Network,
    Usb,
    Bluetooth,
    /// Another network, or the relay.
    Internet,
}
/// The ordered events stream goes ahead of file data (default priority 0).
const EVENTS_PRIORITY: i32 = 10;
/// After a network change, peers not seen by any discovery this long get a subnet probe (T40).
pub const PROBE_AFTER: Duration = Duration::from_secs(30);

// Connection and stream close codes (application level). 0x10 is pairing::ERR_PAIR_REJECTED.
/// Not paired: closed before any stream is read.
pub const ERR_NOT_PAIRED: u32 = 0x01;
/// Bad Hello or protocol version mismatch.
pub const ERR_HELLO: u32 = 0x02;
/// A stream on a channel we don't speak (refused per stream).
pub const ERR_UNKNOWN_CHANNEL: u32 = 0x03;
/// Replaced: new session, lost a dial race, network change.
pub const ERR_REPLACED: u32 = 0x04;
/// Forgotten by the peer.
pub const ERR_FORGOTTEN: u32 = 0x05;
/// Idle.
pub const ERR_IDLE: u32 = 0x06;
/// Cancelled (stream reset code for a transfer); same value as `file::ERR_CANCELLED`.
pub const ERR_CANCELLED: u32 = 0x07;
/// A limit was exceeded (per-device caps, too many unauthenticated connections). Used from P2.
pub const ERR_LIMIT: u32 = 0x08;
/// Pairing proof or PAKE failed. Used from P3.
pub const ERR_PAIR_PROOF: u32 = 0x09;
const MAX_LAST_ADDRS: usize = 8;
/// Two sessions with a peer starting this close together count as a simultaneous dial.
const DIAL_RACE: Duration = Duration::from_secs(3);
const MAX_TICKET_ADDRS: usize = 6;

/// A live session and how it started (see [`Node::adopt`]).
struct Session {
    conn: Connection,
    dialed: bool, // by us
    since: Instant,
    shared: Arc<Shared>,
}

/// Per-session state beyond the connection.
pub(crate) struct Shared {
    /// Who this session is with (authenticated by TLS).
    pub(crate) id: EndpointId,
    /// What the peer said in Hello, plus Control updates.
    pub(crate) peer: Mutex<PeerSession>,
    /// Our side of the control stream when both speak control.v2/1.
    pub(crate) control: Option<tokio::sync::Mutex<SendStream>>,
    /// The ordered events stream (events.ordered/1), opened on first use.
    events: tokio::sync::Mutex<Option<SendStream>>,
    /// Without control.v2/1: the control stream, held open for the session's life.
    _hold: Mutex<Option<(SendStream, RecvStream)>>,
    /// Key for network tags on this session (TLS exporter "ferry net").
    pub(crate) net_key: [u8; 32],
}

impl Shared {
    pub(crate) fn has(&self, feature: &str) -> bool {
        self.peer
            .lock()
            .unwrap()
            .features
            .iter()
            .any(|f| f == feature)
    }
}

/// The QR ticket on screen (S1: survives invalid proofs, up to a count).
struct LiveTicket {
    secret: [u8; 32],
    expires: Instant,
    failures: u32,
}

/// A device seen in pairing mode: (name, addresses, when).
type SeenPairing = (String, Vec<SocketAddr>, Instant);

/// The typed pairing code on screen (T16).
struct LiveCode {
    digits: String,
    expires: Instant,
    failures: u32,
}

pub struct Node {
    this: std::sync::Weak<Node>,
    pub(crate) endpoint: Endpoint,
    pub(crate) keys: Arc<dyn KeyStore>,
    notices: NoticeFn,
    /// Unauthenticated connections being handled (P3.6 caps).
    unauth: Mutex<Unauth>,
    /// Typed-code pairing mode: (instance name, mDNS record) while a code is shown.
    #[cfg(feature = "mdns")]
    pairing_mdns: Mutex<Option<String>>,
    /// Devices seen in pairing mode by our own mDNS browse: id → (name, addrs, seen).
    pairing_seen: Mutex<HashMap<EndpointId, SeenPairing>>,
    /// P13.3: devices seen receiving from anyone (mDNS `r=1`), and our own window.
    drop_seen: Mutex<HashMap<EndpointId, SeenPairing>>,
    pub(crate) drop: crate::drop::SharedDrop,
    lookup: MemoryLookup,
    /// Only live USB shim addresses; iroh merges it with `lookup`.
    pub(crate) usb_lookup: MemoryLookup,
    pub(crate) usb: Mutex<crate::usb::UsbState>,
    name: String,
    presence_key: Mutex<[u8; 32]>,
    presence_nonce: Mutex<([u8; 8], Instant)>,
    trust: Mutex<TrustStore>,
    /// The one live pairing ticket. A new ticket replaces the old one.
    ticket: Mutex<Option<LiveTicket>>,
    /// The one live typed pairing code.
    code: Mutex<Option<LiveCode>>,
    confirm: ConfirmFn,
    receiver: Arc<Receiver>,
    events: EventSink,
    /// The live incoming session per peer. A reconnecting peer (e.g. after a crash) replaces
    /// its old one at once instead of waiting for the idle timeout, which frees its partial files.
    sessions: Mutex<HashMap<EndpointId, Session>>,
    /// Per-peer dial locks, so concurrent sends to one peer share a single new session while
    /// a slow dial to one peer never holds up the others. Entries go when their last user does.
    dials: DialLocks,
    /// Open screen streams (see [`Screen`]).
    screens: Arc<AtomicUsize>,
    motion_sinks: MotionSinks,
    /// P10.1: the phone's adbd tunnel settings.
    tunnel: crate::tunnel::SharedTunnel,
    /// P11: the phone's camera settings, and the desktop's open camera sessions.
    camera: crate::camera::SharedCamera,
    camera_sinks: crate::camera::Sinks,
    /// Phone audio: the phone's sound settings, and the computer's open sound sessions.
    audio: crate::audio::SharedAudio,
    audio_sinks: crate::audio::Sinks,
    /// P12: new-phone ledgers (`<data dir>/migrate`).
    migrate_dir: PathBuf,
    /// P13.1: the user's own relay, when set.
    relay_url: Option<iroh::RelayUrl>,
    services: Services,
    device: DeviceInfo,
    /// Platform and OS version for Hello; apps may set them after start ([`Node::set_platform`]).
    pub(crate) os: Mutex<(String, String)>,
    pub(crate) link: Mutex<LocalLink>,
    settings: Mutex<PeerSettings>,
    /// When the network last changed, and when each peer was last seen by any discovery.
    net_changed: Mutex<Instant>,
    seen: Mutex<HashMap<EndpointId, Instant>>,
    /// Pause switches of live file.manifest/1 sends.
    pauses: Mutex<HashMap<[u8; 16], tokio::sync::watch::Sender<bool>>>,
    #[cfg(feature = "mdns")]
    mdns: Mutex<Option<discovery::Mdns>>,
    /// Direct Wi-Fi upgrades (P5).
    pub(crate) up: crate::upgrade::State,
}

impl Node {
    /// Load identity + trust store, bind the endpoint, start the accept loop
    /// (and mDNS advertise/browse when the `mdns` feature is on).
    pub async fn start(cfg: NodeConfig) -> Result<Arc<Node>> {
        std::fs::create_dir_all(&cfg.data_dir)
            .with_context(|| format!("create {}", cfg.data_dir.display()))?;
        let (keys, legacy): (Arc<dyn KeyStore>, _) = match cfg.key_store {
            Some(k) => (k, Some(cfg.data_dir.as_path())),
            None => (Arc::new(FileKeyStore::new(&cfg.data_dir)), None),
        };
        let ident = identity::load(&*keys, legacy)?;
        let trust = TrustStore::load(&cfg.data_dir, keys.clone())?;
        // P13.1: the user's own relay, only if they set one (pinned; never a public relay)
        let relay = match crate::relay::RelaySettings::load(&cfg.data_dir) {
            Ok(Some(r)) => match r.validate() {
                Ok(url) => Some((url, r.pin)),
                Err(e) => {
                    warn!("relay setting ignored: {e:#}");
                    None
                }
            },
            Ok(None) => None,
            Err(e) => {
                warn!("relay setting unreadable: {e:#}");
                None
            }
        };
        let relay_url = relay.as_ref().map(|(u, _)| u.clone());
        let lookup = MemoryLookup::new();
        let usb_lookup = MemoryLookup::with_provenance("usb");
        for p in trust.list() {
            if let Ok(id) = identity::parse_device_id(&p.id) {
                let mut a = addr_of(id, &p.last_addrs);
                if let Some(u) = &relay_url {
                    a = a.with_relay_url(u.clone()); // far apart: through the user's relay
                }
                lookup.add_endpoint_info(a);
            }
        }
        // Minimal = crypto provider only: no n0 DNS/pkarr lookup; relays and UPnP off.
        // Default IP transports bind 0.0.0.0 and [::] (v6 may fail harmlessly).
        let transport = QuicTransportConfig::builder()
            .keep_alive_interval(KEEP_ALIVE)
            .max_idle_timeout(Some(IDLE_TIMEOUT.try_into()?))
            // QUIC datagrams on (screen control, P9); 1 MiB of unread datagrams at most.
            .datagram_receive_buffer_size(Some(1 << 20))
            .build();
        let builder = |port: u16| -> Result<iroh::endpoint::Builder> {
            let b = Endpoint::builder(presets::Minimal);
            let b = match &relay {
                Some((url, pin)) => b
                    .relay_mode(RelayMode::Custom(url.clone().into()))
                    .ca_tls_config(crate::relay::pinned_tls(pin)),
                None => b.relay_mode(RelayMode::Disabled),
            };
            Ok(b.transport_config(transport.clone())
                .secret_key(ident.secret_key.clone())
                .alpns(vec![
                    ALPN_SESSION.to_vec(),
                    ALPN_PAIR.to_vec(),
                    ALPN_PAIR_CODE.to_vec(),
                    crate::drop::ALPN_DROP.to_vec(),
                ])
                .portmapper_config(PortmapperConfig::Disabled)
                .address_lookup(lookup.clone())
                .address_lookup(usb_lookup.clone())
                .bind_addr(SocketAddr::from(([0, 0, 0, 0], port)))?)
        };
        // Keep the same UDP port across restarts so addresses peers remember stay valid
        // (networks that block mDNS have nothing else); fall back to any port if it's taken.
        let port_file = cfg.data_dir.join("port");
        let saved = std::fs::read_to_string(&port_file)
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .filter(|&p| p != 0);
        // Saved port first (peers remember it), else Ferry's port, else any (T4).
        let mut endpoint = None;
        for p in [saved, Some(cfg.device.port).filter(|&p| p != 0)]
            .into_iter()
            .flatten()
        {
            match builder(p)?.bind().await {
                Ok(e) => {
                    endpoint = Some(e);
                    break;
                }
                Err(e) => warn!("port {p} unavailable ({e})"),
            }
        }
        let endpoint = match endpoint {
            Some(e) => e,
            None => builder(0)?.bind().await.context("bind endpoint")?,
        };
        let screens: Arc<AtomicUsize> = Arc::default();
        let motion_sinks = MotionSinks::default();
        let tunnel = crate::tunnel::SharedTunnel::default();
        let receiver = Receiver::new(cfg.download_dir, cfg.accept, cfg.events.clone());
        let mut services = Services::default();
        services.register(Arc::new(FileService(receiver.clone())));
        services.register(Arc::new(EventService(cfg.on_event)));
        services.register(Arc::new(ScreenService {
            on_screen: cfg.on_screen,
            live: screens.clone(),
            motion: motion_sinks.clone(),
        }));
        services.register(Arc::new(crate::tunnel::TunnelService {
            config: tunnel.clone(),
            notices: cfg.notices.clone(),
            open: Mutex::default(),
        }));
        let migrate_dir = cfg.data_dir.join("migrate");
        let camera = crate::camera::SharedCamera::default();
        let camera_sinks = crate::camera::Sinks::default();
        let camera_node = Arc::new(std::sync::OnceLock::new());
        services.register(Arc::new(crate::camera::CameraService {
            config: camera.clone(),
            notices: cfg.notices.clone(),
            node: camera_node.clone(),
            sinks: camera_sinks.clone(),
        }));
        let audio = crate::audio::SharedAudio::default();
        let audio_sinks = crate::audio::Sinks::default();
        services.register(Arc::new(crate::audio::AudioService {
            config: audio.clone(),
            node: camera_node.clone(),
            sinks: audio_sinks.clone(),
        }));
        let mut device = cfg.device;
        if device.platform.is_empty() {
            device.platform = capabilities::this_platform().into();
        }
        let node = Arc::new_cyclic(|this| {
            let _ = camera_node.set(this.clone());
            Node {
                this: this.clone(),
                endpoint,
                keys,
                notices: cfg.notices,
                unauth: Mutex::default(),
                #[cfg(feature = "mdns")]
                pairing_mdns: Mutex::new(None),
                pairing_seen: Mutex::default(),
                drop_seen: Mutex::default(),
                drop: Default::default(),
                lookup,
                usb_lookup,
                usb: Mutex::default(),
                name: pairing::clean_name(&cfg.device_name),
                presence_key: Mutex::new(ident.presence_key),
                presence_nonce: Mutex::new((rand::random(), Instant::now())),
                trust: Mutex::new(trust),
                ticket: Mutex::new(None),
                code: Mutex::new(None),
                confirm: cfg.confirm_pairing,
                receiver,
                events: cfg.events,
                sessions: Mutex::default(),
                dials: Mutex::default(),
                screens,
                motion_sinks,
                tunnel,
                camera,
                camera_sinks,
                audio,
                audio_sinks,
                migrate_dir,
                relay_url,
                services,
                os: Mutex::new((device.platform.clone(), device.os_version.clone())),
                device,
                link: Mutex::default(),
                settings: Mutex::default(),
                net_changed: Mutex::new(Instant::now()),
                seen: Mutex::default(),
                pauses: Mutex::default(),
                #[cfg(feature = "mdns")]
                mdns: Mutex::new(None),
                up: Default::default(),
            }
        });

        if saved != Some(node.port())
            && let Err(e) = std::fs::write(&port_file, node.port().to_string())
        {
            warn!("save port: {e:#}");
        }
        tokio::spawn(reap_idle_sessions(Arc::downgrade(&node)));
        tokio::spawn(clean_partials(Arc::downgrade(&node)));

        let n = node.clone();
        tokio::spawn(async move {
            // ends when the endpoint is closed (shutdown)
            while let Some(inc) = n.endpoint.accept().await {
                let n = n.clone();
                tokio::spawn(async move {
                    if let Err(e) = n.handle_incoming(inc).await {
                        warn!("incoming connection: {e:#}");
                    }
                });
            }
        });

        #[cfg(feature = "mdns")]
        match discovery::Mdns::start(node.clone()) {
            Ok(m) => *node.mdns.lock().unwrap() = Some(m),
            Err(e) => warn!("mDNS unavailable: {e:#}"),
        }
        info!(id = %node.device_id(), port = node.port(), "node started");
        Ok(node)
    }

    /// This device's ID (iroh public key, z-base-32 string form).
    pub fn device_id(&self) -> String {
        self.endpoint.id().to_z32()
    }

    pub fn device_name(&self) -> String {
        self.name.clone()
    }

    /// A one-use `ferry://pair?...` ticket valid for 10 minutes, for display as a QR code.
    pub fn new_pairing_ticket(&self) -> Result<String> {
        let secret: [u8; 32] = rand::random();
        *self.ticket.lock().unwrap() = Some(LiveTicket {
            secret,
            expires: Instant::now() + TICKET_TTL,
            failures: 0,
        });
        // P4.1: a phone without the local network permission finds us through Android's
        // device picker, which lists pairing-mode records (no secret in it).
        #[cfg(feature = "mdns")]
        self.refresh_pairing_advert();
        Ok(self.ticket_string(secret))
    }

    fn ticket_string(&self, secret: [u8; 32]) -> String {
        Ticket {
            id: self.endpoint.id(),
            secret,
            name: self.name.clone(),
            addrs: self.lan_addrs(),
        }
        .to_string()
    }

    /// Stops showing the QR ticket (the app closed its pairing screen).
    pub fn cancel_pairing_ticket(&self) {
        *self.ticket.lock().unwrap() = None;
        #[cfg(feature = "mdns")]
        self.refresh_pairing_advert();
    }

    /// Typed-code pairing, showing side: a fresh 8-digit code valid 10 minutes, single use.
    /// While it is live this device advertises pairing mode (mDNS TXT `p=1`, no part of the
    /// code) so the typing device can list it. Replaces any earlier code.
    pub fn start_pairing_code(&self) -> String {
        let digits = pairing::new_code();
        *self.code.lock().unwrap() = Some(LiveCode {
            digits: digits.clone(),
            expires: Instant::now() + pairing::CODE_TTL,
            failures: 0,
        });
        #[cfg(feature = "mdns")]
        self.refresh_pairing_advert();
        digits
    }

    /// Stops showing the typed code and the pairing-mode advert.
    pub fn stop_pairing_code(&self) {
        *self.code.lock().unwrap() = None;
        #[cfg(feature = "mdns")]
        self.refresh_pairing_advert();
    }

    /// Whether a typed code is shown now (expired codes count as not shown).
    pub fn pairing_code_live(&self) -> bool {
        self.code
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|c| Instant::now() < c.expires)
    }

    /// Typed-code pairing, typing side: pair with the device `peer_id` (listed in pairing mode
    /// at `addrs`) using the code its owner reads out. A wrong code fails with
    /// [`pairing::WrongCode`]; the third burns the code ([`pairing::CodeBurnt`]).
    pub async fn pair_with_code(
        &self,
        peer_id: &str,
        addrs: Vec<SocketAddr>,
        code: &str,
    ) -> Result<TrustedPeer> {
        let digits = pairing::normalize_code(code)?;
        let id = identity::parse_device_id(peer_id)?;
        ensure!(id != self.endpoint.id(), "that is this device");
        let mut addrs: Vec<SocketAddr> = addrs.into_iter().take(MAX_TICKET_ADDRS * 2).collect();
        addrs.extend(self.usb_addr(id));
        if let Some((_, seen, _)) = self.pairing_seen.lock().unwrap().get(&id) {
            for a in seen {
                if !addrs.contains(a) {
                    addrs.push(*a);
                }
            }
        }
        let conn = timeout(
            NET_TIMEOUT,
            self.endpoint.connect(addr_of(id, &addrs), ALPN_PAIR_CODE),
        )
        .await
        .context("connecting to the other device timed out")?
        .context("connect to the other device")?;
        let peer = pairing::type_code(&conn, &digits, &self.me()).await?;
        let keep: Vec<SocketAddr> = addrs
            .into_iter()
            .filter(|a| !self.is_usb_addr(*a))
            .collect();
        self.store_peer(id, peer, keep)
    }

    /// Devices our own mDNS browse saw in pairing mode in the last minute (mdns feature);
    /// apps with native discovery read the record with [`discovery::parse_pairing_txt`].
    pub fn pairing_devices(&self) -> Vec<PairingDevice> {
        let mut seen = self.pairing_seen.lock().unwrap();
        seen.retain(|_, (_, _, at)| at.elapsed() < Duration::from_mins(1));
        let mut v: Vec<PairingDevice> = seen
            .iter()
            .filter(|(id, _)| **id != self.endpoint.id())
            .map(|(id, (name, addrs, _))| PairingDevice {
                id: id.to_z32(),
                name: name.clone(),
                addrs: addrs.clone(),
            })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    #[cfg_attr(not(feature = "mdns"), allow(dead_code))]
    pub(crate) fn saw_pairing_device(&self, id: EndpointId, name: String, addrs: Vec<SocketAddr>) {
        self.pairing_seen
            .lock()
            .unwrap()
            .insert(id, (name, addrs, Instant::now()));
    }

    /// Pairing mode: a QR ticket or a typed code is shown now.
    fn pairing_live(&self) -> bool {
        let now = Instant::now();
        let ticket = (self.ticket.lock().unwrap().as_ref()).is_some_and(|t| now < t.expires);
        let code = (self.code.lock().unwrap().as_ref()).is_some_and(|c| now < c.expires);
        ticket || code
    }

    /// The pairing-mode record is up while a QR ticket or a typed code is shown, or while
    /// receiving from anyone (P13.3) is on.
    #[cfg(feature = "mdns")]
    fn refresh_pairing_advert(&self) {
        let on = self.pairing_live() || self.drop.lock().unwrap().is_open();
        self.advertise_pairing(on);
    }

    #[cfg(feature = "mdns")]
    fn advertise_pairing(&self, on: bool) {
        let mdns = self.mdns.lock().unwrap();
        let Some(m) = mdns.as_ref() else { return };
        let mut cur = self.pairing_mdns.lock().unwrap();
        let old = cur.take();
        *cur = m.pairing(self, on, old);
    }

    /// The TXT record of our pairing-mode advert: `v=1`, `p=1` while pairing, `r=1` while
    /// receiving from anyone, our id and name.
    pub fn pairing_txt(&self) -> Vec<(String, String)> {
        let receiving = self.drop.lock().unwrap().is_open();
        let mut txt = discovery::pairing_txt(&self.endpoint.id(), &self.name);
        if receiving {
            txt.push(("r".into(), "1".into()));
            if !self.pairing_live() {
                txt.retain(|(k, _)| k != "p");
            }
        }
        txt
    }

    // --- P13.3: sharing with anyone nearby ---

    /// What happens when someone offers files: `ask` decides (the app asks its person; no
    /// answer in 2 minutes = no), `events` hears what was saved.
    pub fn set_drop_handler(&self, ask: crate::drop::AskDropFn, events: crate::drop::DropEventFn) {
        crate::drop::set_handler(&self.drop, ask, events);
    }

    /// Receive from anyone for 10 minutes (again = 10 more): Ferry apps nearby can offer files,
    /// and a browser can use the share page at the window's links.
    pub async fn open_drop(self: &Arc<Self>) -> Result<crate::drop::DropWindow> {
        crate::drop::open(self, &self.drop).await?;
        #[cfg(feature = "mdns")]
        self.refresh_pairing_advert();
        self.drop_window().context("the window closed at once")
    }

    /// Stops receiving from anyone; shared links stop working.
    pub fn close_drop(&self) {
        crate::drop::close(&self.drop, true);
        #[cfg(feature = "mdns")]
        self.refresh_pairing_advert();
    }

    /// The open window, if any.
    pub fn drop_window(&self) -> Option<crate::drop::DropWindow> {
        crate::drop::window(&self.drop.lock().unwrap(), &self.local_addrs())
    }

    /// Shares files by link on the share page (opens the window if it's closed).
    pub async fn share_files(
        self: &Arc<Self>,
        paths: &[PathBuf],
    ) -> Result<crate::drop::DropWindow> {
        if !self.drop.lock().unwrap().is_open() {
            self.open_drop().await?;
        }
        crate::drop::share(&self.drop, paths)?;
        self.drop_window().context("the window closed")
    }

    /// Devices nearby receiving from anyone, seen in the last minute (mdns feature; apps with
    /// native discovery read `r=1` with [`discovery::parse_drop_txt`]).
    pub fn drop_targets(&self) -> Vec<PairingDevice> {
        let mut seen = self.drop_seen.lock().unwrap();
        seen.retain(|_, (_, _, at)| at.elapsed() < Duration::from_mins(1));
        let mut v: Vec<PairingDevice> = seen
            .iter()
            .filter(|(id, _)| **id != self.endpoint.id())
            .map(|(id, (name, addrs, _))| PairingDevice {
                id: id.to_z32(),
                name: name.clone(),
                addrs: addrs.clone(),
            })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    #[cfg_attr(not(feature = "mdns"), allow(dead_code))]
    pub(crate) fn saw_drop_target(&self, id: EndpointId, name: String, addrs: Vec<SocketAddr>) {
        self.drop_seen
            .lock()
            .unwrap()
            .insert(id, (name, addrs, Instant::now()));
    }

    /// Sends files to a device that isn't paired but is receiving from anyone; its person says
    /// yes first. Returns the names it saved them as.
    pub async fn send_drop(
        &self,
        peer_id: &str,
        addrs: Vec<SocketAddr>,
        paths: &[PathBuf],
    ) -> Result<Vec<String>> {
        let id = identity::parse_device_id(peer_id)?;
        ensure!(id != self.endpoint.id(), "that is this device");
        crate::drop::send_app(self, id, addrs, paths).await
    }

    pub(crate) async fn connect_drop(
        &self,
        id: EndpointId,
        mut addrs: Vec<SocketAddr>,
    ) -> Result<Connection> {
        addrs.truncate(MAX_TICKET_ADDRS * 2);
        if let Some((_, seen, _)) = self.drop_seen.lock().unwrap().get(&id) {
            for a in seen {
                if !addrs.contains(a) {
                    addrs.push(*a);
                }
            }
        }
        timeout(
            NET_TIMEOUT,
            self.endpoint
                .connect(addr_of(id, &addrs), crate::drop::ALPN_DROP),
        )
        .await
        .context("connecting to the other device timed out")?
        .context("connect to the other device")
    }

    /// Scanner side: pair with the device that showed `ticket`.
    pub async fn pair_with_ticket(&self, ticket: &str, confirm: ConfirmFn) -> Result<TrustedPeer> {
        let t: Ticket = ticket.parse()?;
        ensure!(
            t.id != self.endpoint.id(),
            "that is this device's own ticket"
        );
        // the USB bridge (if any) learned t.id from its hello: pairing needs no shared Wi-Fi
        let mut addrs = t.addrs.clone();
        addrs.extend(self.usb_addr(t.id));
        let conn = timeout(
            NET_TIMEOUT,
            self.endpoint.connect(addr_of(t.id, &addrs), ALPN_PAIR),
        )
        .await
        .context("connecting to the other device timed out")?
        .context("connect to the other device")?;
        let peer = pairing::scan(&conn, &t, &self.me(), &confirm).await?;
        self.store_peer(t.id, peer, t.addrs)
    }

    pub fn peers(&self) -> Vec<TrustedPeer> {
        self.trust.lock().unwrap().list().to_vec()
    }

    pub fn forget_peer(&self, peer_id: &str) -> Result<()> {
        let id = identity::parse_device_id(peer_id)?;
        ensure!(
            self.trust.lock().unwrap().remove(&id.to_z32())?,
            "not a paired device: {peer_id}"
        );
        self.lookup.remove_endpoint_info(id);
        if let Some(s) = self.sessions.lock().unwrap().remove(&id) {
            s.conn.close(ERR_FORGOTTEN.into(), b"forgotten");
        }
        self.rekey_presence()?;
        Ok(())
    }

    /// S6 (T19): the forgotten device still knows our presence key, so it would keep
    /// recognising our adverts. Pick a new one, start advertising with it, and give it to the
    /// devices still paired: now over live sessions, and in every later Hello.
    fn rekey_presence(&self) -> Result<()> {
        let key: [u8; 32] = rand::random();
        self.keys.put(keystore::PRESENCE_KEY, &key)?;
        ensure!(
            keystore::get32(&*self.keys, keystore::PRESENCE_KEY)? == Some(key),
            "the key store did not keep the new presence key"
        );
        *self.presence_key.lock().unwrap() = key;
        *self.presence_nonce.lock().unwrap() = (rand::random(), Instant::now());
        info!("presence rekeyed");
        (self.notices)(Notice::PresenceChanged);
        if let Some(node) = self.this.upgrade() {
            tokio::spawn(async move {
                let msg = Control {
                    kind: Some(control::Kind::PresenceKey(key.to_vec())),
                };
                node.broadcast_control(&msg).await;
            });
        }
        Ok(())
    }

    /// A paired peer told us its presence key (Hello or Control). Authenticated: the
    /// session's TLS key is `id`, so it can only change its own.
    fn learn_presence(&self, id: EndpointId, key: &[u8]) {
        let Ok(k) = <[u8; 32]>::try_from(key) else {
            return; // absent (older peer) or malformed
        };
        let mut trust = self.trust.lock().unwrap();
        let Some(mut p) = trust.get(&id.to_z32()).cloned() else {
            return;
        };
        let hex_key = hex::encode(k);
        if p.presence_key != hex_key {
            p.presence_key = hex_key;
            match trust.upsert(p) {
                Ok(()) => info!(peer = %id.fmt_short(), "peer's presence key updated"),
                Err(e) => warn!("save peer presence key: {e:#}"),
            }
        }
    }

    /// Addresses found by native discovery (Bonjour / NsdManager) for a paired peer.
    /// Our current direct addresses (diagnostics, tests).
    pub fn local_addrs(&self) -> Vec<SocketAddr> {
        self.endpoint.addr().ip_addrs().copied().collect()
    }

    pub fn add_peer_addrs(&self, peer_id: &str, addrs: Vec<SocketAddr>) -> Result<()> {
        let id = self.trusted(peer_id)?;
        self.saw(id);
        self.remember_addrs(id, &addrs);
        Ok(())
    }

    /// Drops every remembered address of a peer (tests: a network that blocks mDNS).
    #[doc(hidden)]
    pub fn forget_addrs(&self, peer_id: &str) -> Result<()> {
        let id = self.trusted(peer_id)?;
        let mut trust = self.trust.lock().unwrap();
        if let Some(mut p) = trust.get(&id.to_z32()).cloned() {
            p.last_addrs.clear();
            trust.upsert(p)?;
        }
        self.lookup.remove_endpoint_info(id);
        Ok(())
    }

    /// A discovery (mDNS, Bonjour, NsdManager, Bluetooth) just saw this peer: no subnet probe
    /// needed for it until the next network change.
    fn saw(&self, id: EndpointId) {
        self.seen.lock().unwrap().insert(id, Instant::now());
    }

    fn saw_str(&self, peer: &Option<String>) {
        if let Some(id) = peer
            .as_deref()
            .and_then(|p| identity::parse_device_id(p).ok())
        {
            self.saw(id);
        }
    }

    /// Our Bluetooth presence UUID (advertised by the Mac app); rotates like [`Node::presence_txt`].
    pub fn presence_ble_uuid(&self) -> String {
        discovery::ble_uuid(&self.presence_key(), &self.nonce())
    }

    /// P7: the 16-byte value of the presence characteristic in the fixed Ferry service
    /// ([`discovery::PRESENCE_CHAR`]); rotates with the presence nonce.
    pub fn presence_char_value(&self) -> Vec<u8> {
        discovery::presence_char(&self.presence_key(), &self.nonce()).to_vec()
    }

    /// P7 (iPhone side): which paired peer serves this presence characteristic value.
    pub fn match_presence_char(&self, value: &[u8]) -> Option<String> {
        discovery::match_presence_char(self.trust.lock().unwrap().list(), value)
    }

    /// Whether an iPhone or iPad is paired: then advertise the fixed Ferry service too (P7).
    pub fn apple_phone_paired(&self) -> bool {
        (self.trust.lock().unwrap().list())
            .iter()
            .any(|p| matches!(p.platform.as_str(), "ios" | "ipados"))
    }

    /// Which paired peer advertised this Bluetooth service UUID (phone-side scan results).
    pub fn match_presence_ble(&self, uuid: &str) -> Option<String> {
        let peer = discovery::match_ble_uuid(self.trust.lock().unwrap().list(), uuid);
        self.saw_str(&peer);
        peer
    }

    /// Which paired peer (if any) a natively discovered `_ferry._udp` TXT record belongs to.
    pub fn match_presence(&self, txt: &[(String, String)]) -> Option<String> {
        let get = |k: &str| {
            txt.iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.as_str())
        };
        let peer = discovery::match_txt(self.trust.lock().unwrap().list(), get);
        self.saw_str(&peer);
        peer
    }

    /// Our current presence tag for native mDNS/BLE adverts: (txt key, value) pairs.
    /// Rotates every [`discovery::ROTATE_EVERY`]; re-query and re-advertise on that cadence.
    pub fn presence_txt(&self) -> Vec<(String, String)> {
        discovery::presence_txt(&self.presence_key(), &self.nonce())
    }

    fn presence_key(&self) -> [u8; 32] {
        *self.presence_key.lock().unwrap()
    }

    /// The current presence nonce, rotated first if due.
    fn nonce(&self) -> [u8; 8] {
        let mut p = self.presence_nonce.lock().unwrap();
        if p.1.elapsed() >= discovery::ROTATE_EVERY {
            *p = (rand::random(), Instant::now());
        }
        p.0
    }

    #[cfg(feature = "mdns")]
    pub(crate) fn rotate_presence(&self) {
        *self.presence_nonce.lock().unwrap() = (rand::random(), Instant::now());
    }

    /// Live sessions (tests, diagnostics).
    pub fn session_count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    /// Closes every session (tests); sends redial on demand.
    #[doc(hidden)]
    pub fn close_sessions(&self) {
        for (_, s) in self.sessions.lock().unwrap().drain() {
            s.conn.close(ERR_REPLACED.into(), b"closed");
        }
    }

    /// The UDP port our endpoint is bound to (for native mDNS registration).
    pub fn port(&self) -> u16 {
        self.endpoint
            .bound_sockets()
            .iter()
            .find(|a| a.is_ipv4())
            .map_or(0, SocketAddr::port)
    }

    pub async fn send_files(
        self: &Arc<Self>,
        peer_id: &str,
        paths: &[PathBuf],
    ) -> Result<SendReport> {
        let files: Vec<(PathBuf, Option<String>)> =
            paths.iter().map(|p| (p.clone(), None)).collect();
        self.send_named(peer_id, &files, None).await
    }

    /// [`Node::send_files`] with an optional display name per file (see [`file::send_named`]),
    /// and optionally the transfer id to use (random if `None`), for [`Node::cancel_transfer`].
    pub async fn send_named(
        self: &Arc<Self>,
        peer_id: &str,
        files: &[(PathBuf, Option<String>)],
        transfer_id: Option<[u8; 16]>,
    ) -> Result<SendReport> {
        let id = self.trusted(peer_id)?;
        let tid = transfer_id.unwrap_or_else(rand::random);
        let conn = self.session(id).await?;
        self.maybe_upgrade(id, &conn, files);
        match self.send_on(id, &conn, files, tid).await {
            // the cached session died under us (peer restarted): one retry on a fresh one
            Err(e)
                if conn.close_reason().is_some()
                    && e.downcast_ref::<file::Cancelled>().is_none() =>
            {
                let conn = self.session(id).await?;
                self.send_on(id, &conn, files, tid).await
            }
            r => r,
        }
    }

    /// file.manifest/1 when both speak it (folders, verified chunks, per-file results), else v1.
    async fn send_on(
        &self,
        id: EndpointId,
        conn: &Connection,
        files: &[(PathBuf, Option<String>)],
        tid: [u8; 16],
    ) -> Result<SendReport> {
        self.send_on_as(id, conn, files, tid, crate::proto::manifest::Origin::User)
            .await
    }

    async fn send_on_as(
        &self,
        id: EndpointId,
        conn: &Connection,
        files: &[(PathBuf, Option<String>)],
        tid: [u8; 16],
        origin: crate::proto::manifest::Origin,
    ) -> Result<SendReport> {
        let cancels = self.receiver.cancels();
        if self.shared(id, conn).is_some_and(|s| s.has(FILE_MANIFEST)) {
            let pause = self
                .pauses
                .lock()
                .unwrap()
                .entry(tid)
                .or_insert_with(|| tokio::sync::watch::channel(false).0)
                .subscribe();
            let r = file::manifest::send_batch(
                conn,
                files,
                tid,
                origin,
                self.events.clone(),
                cancels,
                Some(pause),
            )
            .await;
            self.pauses.lock().unwrap().remove(&tid);
            r
        } else if origin == crate::proto::manifest::Origin::Migrate {
            bail!("the other phone needs a newer Ferry for new-phone mode")
        } else {
            file::send_named(conn, files, tid, self.events.clone(), cancels).await
        }
    }

    /// P13.1: adds the user's relay (if set) to a peer's addresses.
    fn with_relay(&self, a: EndpointAddr) -> EndpointAddr {
        match &self.relay_url {
            Some(u) => a.with_relay_url(u.clone()),
            None => a,
        }
    }

    /// P13.1: the relay this node uses (from relay.json at start), if any.
    pub fn relay_url(&self) -> Option<String> {
        self.relay_url.as_ref().map(|u| u.to_string())
    }

    /// P12, new phone: accept and import the old phone `from`'s MIGRATE batches (`None` ends
    /// new-phone mode). `import` gets each placed file with its category and date.
    pub fn set_migrate_from(
        &self,
        from: Option<&str>,
        import: crate::migrate::ImportFn,
    ) -> Result<()> {
        let target = match from {
            Some(peer) => {
                self.trusted(peer)?;
                Some(crate::migrate::MigrateTarget {
                    from: peer.to_string(),
                    import,
                    imported: Arc::new(crate::migrate::imported_ledger(&self.migrate_dir)?),
                })
            }
            None => None,
        };
        *self.receiver.policy.migrate.lock().unwrap() = target;
        Ok(())
    }

    /// P12, old phone: the ids among `ids` not yet moved to `peer` (a stopped run resumes).
    pub fn migrate_pending(&self, peer: &str, ids: &[String]) -> Result<Vec<String>> {
        let l = crate::migrate::sent_ledger(&self.migrate_dir, peer)?;
        Ok(ids.iter().filter(|i| !l.contains(i)).cloned().collect())
    }

    /// P12, old phone: start over with `peer` (forget what was moved).
    pub fn migrate_reset(&self, peer: &str) -> Result<()> {
        crate::migrate::sent_ledger(&self.migrate_dir, peer)?.clear()
    }

    /// P12, old phone: one chunk of exported items as a MIGRATE batch. Items already moved are
    /// left out; the ones that arrive are remembered. Returns the ids that arrived.
    pub async fn send_migrate(
        self: &Arc<Self>,
        peer_id: &str,
        items: &[crate::migrate::MigrateItem],
    ) -> Result<MigrateSent> {
        let ledger = crate::migrate::sent_ledger(&self.migrate_dir, peer_id)?;
        let todo: Vec<&crate::migrate::MigrateItem> =
            items.iter().filter(|i| !ledger.contains(&i.id)).collect();
        if todo.is_empty() {
            return Ok(MigrateSent::default());
        }
        let files: Vec<(PathBuf, Option<String>)> = todo
            .iter()
            .map(|i| (i.path.clone(), Some(i.shown_as())))
            .collect();
        let id = self.trusted(peer_id)?;
        let conn = self.session(id).await?;
        self.maybe_upgrade(id, &conn, &files);
        let report = self
            .send_on_as(
                id,
                &conn,
                &files,
                rand::random(),
                crate::proto::manifest::Origin::Migrate,
            )
            .await?;
        let failed: HashMap<&str, &str> = report
            .failed
            .iter()
            .map(|(n, r)| (n.as_str(), r.as_str()))
            .collect();
        let mut out = MigrateSent::default();
        for i in todo {
            match failed.get(i.shown_as().as_str()) {
                Some(why) => out.failed.push((i.id.clone(), why.to_string())),
                None => {
                    out.bytes += std::fs::metadata(&i.path).map_or(0, |m| m.len());
                    out.arrived.push(i.id.clone());
                }
            }
        }
        ledger.add(out.arrived.iter().cloned())?;
        Ok(out)
    }

    /// P12, old phone: the end of a run (or a stop), shown on the new phone.
    pub async fn send_migrate_report(
        self: &Arc<Self>,
        peer_id: &str,
        report: crate::proto::MigrateReport,
    ) -> Result<()> {
        let ev = Event {
            kind: Some(crate::proto::event::Kind::MigrateReport(report)),
        };
        self.send_event(peer_id, &ev).await
    }

    /// Pauses or continues a file.manifest/1 send: paused, no new file starts and partials stay
    /// on the receiver. False if no such send is running.
    pub fn pause_transfer(&self, transfer_id: &[u8; 16], paused: bool) -> bool {
        let pauses = self.pauses.lock().unwrap();
        pauses
            .get(transfer_id)
            .map(|tx| tx.send_replace(paused))
            .is_some()
    }

    /// The receiving side of the file channel (limits, auto-accept, download mark, cleanup).
    pub fn files(&self) -> &Arc<Receiver> {
        &self.receiver
    }

    /// Cancels a live transfer in either direction (both sides then report it cancelled and
    /// the receiver deletes its partial files). False if no transfer has this id.
    pub fn cancel_transfer(&self, transfer_id: &[u8; 16]) -> bool {
        file::cancel(self.receiver.cancels(), transfer_id)
    }

    /// Opens a fresh session to `peer_id`, replacing any current one, so the handshake tells
    /// the peer our current addresses. Call after our network changes (e.g. joined Wi-Fi):
    /// otherwise the peer can't reach us until we happen to send it something.
    pub async fn check_in(self: &Arc<Self>, peer_id: &str) -> Result<()> {
        let id = self.trusted(peer_id)?;
        if let Some(old) = self.sessions.lock().unwrap().remove(&id) {
            old.conn.close(ERR_REPLACED.into(), b"network changed");
        }
        self.session(id).await.map(drop)
    }

    /// Send one event (notification, clipboard, ...) to a paired peer.
    pub async fn send_event(self: &Arc<Self>, peer_id: &str, ev: &Event) -> Result<()> {
        let id = self.trusted(peer_id)?;
        let conn = self.session(id).await?;
        match self.send_event_once(id, &conn, ev).await {
            // no ack: the session is dead (e.g. the peer restarted) even if QUIC hasn't noticed
            Err(_) => {
                conn.close(ERR_REPLACED.into(), b"no ack");
                let conn = self.session(id).await?;
                self.send_event_once(id, &conn, ev).await
            }
            r => r,
        }
    }

    /// The ordered stream when both speak events.ordered/1, else one stream per event.
    async fn send_event_once(&self, id: EndpointId, conn: &Connection, ev: &Event) -> Result<()> {
        match self.shared(id, conn) {
            Some(sh) if sh.has(EVENTS_ORDERED) => send_event_ordered(conn, &sh, ev).await,
            _ => send_event_on(conn, ev).await,
        }
    }

    /// The per-session state of `conn`, if it is still `id`'s session.
    pub(crate) fn shared(&self, id: EndpointId, conn: &Connection) -> Option<Arc<Shared>> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .get(&id)
            .filter(|s| s.conn.stable_id() == conn.stable_id())
            .map(|s| s.shared.clone())
    }

    /// What the live session with `peer_id` says about the peer; `None` without a session.
    pub fn peer_session(&self, peer_id: &str) -> Option<PeerSession> {
        let id = identity::parse_device_id(peer_id).ok()?;
        let sessions = self.sessions.lock().unwrap();
        let s = sessions
            .get(&id)
            .filter(|s| s.conn.close_reason().is_none())?;
        let mut p = s.shared.peer.lock().unwrap().clone();
        let ours = network_tag(
            &s.shared.net_key,
            self.link.lock().unwrap().bssid.as_deref(),
        );
        p.same_network = !ours.is_empty() && ours == p.link.network_tag;
        Some(p)
    }

    /// Unlocking with the phone: the session's selected path is nearby, meaning USB, Bluetooth
    /// or the same local network (a private, link-local or loopback address), or both devices
    /// report the same Wi-Fi access point. Never the relay or a path across the internet alone.
    pub fn nearby(&self, peer_id: &str) -> bool {
        let Ok(id) = identity::parse_device_id(peer_id) else {
            return false;
        };
        let sessions = self.sessions.lock().unwrap();
        let Some(s) = sessions
            .get(&id)
            .filter(|s| s.conn.close_reason().is_none())
        else {
            return false;
        };
        let local = s.conn.paths().iter().any(|p| {
            p.is_selected()
                && matches!(p.remote_addr(), iroh::TransportAddr::Ip(a) if local_ip(a.ip()))
        });
        drop(sessions);
        // or both on the same Wi-Fi access point (by the phone's own report of it)
        local || self.peer_session(peer_id).is_some_and(|p| p.same_network)
    }

    /// What the live session with `peer_id` runs over right now; `None` without a session.
    pub fn route(&self, peer_id: &str) -> Option<Route> {
        let id = identity::parse_device_id(peer_id).ok()?;
        Some(self.route_of(id, &self.live_session(id)?))
    }

    pub(crate) fn route_of(&self, id: EndpointId, conn: &Connection) -> Route {
        let paths = conn.paths();
        // none is selected while iroh still prefers a dead older session's path: take what this one has
        let path = (paths.iter().find(|p| p.is_selected())).or_else(|| paths.iter().next());
        match path.map(|p| p.remote_addr().clone()) {
            Some(iroh::TransportAddr::Ip(a)) => match self.bridge_of(id) {
                Some((label, shim)) if shim == a && label.starts_with("ble:") => Route::Bluetooth,
                Some((_, shim)) if shim == a => Route::Usb,
                _ if local_ip(a.ip()) || same_v6_network(a, &self.local_addrs()) => Route::Network,
                _ => Route::Internet,
            },
            Some(_) => Route::Internet,
            None => Route::Network, // between paths
        }
    }

    /// The capability table with `peer_id` (T2, T50): from the live session's agreed features
    /// and platforms, or, without a session, as if the peer spoke only what it spoke before
    /// negotiation (the safe answer until it connects).
    pub fn capabilities(&self, peer_id: &str) -> Vec<Capability> {
        let ours = Side {
            platform: self.os.lock().unwrap().0.clone(),
            features: self.features(),
        };
        let theirs = match self.peer_session(peer_id) {
            Some(p) => Side {
                platform: p.platform,
                features: p.features,
            },
            None => Side::default(),
        };
        capabilities::table(&ours, &theirs)
    }

    /// Platform (`ios`, `ipados`, ...) and OS version sent in Hello from the next session on.
    pub fn set_platform(&self, platform: &str, os_version: &str) {
        let mut os = self.os.lock().unwrap();
        if !platform.is_empty() {
            os.0 = platform.into();
        }
        os.1 = os_version.into();
    }

    /// Features we offer in Hello.
    pub fn features(&self) -> Vec<String> {
        let mut f: Vec<String> = match &self.device.features {
            Some(f) => f.clone(),
            None => capabilities::SUPPORTED
                .iter()
                .map(|s| s.to_string())
                .collect(),
        };
        // only a device whose app gave us its radios can host or join (P5)
        if !self.has_direct_link() {
            f.retain(|x| x != capabilities::LINK_UPGRADE);
        }
        f
    }

    /// What this device lets its peers do; sent to every live session and each new one.
    pub async fn set_settings(self: &Arc<Self>, settings: PeerSettings) {
        *self.settings.lock().unwrap() = settings;
        let msg = Control {
            kind: Some(control::Kind::Settings(settings)),
        };
        self.broadcast_control(&msg).await;
    }

    /// Sets this device's links without telling anyone (at start, before any session; later
    /// changes go through [`Node::network_changed`]).
    pub fn set_link(&self, link: LocalLink) {
        *self.link.lock().unwrap() = link;
    }

    /// Call on every OS network-change signal (T6), with the current links if known.
    ///
    /// Tells iroh (which may rebind and migrate paths without reconnecting), then each paired
    /// peer: a live control.v2/1 session gets a LinkInfo update on the same connection; any other
    /// peer gets a fresh session ([`Node::check_in`]), whose Hello carries our new addresses.
    /// Thirty seconds later, peers that no discovery has seen get a subnet probe (T40).
    pub async fn network_changed(self: &Arc<Self>, link: Option<LocalLink>) {
        if let Some(l) = link {
            *self.link.lock().unwrap() = l;
        }
        let at = Instant::now();
        *self.net_changed.lock().unwrap() = at;
        self.endpoint.network_change().await;
        let peers: Vec<String> = self.peers().into_iter().map(|p| p.id).collect();
        let tasks = peers.into_iter().map(|p| {
            let node = self.clone();
            async move {
                let Ok(id) = identity::parse_device_id(&p) else {
                    return;
                };
                let live = node
                    .live_session(id)
                    .and_then(|c| node.shared(id, &c).map(|s| (c, s)));
                let r = match live {
                    Some((_, sh)) if sh.control.is_some() => node.send_link_update(&sh).await,
                    _ => node.check_in(&p).await,
                };
                if let Err(e) = r {
                    debug!(peer = %p, "after network change: {e:#}");
                }
            }
        });
        let mut set = tokio::task::JoinSet::new();
        for t in tasks {
            set.spawn(t);
        }
        set.join_all().await;
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(PROBE_AFTER).await;
            let Some(node) = node.upgrade() else { return };
            if *node.net_changed.lock().unwrap() != at {
                return; // a newer change has its own timer
            }
            node.probe_unseen(at).await;
        });
    }

    /// Subnet probe for every paired peer with no live session that no discovery saw since `since`.
    async fn probe_unseen(self: &Arc<Self>, since: Instant) {
        let ids: Vec<EndpointId> = (self.peers().iter())
            .filter_map(|p| identity::parse_device_id(&p.id).ok())
            .filter(|id| self.live_session(*id).is_none())
            .filter(|id| self.seen.lock().unwrap().get(id).is_none_or(|t| *t < since))
            .collect();
        for id in ids {
            if let Err(e) = self.subnet_probe(&id.to_z32()).await {
                debug!(peer = %id.fmt_short(), "subnet probe: {e:#}");
            }
        }
    }

    /// Looks for `peer_id` on every host of each local IPv4 /24 at Ferry's port (at most 254
    /// QUIC Initials per network), for networks that block mDNS and Bluetooth (T40).
    pub async fn subnet_probe(self: &Arc<Self>, peer_id: &str) -> Result<()> {
        let id = self.trusted(peer_id)?;
        let ours: Vec<SocketAddr> = self.endpoint.addr().ip_addrs().copied().collect();
        let candidates = probe_candidates(&ours, self.device.probe_port);
        ensure!(!candidates.is_empty(), "no IPv4 network to probe");
        let slot = DialSlot::new(&self.dials, id);
        let _lock = slot.lock.lock().await;
        if self.live_session(id).is_some() {
            return Ok(());
        }
        self.dial_addrs(id, candidates).await.map(drop)
    }

    pub(crate) async fn send_link_update(&self, sh: &Shared) -> Result<()> {
        let msg = Control {
            kind: Some(control::Kind::LinkUpdate(self.link_info(&sh.net_key))),
        };
        send_control(sh, &msg).await
    }

    async fn broadcast_control(&self, msg: &Control) {
        let shared: Vec<Arc<Shared>> = (self.sessions.lock().unwrap().values())
            .filter(|s| s.conn.close_reason().is_none())
            .map(|s| s.shared.clone())
            .collect();
        for sh in shared {
            if sh.control.is_some()
                && let Err(e) = send_control(&sh, msg).await
            {
                debug!("control message: {e:#}");
            }
        }
    }

    /// Our LinkInfo for a session keyed by `net_key`.
    pub(crate) fn link_info(&self, net_key: &[u8; 32]) -> LinkInfo {
        let l = self.link.lock().unwrap().clone();
        LinkInfo {
            radios: l.radios.iter().map(|r| *r as i32).collect(),
            network_tag: network_tag(net_key, l.bssid.as_deref()),
            channels_mhz: l.channels_mhz,
            can_host: l.can_host,
            can_join: l.can_join,
        }
    }

    /// Mac side: open a screen stream to a paired peer (see docs/screen-protocol.md).
    pub async fn open_screen(self: &Arc<Self>, peer_id: &str) -> Result<Screen> {
        let id = self.trusted(peer_id)?;
        let conn = self.session(id).await?;
        let (mut send, recv) = timeout(NET_TIMEOUT, conn.open_bi()).await??;
        write_prefix(&mut send, CH_SCREEN).await?;
        Ok(Screen {
            send,
            recv,
            live: ScreenLive::new(&self.screens),
            version: crate::channel::CHANNEL_VERSION,
            motion: None,
        })
    }

    /// P10.1, phone side: where this phone's adb daemon listens (`None` turns the tunnel off).
    pub fn set_adb_target(&self, target: Option<SocketAddr>) {
        self.tunnel.lock().unwrap().target = target;
    }

    /// P10.1, phone side: the computers with Remote phone turned on (off by default, S7).
    pub fn set_remote_phone_peers(&self, peers: Vec<String>) {
        self.tunnel.lock().unwrap().allowed = peers.into_iter().collect();
    }

    /// P11, phone: the app's camera (`None` = no camera; sessions end).
    pub fn set_camera_source(&self, source: Option<Arc<dyn crate::camera::CameraSource>>) {
        self.camera.lock().unwrap().source = source;
        crate::camera::enforce(&self.camera);
    }

    /// P11, phone: the computers with Camera turned on (off by default); a running session for a
    /// computer that was removed ends.
    pub fn set_camera_peers(&self, peers: impl IntoIterator<Item = String>) {
        self.camera.lock().unwrap().allowed = peers.into_iter().collect();
        crate::camera::enforce(&self.camera);
    }

    /// P11, desktop: start a paired phone's camera. Records arrive in `on_record` (from the
    /// network task: hand them off quickly); `on_end` gets the phone's reason if it ends there.
    pub async fn open_camera(
        self: &Arc<Self>,
        peer_id: &str,
        req: crate::camera::CameraStart,
        on_record: impl FnMut(crate::media::Record) + Send + 'static,
        on_end: impl FnOnce(String) + Send + 'static,
    ) -> Result<crate::camera::CameraSession> {
        crate::camera::CameraSession::open(
            self,
            self.camera_sinks.clone(),
            peer_id,
            req,
            on_record,
            on_end,
        )
        .await
    }

    /// Phone: the app's sound capture (`None` = none; a running session ends).
    pub fn set_audio_source(&self, source: Option<Arc<dyn crate::audio::AudioSource>>) {
        self.audio.lock().unwrap().source = source;
        crate::audio::enforce(&self.audio);
    }

    /// Phone: the computers with Sound turned on (off by default); a running session for a
    /// computer that was removed ends.
    pub fn set_audio_peers(&self, peers: impl IntoIterator<Item = String>) {
        self.audio.lock().unwrap().allowed = peers.into_iter().collect();
        crate::audio::enforce(&self.audio);
    }

    /// Computer: play a paired phone's sound here. Records arrive in `on_record` (from the
    /// network task: hand them off quickly); `on_end` gets the phone's reason if it ends there.
    pub async fn open_audio(
        self: &Arc<Self>,
        peer_id: &str,
        req: crate::audio::AudioStart,
        on_record: impl FnMut(crate::audio::Record) + Send + 'static,
        on_end: impl FnOnce(String) + Send + 'static,
    ) -> Result<crate::audio::AudioSession> {
        crate::audio::AudioSession::open(
            self,
            self.audio_sinks.clone(),
            peer_id,
            req,
            on_record,
            on_end,
        )
        .await
    }

    /// A uni stream to a paired peer (the caller writes the prefix).
    pub async fn open_uni_on(self: &Arc<Self>, peer_id: &str) -> Result<SendStream> {
        let id = self.trusted(peer_id)?;
        let conn = self.session(id).await?;
        Ok(timeout(NET_TIMEOUT, conn.open_uni()).await??)
    }

    /// A bi stream to a paired peer on `channel` (the caller writes the prefix).
    pub async fn open_bi_on(
        self: &Arc<Self>,
        peer_id: &str,
        _channel: u8,
    ) -> Result<(SendStream, RecvStream)> {
        let id = self.trusted(peer_id)?;
        let conn = self.session(id).await?;
        Ok(timeout(NET_TIMEOUT, conn.open_bi()).await??)
    }

    /// FSP2 source side (P9): a CH_SCREEN version 2 stream to a paired computer, plus the
    /// session for motion datagrams. Use [`crate::fsp2::SourceLink`].
    pub async fn open_control(
        self: &Arc<Self>,
        peer_id: &str,
    ) -> Result<(SendStream, RecvStream, Connection, ScreenLive)> {
        let id = self.trusted(peer_id)?;
        let conn = self.session(id).await?;
        let (mut send, recv) = timeout(NET_TIMEOUT, conn.open_bi()).await??;
        crate::channel::write_prefix_v(&mut send, CH_SCREEN, crate::fsp2::CHANNEL_VERSION).await?;
        Ok((send, recv, conn, ScreenLive::new(&self.screens)))
    }

    /// The live session with `id` (either direction), or a newly dialed one.
    async fn session(self: &Arc<Self>, id: EndpointId) -> Result<Connection> {
        let slot = DialSlot::new(&self.dials, id);
        let queued = Instant::now();
        let mut failed = slot.lock.lock().await;
        // re-checked under the lock: a concurrent caller may have just dialed
        if let Some(c) = self.live_session(id) {
            return Ok(c);
        }
        // The dial we queued behind failed: don't spend another timeout finding out again
        // (e.g. clipboard copies piling up for an unreachable phone).
        if let Some((at, why)) = &*failed
            && *at > queued
        {
            bail!("{why}");
        }
        let r = self.dial(id).await;
        if let Err(e) = &r {
            *failed = Some((Instant::now(), format!("{e:#}")));
        }
        r
    }

    /// Dials `id` and runs the new session (call with its dial lock held).
    async fn dial(self: &Arc<Self>, id: EndpointId) -> Result<Connection> {
        // iroh skips the lookup when it already has a path; name the USB one explicitly
        self.dial_addrs(id, self.usb_addr(id).into_iter().collect())
            .await
    }

    /// [`Node::dial`] with extra candidate addresses (USB bridge, subnet probe).
    async fn dial_addrs(
        self: &Arc<Self>,
        id: EndpointId,
        extra: Vec<SocketAddr>,
    ) -> Result<Connection> {
        let conn = timeout(
            NET_TIMEOUT,
            self.endpoint
                .connect(self.with_relay(addr_of(id, &extra)), ALPN_SESSION),
        )
        .await
        .context("connecting timed out (is the other device on this network?)")?
        .context("connect")?;
        let (control, theirs) = match hello_initiate(&conn, self.hello(&conn)).await {
            Ok(h) => h,
            // the peer dialed us at the same moment and kept its own connection: use that one
            Err(_) if let Some(c) = self.live_session(id) => return Ok(c),
            Err(e) => {
                return Err(e.context(match conn.close_reason() {
                    Some(r) => format!("session refused: {r}"),
                    None => "session handshake".into(),
                }));
            }
        };
        self.learn_addrs(id, &theirs);
        let shared = self.session_state(&conn, control, theirs);
        if let Err(winner) = self.adopt(id, &conn, true, shared.clone()) {
            return Ok(winner);
        }
        ensure!(self.keep_if_trusted(id, &conn), "this device was forgotten");
        self.session_started(&shared).await;
        let node = self.clone();
        let c = conn.clone();
        tokio::spawn(async move {
            node.serve_streams(&c).await;
            node.drop_session(id, &c);
        });
        Ok(conn)
    }

    /// Replaces `old` with a session dialed straight to `addrs`: once this device has left the
    /// network `old` ran on, no message gets through it to open a new path. Sends on `old` fail
    /// and resume on the new session; the dial lock keeps them waiting until there is one.
    /// False: no session there; `back` was called and, if possible, the peer reached as before.
    pub(crate) async fn move_session(
        self: &Arc<Self>,
        old: &Connection,
        addrs: Vec<SocketAddr>,
        wait: Duration,
        back: impl FnOnce() + Send,
    ) -> bool {
        let id = old.remote_id();
        let slot = DialSlot::new(&self.dials, id);
        let _dialing = slot.lock.lock().await;
        old.close(ERR_REPLACED.into(), b"moving to the direct link");
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            if let Ok(c) = self.dial_addrs(id, addrs.clone()).await {
                if !paths_on(&c, &addrs).is_empty() {
                    return true;
                }
                // reached some other way: the direct network leads nowhere. Not kept either,
                // as `back` may change the network under it
                c.close(ERR_REPLACED.into(), b"leaving the direct link");
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        back();
        // the previous Wi-Fi takes a while to come back
        let deadline = Instant::now() + 3 * wait;
        while self.live_session(id).is_none() && Instant::now() < deadline {
            if self.dial(id).await.is_err() {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        false
    }

    /// Per-session state from the peer's Hello. With control.v2/1 on both sides, the control
    /// stream carries Control messages from here on; otherwise it is only held open.
    fn session_state(
        &self,
        conn: &Connection,
        (send, recv): (SendStream, RecvStream),
        theirs: Hello,
    ) -> Arc<Shared> {
        let features = capabilities::intersect(&self.features(), &theirs.features);
        let v2 = features.iter().any(|f| f == CONTROL_V2);
        let (control, reader, hold) = if v2 {
            (Some(tokio::sync::Mutex::new(send)), Some(recv), None)
        } else {
            (None, None, Some((send, recv)))
        };
        let shared = Arc::new(Shared {
            id: conn.remote_id(),
            peer: Mutex::new(PeerSession {
                platform: theirs.platform,
                os_version: theirs.os_version,
                features,
                link: theirs.link.unwrap_or_default(),
                settings: PeerSettings::default(),
                same_network: false,
            }),
            control,
            events: tokio::sync::Mutex::new(None),
            net_key: exporter(conn, NET_LABEL),
            _hold: Mutex::new(hold),
        });
        if let Some(recv) = reader {
            tokio::spawn(read_control(
                self.this.clone(),
                Arc::downgrade(&shared),
                recv,
            ));
        }
        shared
    }

    /// Keeps the peer's platform in the trust store (P7), saved only when it changes.
    fn remember_platform(&self, id: EndpointId, platform: &str) {
        if platform.is_empty() {
            return;
        }
        let mut trust = self.trust.lock().unwrap();
        let Some(mut p) = trust.get(&id.to_z32()).cloned() else {
            return;
        };
        if p.platform != platform {
            p.platform = platform.to_string();
            if let Err(e) = trust.upsert(p) {
                warn!("save peer platform: {e:#}");
            }
        }
    }

    /// Right after a session is adopted: tell a control.v2/1 peer our settings.
    async fn session_started(&self, sh: &Shared) {
        let platform = sh.peer.lock().unwrap().platform.clone();
        self.remember_platform(sh.id, &platform);
        let settings = *self.settings.lock().unwrap();
        if sh.control.is_some() && settings != PeerSettings::default() {
            let msg = Control {
                kind: Some(control::Kind::Settings(settings)),
            };
            if let Err(e) = send_control(sh, &msg).await {
                debug!("send settings: {e:#}");
            }
        }
    }

    /// A file transfer is under way here, also while it only checksums and nothing is on the wire.
    pub(crate) fn transfer_live(&self) -> bool {
        !self.receiver.cancels().lock().unwrap().is_empty()
    }

    /// A screen session runs on this device.
    pub(crate) fn screen_live(&self) -> bool {
        self.screens.load(Ordering::Relaxed) > 0
    }

    pub(crate) fn live_session(&self, id: EndpointId) -> Option<Connection> {
        let sessions = self.sessions.lock().unwrap();
        (sessions.get(&id))
            .filter(|s| s.conn.close_reason().is_none())
            .map(|s| s.conn.clone())
    }

    /// Makes `conn` (`dialed` by us, or accepted) the session for `id`, closing any older one.
    ///
    /// When both sides dial each other at once, each would keep the other's connection and
    /// close its own, which is the one the other kept: both die. So within [`DIAL_RACE`] of
    /// the older one starting, both sides keep the connection dialed by the larger id. Err:
    /// `conn` lost that race and is closed; use the returned winner instead.
    fn adopt(
        &self,
        id: EndpointId,
        conn: &Connection,
        dialed: bool,
        shared: Arc<Shared>,
    ) -> Result<(), Connection> {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(old) = sessions.get(&id)
            && old.conn.stable_id() != conn.stable_id()
            && old.dialed != dialed
            && old.since.elapsed() < DIAL_RACE
            && old.conn.close_reason().is_none()
            && old.dialed == (self.endpoint.id() > id)
        {
            conn.close(ERR_REPLACED.into(), b"lost a simultaneous dial");
            return Err(old.conn.clone());
        }
        let new = Session {
            conn: conn.clone(),
            dialed,
            since: Instant::now(),
            shared,
        };
        if let Some(old) = sessions.insert(id, new)
            && old.conn.stable_id() != conn.stable_id()
        {
            old.conn
                .close(ERR_REPLACED.into(), b"replaced by a new session");
        }
        Ok(())
    }

    /// Forgetting a device closes the session it has; one whose Hello was still on its way then
    /// isn't among those yet. So once adopted, a session ends unless the device is still trusted.
    fn keep_if_trusted(&self, id: EndpointId, conn: &Connection) -> bool {
        let trusted = self.is_trusted(id);
        if !trusted {
            conn.close(ERR_FORGOTTEN.into(), b"forgotten");
            self.drop_session(id, conn);
        }
        trusted
    }

    fn drop_session(&self, id: EndpointId, conn: &Connection) {
        let mut sessions = self.sessions.lock().unwrap();
        if sessions
            .get(&id)
            .is_some_and(|s| s.conn.stable_id() == conn.stable_id())
        {
            sessions.remove(&id);
        }
    }

    pub async fn shutdown(&self) {
        self.usb_shutdown();
        #[cfg(feature = "mdns")]
        if let Some(m) = self.mdns.lock().unwrap().take() {
            m.shutdown();
        }
        self.endpoint.close().await;
    }

    fn me(&self) -> Me<'_> {
        Me {
            id: self.endpoint.id(),
            name: &self.name,
            presence_key: self.presence_key(),
        }
    }

    fn hello(&self, conn: &Connection) -> Hello {
        let (platform, os_version) = self.os.lock().unwrap().clone();
        Hello {
            protocol_version: PROTOCOL_VERSION,
            device_name: self.name.clone(),
            channels: std::iter::once(CH_CONTROL)
                .chain(self.services.channels())
                .map(u32::from)
                .collect(),
            addrs: self.lan_addrs().iter().map(ToString::to_string).collect(),
            features: self.features(),
            platform,
            os_version,
            link: Some(self.link_info(&exporter(conn, NET_LABEL))),
            presence_key: self.presence_key().to_vec(),
        }
    }

    /// Our current directly reachable addresses (as in tickets: no loopback/link-local v6).
    fn lan_addrs(&self) -> Vec<SocketAddr> {
        let mut addrs: Vec<SocketAddr> = (self.endpoint.addr().ip_addrs().copied())
            .filter(|a| !a.ip().is_loopback() && !is_link_local_v6(a.ip()))
            .collect();
        addrs.sort_by_key(SocketAddr::is_ipv6); // v4 first: shorter and what phones usually reach
        addrs.truncate(MAX_TICKET_ADDRS);
        addrs
    }

    /// Records the LAN addresses a peer announced in its Hello, for later Wi-Fi dialing.
    fn learn_addrs(&self, id: EndpointId, h: &Hello) {
        self.learn_presence(id, &h.presence_key);
        let addrs: Vec<SocketAddr> = (h.addrs.iter().take(MAX_TICKET_ADDRS))
            .filter_map(|a| a.parse().ok())
            .filter(|a: &SocketAddr| !a.ip().is_loopback() && !a.ip().is_unspecified())
            .collect();
        if !addrs.is_empty() {
            self.remember_addrs(id, &addrs);
        }
    }

    pub(crate) fn is_trusted(&self, id: EndpointId) -> bool {
        self.trust.lock().unwrap().get(&id.to_z32()).is_some()
    }

    /// Parses `peer_id` and checks it is paired.
    /// A paired peer's name ("" if not paired).
    pub(crate) fn peer_name(&self, id: EndpointId) -> String {
        let trust = self.trust.lock().unwrap();
        trust
            .get(&id.to_z32())
            .map(|p| p.name.clone())
            .unwrap_or_default()
    }

    pub(crate) fn trusted(&self, peer_id: &str) -> Result<EndpointId> {
        let id = identity::parse_device_id(peer_id)?;
        ensure!(
            self.trust.lock().unwrap().get(&id.to_z32()).is_some(),
            "not a paired device: {peer_id}"
        );
        Ok(id)
    }

    fn store_peer(
        &self,
        id: EndpointId,
        p: PairedPeer,
        addrs: Vec<SocketAddr>,
    ) -> Result<TrustedPeer> {
        let peer = TrustedPeer {
            id: id.to_z32(),
            name: p.name,
            presence_key: hex::encode(p.presence_key),
            paired_at_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64),
            last_addrs: addrs,
            platform: String::new(),
        };
        self.trust.lock().unwrap().upsert(peer.clone())?;
        self.lookup.add_endpoint_info(addr_of(id, &peer.last_addrs));
        info!(peer = %peer.id, name = %peer.name, "paired");
        Ok(peer)
    }

    /// Newest addresses first; persisted only when the list changes. The dial lookup gets the
    /// same capped list (iroh's add_endpoint_info only ever adds, so it would grow with every
    /// network the devices meet on, and each connect would probe every stale address).
    fn remember_addrs(&self, id: EndpointId, new: &[SocketAddr]) {
        let mut trust = self.trust.lock().unwrap();
        let Some(mut p) = trust.get(&id.to_z32()).cloned() else {
            return;
        };
        let mut merged = new.to_vec();
        merged.extend(p.last_addrs.iter().filter(|a| !new.contains(a)));
        merged.truncate(MAX_LAST_ADDRS);
        self.lookup.set_endpoint_info(addr_of(id, &merged));
        if merged != p.last_addrs {
            p.last_addrs = merged;
            if let Err(e) = trust.upsert(p) {
                warn!("save peer addresses: {e:#}");
            }
        }
    }

    async fn handle_incoming(self: Arc<Self>, inc: Incoming) -> Result<()> {
        let from = match inc.remote_addr() {
            IncomingAddr::Ip(a) => Some(a),
            _ => None,
        };
        // P3.6: cap handshakes in flight, per source address and overall, before any work.
        let Some(_slot) = UnauthSlot::take(&self.unauth, from, Stage::Handshake) else {
            inc.refuse();
            debug!(?from, "refused connection: too many handshakes in flight");
            return Ok(());
        };
        let conn = inc.await.context("handshake")?;
        drop(_slot);
        if conn.alpn() == ALPN_SESSION {
            self.handle_session(conn, from).await
        } else if conn.alpn() == ALPN_PAIR || conn.alpn() == ALPN_PAIR_CODE {
            // Pairing connections are from keys we don't know yet: capped separately, and
            // refused before any message is read unless a ticket or code is on screen.
            let Some(_slot) = UnauthSlot::take(&self.unauth, from, Stage::Pairing) else {
                conn.close(ERR_LIMIT.into(), b"too many pairing attempts");
                bail!("too many pairing connections");
            };
            if conn.alpn() == ALPN_PAIR {
                self.handle_pair(conn, from).await
            } else {
                self.handle_pair_code(conn, from).await
            }
        } else if conn.alpn() == crate::drop::ALPN_DROP {
            // P13.3: a stranger's offer, only while receiving from anyone is on; capped like
            // pairing, and nothing is saved before the person says yes.
            if !self.drop.lock().unwrap().is_open() {
                conn.close(ERR_NOT_PAIRED.into(), b"not receiving");
                return Ok(());
            }
            let Some(_slot) = UnauthSlot::take(&self.unauth, from, Stage::Pairing) else {
                conn.close(ERR_LIMIT.into(), b"too many offers");
                bail!("too many drop connections");
            };
            crate::drop::handle_app(&self, &self.drop, conn).await
        } else {
            bail!("unexpected ALPN") // TLS only negotiates the ALPNs we configured
        }
    }

    async fn handle_pair(&self, conn: Connection, from: Option<SocketAddr>) -> Result<()> {
        if !self
            .ticket
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|t| Instant::now() < t.expires)
        {
            conn.close(pairing::ERR_PAIR_FAILED.into(), pairing::REASON_NOT_SHOWN);
            bail!("pairing attempt while no ticket is shown");
        }
        let check = |test: &dyn Fn(&[u8; 32]) -> bool| self.check_ticket(test);
        let peer = pairing::show(&conn, check, &self.me(), &self.confirm).await?;
        // a USB shim address is per bridge: never persist it
        let from = from.filter(|a| !self.is_usb_addr(*a));
        self.store_peer(conn.remote_id(), peer, from.into_iter().collect())?;
        Ok(())
    }

    /// S1 (T15): the ticket is burnt only by a valid proof. Invalid ones are counted, and after
    /// [`pairing::MAX_TICKET_FAILURES`] the ticket is replaced so its secret stops working.
    fn check_ticket(&self, test: &dyn Fn(&[u8; 32]) -> bool) -> Option<[u8; 32]> {
        let mut slot = self.ticket.lock().unwrap();
        let t = slot.as_mut().filter(|t| Instant::now() < t.expires)?;
        if test(&t.secret) {
            let secret = slot.take().map(|t| t.secret);
            drop(slot);
            #[cfg(feature = "mdns")]
            self.refresh_pairing_advert();
            return secret;
        }
        t.failures += 1;
        warn!(failures = t.failures, "invalid pairing ticket proof");
        if t.failures < pairing::MAX_TICKET_FAILURES {
            return None;
        }
        let secret: [u8; 32] = rand::random();
        *t = LiveTicket {
            secret,
            expires: Instant::now() + TICKET_TTL,
            failures: 0,
        };
        drop(slot);
        let ticket = self.ticket_string(secret);
        warn!("pairing ticket replaced after too many invalid proofs");
        (self.notices)(Notice::TicketReplaced { ticket });
        None
    }

    async fn handle_pair_code(&self, conn: Connection, from: Option<SocketAddr>) -> Result<()> {
        let code = self
            .code
            .lock()
            .unwrap()
            .as_ref()
            .filter(|c| Instant::now() < c.expires)
            .map(|c| c.digits.clone());
        let Some(code) = code else {
            conn.close(pairing::ERR_PAIR_FAILED.into(), pairing::REASON_NOT_SHOWN);
            bail!("typed-code pairing attempt while no code is shown");
        };
        let judge = |right: bool| self.judge_code(&code, right);
        let peer = pairing::show_code(&conn, code.clone(), judge, &self.me()).await?;
        let from = from.filter(|a| !self.is_usb_addr(*a));
        self.store_peer(conn.remote_id(), peer, from.into_iter().collect())?;
        Ok(())
    }

    /// One guess at the typed code, decided against the code live now (T16).
    fn judge_code(&self, guessed_against: &str, right: bool) -> Guess {
        let mut slot = self.code.lock().unwrap();
        let Some(c) = slot
            .as_mut()
            .filter(|c| c.digits == guessed_against && Instant::now() < c.expires)
        else {
            return Guess::Gone;
        };
        if right {
            *slot = None;
            drop(slot);
            #[cfg(feature = "mdns")]
            self.refresh_pairing_advert();
            return Guess::Right;
        }
        c.failures += 1;
        let n = c.failures;
        if n < pairing::MAX_CODE_FAILURES {
            drop(slot);
            warn!(attempts = n, "wrong pairing code typed");
            (self.notices)(Notice::WrongCode { attempts: n });
            return Guess::Wrong(n);
        }
        *slot = None;
        drop(slot);
        #[cfg(feature = "mdns")]
        self.refresh_pairing_advert();
        warn!("pairing code burnt after {n} wrong guesses");
        (self.notices)(Notice::CodeBurnt);
        Guess::Burnt
    }

    /// Session access control: the remote key is authenticated by TLS; it must be in the
    /// trust store or the connection is closed before any stream is read.
    async fn handle_session(&self, conn: Connection, from: Option<SocketAddr>) -> Result<()> {
        let id = conn.remote_id();
        if self.trust.lock().unwrap().get(&id.to_z32()).is_none() {
            conn.close(ERR_NOT_PAIRED.into(), b"not paired");
            debug!(remote = %id.fmt_short(), "refused session from unpaired device");
            return Ok(());
        }
        if let Some(a) = from.filter(|a| !self.is_usb_addr(*a)) {
            self.remember_addrs(id, &[a]);
        }
        let shared = match hello_respond(&conn, self.hello(&conn)).await {
            Ok((c, theirs)) => {
                self.learn_addrs(id, &theirs);
                self.session_state(&conn, c, theirs)
            }
            Err(e) => {
                conn.close(ERR_HELLO.into(), b"bad hello");
                return Err(e.context("session hello"));
            }
        };
        if self.adopt(id, &conn, false, shared.clone()).is_err() || !self.keep_if_trusted(id, &conn)
        {
            return Ok(());
        }
        self.session_started(&shared).await;
        self.serve_streams(&conn).await;
        self.drop_session(id, &conn);
        Ok(())
    }

    /// Routes the peer's streams until the connection ends. Both directions run this, so
    /// either side can push files or events over one session.
    async fn serve_streams(&self, conn: &Connection) {
        let peer = conn.remote_id().to_z32();
        loop {
            tokio::select! {
                bi = conn.accept_bi() => {
                    let Ok((send, recv)) = bi else { break };
                    let services = self.services.clone();
                    let peer = peer.clone();
                    tokio::spawn(async move { services.route_bi(peer, send, recv).await });
                }
                uni = conn.accept_uni() => {
                    let Ok(recv) = uni else { break };
                    let services = self.services.clone();
                    let peer = peer.clone();
                    tokio::spawn(async move { services.route_uni(peer, recv).await });
                }
                dg = conn.read_datagram() => {
                    let Ok(dg) = dg else { break };
                    // FSP2 motion (P9); anything else is ignored
                    if let Some(m) = crate::fsp2::Motion::decode(&dg) {
                        let mut sinks = self.motion_sinks.lock().unwrap();
                        if let Some(tx) = sinks.get(&peer)
                            && let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) = tx.try_send(m)
                        {
                            sinks.remove(&peer);
                        }
                    }
                }
            }
        }
        debug!(remote = %peer, reason = ?conn.close_reason(), "session ended");
    }
}

/// A device advertising typed-code pairing mode.
#[derive(Debug, Clone, PartialEq)]
pub struct PairingDevice {
    pub id: String,
    pub name: String,
    pub addrs: Vec<SocketAddr>,
}

/// Caps on connections from keys we haven't authenticated as paired (P3.6).
pub const MAX_HANDSHAKES: usize = 64;
pub const MAX_HANDSHAKES_PER_IP: usize = 16;
pub const MAX_PAIRING: usize = 8;
pub const MAX_PAIRING_PER_IP: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Stage {
    Handshake,
    Pairing,
}

#[derive(Default)]
struct Unauth {
    total: HashMap<Stage, usize>,
    per_ip: HashMap<(Stage, std::net::IpAddr), usize>,
}

/// One counted unauthenticated connection; released on drop.
struct UnauthSlot<'a> {
    unauth: &'a Mutex<Unauth>,
    stage: Stage,
    ip: Option<std::net::IpAddr>,
}

impl<'a> UnauthSlot<'a> {
    fn take(unauth: &'a Mutex<Unauth>, from: Option<SocketAddr>, stage: Stage) -> Option<Self> {
        let (max, max_ip) = match stage {
            Stage::Handshake => (MAX_HANDSHAKES, MAX_HANDSHAKES_PER_IP),
            Stage::Pairing => (MAX_PAIRING, MAX_PAIRING_PER_IP),
        };
        let ip = from.map(|a| a.ip());
        let mut u = unauth.lock().unwrap();
        let total = u.total.get(&stage).copied().unwrap_or(0);
        let here = ip.map_or(0, |ip| u.per_ip.get(&(stage, ip)).copied().unwrap_or(0));
        if total >= max || here >= max_ip {
            return None;
        }
        *u.total.entry(stage).or_default() += 1;
        if let Some(ip) = ip {
            *u.per_ip.entry((stage, ip)).or_default() += 1;
        }
        Some(Self { unauth, stage, ip })
    }
}

impl Drop for UnauthSlot<'_> {
    fn drop(&mut self) {
        let mut u = self.unauth.lock().unwrap();
        if let Some(n) = u.total.get_mut(&self.stage) {
            *n -= 1;
        }
        if let Some(ip) = self.ip {
            let k = (self.stage, ip);
            if let Some(n) = u.per_ip.get_mut(&k) {
                *n -= 1;
                if *n == 0 {
                    u.per_ip.remove(&k);
                }
            }
        }
    }
}

/// Per peer: the dial lock, holding when and why the last dial failed.
type DialLock = tokio::sync::Mutex<Option<(Instant, String)>>;
type DialLocks = Mutex<HashMap<EndpointId, Arc<DialLock>>>;

/// Packets received so far on each path of `conn`.
pub(crate) fn rx_by_path(conn: &Connection) -> HashMap<String, u64> {
    rx_where(conn, |_| true)
}

/// [`rx_by_path`] of the paths that run over the network `hosts` are on. The peer's address alone
/// doesn't tell: joined to a phone, this device also reaches the phone's other addresses there.
pub(crate) fn paths_on(conn: &Connection, hosts: &[SocketAddr]) -> HashMap<String, u64> {
    rx_where(
        conn,
        |a| matches!(a, iroh::TransportAddr::Ip(a) if goes_over(*a, hosts)),
    )
}

fn rx_where(
    conn: &Connection,
    keep: impl Fn(&iroh::TransportAddr) -> bool,
) -> HashMap<String, u64> {
    (conn.paths().iter())
        .filter(|p| keep(p.remote_addr()))
        .map(|p| (format!("{:?}", p.id()), p.stats().udp_rx.datagrams))
        .collect()
}

/// Whether packets to `to` leave from an address in the same /24 as one of `hosts` (every
/// platform's hosted network is one), or `to` is one of them.
fn goes_over(to: SocketAddr, hosts: &[SocketAddr]) -> bool {
    use std::net::IpAddr::V4;
    let ip = to.ip().to_canonical();
    if hosts.iter().any(|h| h.ip() == ip) {
        return true;
    }
    // connecting a UDP socket sends nothing: it only looks up the route
    let from = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| s.connect((ip, to.port())).and_then(|()| s.local_addr()));
    let Ok(V4(from)) = from.map(|a| a.ip()) else {
        return false;
    };
    (hosts.iter()).any(|h| matches!(h.ip(), V4(h) if h.octets()[..3] == from.octets()[..3]))
}

/// One caller's share of a peer's dial lock; the map entry is removed when the last one drops
/// (also when the dialing future is cancelled).
struct DialSlot<'a> {
    dials: &'a DialLocks,
    id: EndpointId,
    lock: Arc<DialLock>,
}

impl<'a> DialSlot<'a> {
    fn new(dials: &'a DialLocks, id: EndpointId) -> Self {
        let lock = dials.lock().unwrap().entry(id).or_default().clone();
        Self { dials, id, lock }
    }
}

impl Drop for DialSlot<'_> {
    fn drop(&mut self) {
        let mut dials = self.dials.lock().unwrap();
        // clones are only taken under this map lock, so 2 = the map's and ours
        if Arc::strong_count(&self.lock) == 2
            && dials
                .get(&self.id)
                .is_some_and(|l| Arc::ptr_eq(l, &self.lock))
        {
            dials.remove(&self.id);
        }
    }
}

/// Closes sessions with no stream traffic for two checks in a row (~30 s): iroh pings an
/// open path every 5 s, which keeps a phone's Wi-Fi radio awake. Sends redial on demand.
async fn reap_idle_sessions(node: std::sync::Weak<Node>) {
    const EVERY: Duration = Duration::from_secs(15);
    // stable_id -> (stream frames seen at last check, consecutive idle checks)
    let mut seen: HashMap<usize, (u64, u8)> = HashMap::new();
    loop {
        tokio::time::sleep(EVERY).await;
        let Some(node) = node.upgrade() else { return };
        if node.screens.load(Ordering::Relaxed) > 0 {
            seen.clear();
            continue;
        }
        let conns: Vec<Connection> = (node.sessions.lock().unwrap().values())
            .map(|s| s.conn.clone())
            .collect();
        let mut next = HashMap::new();
        for c in conns {
            let st = c.stats();
            let frames = st.frame_tx.stream + st.frame_rx.stream;
            let idle = match seen.get(&c.stable_id()) {
                Some(&(f, n)) if f == frames => n + 1,
                _ => 0,
            };
            if idle >= 2 {
                debug!(remote = %c.remote_id().fmt_short(), "closing idle session");
                c.close(ERR_IDLE.into(), b"idle");
            } else {
                next.insert(c.stable_id(), (frames, idle));
            }
        }
        seen = next;
    }
}

/// Deletes partial files untouched for 7 days (T53), at start and then daily.
async fn clean_partials(node: std::sync::Weak<Node>) {
    loop {
        let Some(n) = node.upgrade() else { return };
        let rx = n.receiver.clone();
        drop(n);
        let gone =
            tokio::task::spawn_blocking(move || rx.clean_partials(file::manifest::PARTIAL_MAX_AGE))
                .await
                .unwrap_or(0);
        if gone > 0 {
            info!("deleted {gone} partial files older than 7 days");
        }
        tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
    }
}

async fn send_event_on(conn: &Connection, ev: &Event) -> Result<()> {
    let heard = conn.stats().udp_rx.datagrams;
    let mut s = timeout(NET_TIMEOUT, conn.open_uni()).await??;
    write_prefix(&mut s, CH_EVENTS).await?;
    write_msg(&mut s, ev).await?;
    s.finish()?;
    // Wait for the peer's ack: finish() only buffers, so a dead session would drop it silently.
    let acked = s.stopped();
    tokio::pin!(acked);
    if let Ok(r) = timeout(EVENT_ACK_TIMEOUT, &mut acked).await {
        r?;
    } else {
        // Still hearing from the peer: alive, just slow (a busy Bluetooth link queues seconds
        // behind a transfer). Keep waiting; the caller's redial would kill that transfer.
        ensure!(
            conn.stats().udp_rx.datagrams > heard,
            "event not acknowledged"
        );
        timeout(NET_TIMEOUT, acked)
            .await
            .context("event not acknowledged")??;
    }
    // shortcut: one stream per event, so two events sent back to back may arrive out of
    // order; use a single ordered stream per session if that ever matters (notif add/remove).
    Ok(())
}

/// One event on the ordered stream (events.ordered/1), opening it first if needed. The stream
/// keeps its order; liveness is the peer acknowledging our packets (any packet from it).
async fn send_event_ordered(conn: &Connection, sh: &Shared, ev: &Event) -> Result<()> {
    let heard = conn.stats().udp_rx.datagrams;
    {
        let mut slot = sh.events.lock().await;
        if slot.is_none() {
            let mut s = timeout(NET_TIMEOUT, conn.open_uni()).await??;
            s.set_priority(EVENTS_PRIORITY)?;
            write_prefix(&mut s, CH_EVENTS).await?;
            *slot = Some(s);
        }
        let s = slot.as_mut().expect("just opened");
        if let Err(e) = write_msg(s, ev).await {
            *slot = None;
            return Err(e);
        }
    }
    // A live peer acknowledges within a round trip (during a transfer, its ACKs for file data
    // arrive all the time); a restarted one never will. Poll finely: this wait is per event.
    let deadline = Instant::now() + EVENT_ACK_TIMEOUT;
    let mut spins = 0;
    while conn.stats().udp_rx.datagrams == heard {
        ensure!(conn.close_reason().is_none(), "session closed");
        ensure!(Instant::now() < deadline, "event not acknowledged");
        if spins < 50 {
            spins += 1;
            tokio::task::yield_now().await;
        } else {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    Ok(())
}

pub(crate) async fn send_control(sh: &Shared, msg: &Control) -> Result<()> {
    let ctl = sh
        .control
        .as_ref()
        .context("peer doesn't speak control.v2/1")?;
    let mut s = ctl.lock().await;
    timeout(NET_TIMEOUT, write_msg(&mut *s, msg))
        .await
        .context("control stream timed out")?
}

/// Reads the peer's Control messages until the session ends.
async fn read_control(
    node: std::sync::Weak<Node>,
    shared: std::sync::Weak<Shared>,
    mut recv: RecvStream,
) {
    loop {
        let msg = match read_msg::<_, Control>(&mut recv).await {
            Ok(m) => m,
            Err(e) => {
                debug!("control stream ended: {e:#}");
                return;
            }
        };
        let Some(sh) = shared.upgrade() else { return };
        match msg.kind {
            Some(control::Kind::LinkUpdate(l)) => sh.peer.lock().unwrap().link = l,
            Some(control::Kind::Settings(s)) => sh.peer.lock().unwrap().settings = s,
            Some(control::Kind::PresenceKey(k)) => {
                if let Some(n) = node.upgrade() {
                    n.learn_presence(sh.id, &k);
                }
            }
            Some(
                k @ (control::Kind::UpgradeRequest(_)
                | control::Kind::UpgradeOffer(_)
                | control::Kind::UpgradeResult(_)
                | control::Kind::UpgradeClose(_)),
            ) => {
                if let Some(n) = node.upgrade() {
                    n.on_upgrade(&sh, k);
                }
            }
            None => {} // a kind this version doesn't know
        }
    }
}

const NET_LABEL: &[u8] = b"ferry net";

/// 32 bytes of this connection's TLS exporter under `label` (same on both sides).
fn exporter(conn: &Connection, label: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    if let Err(e) = conn.export_keying_material(&mut out, label, b"") {
        warn!("TLS exporter: {e:?}"); // never happens on an established TLS 1.3 connection
    }
    out
}

/// First 8 bytes of BLAKE3-keyed(net key, BSSID); empty without a BSSID.
pub(crate) fn network_tag(net_key: &[u8; 32], bssid: Option<&[u8]>) -> Vec<u8> {
    match bssid {
        Some(b) if !b.is_empty() => blake3::keyed_hash(net_key, b).as_bytes()[..8].to_vec(),
        _ => Vec::new(),
    }
}

/// Every host of each private IPv4 /24 we're on, at `port` (our own socket excluded); at most 254
/// per network.
pub(crate) fn probe_candidates(ours: &[SocketAddr], port: u16) -> Vec<SocketAddr> {
    let mut nets: Vec<[u8; 3]> = Vec::new();
    for a in ours {
        if let std::net::IpAddr::V4(v4) = a.ip()
            && (v4.is_private() || v4.is_link_local())
        {
            let o = v4.octets();
            let net = [o[0], o[1], o[2]];
            if !nets.contains(&net) {
                nets.push(net);
            }
        }
    }
    let mut out = Vec::new();
    for n in nets {
        for host in 1..=254u8 {
            let a = SocketAddr::from(([n[0], n[1], n[2], host], port));
            if !ours.contains(&a) {
                out.push(a);
            }
        }
    }
    out
}

/// Initiator opens the long-lived control stream. Keep the returned streams alive for
/// the life of the session.
async fn hello_initiate(
    conn: &Connection,
    ours: Hello,
) -> Result<((SendStream, RecvStream), Hello)> {
    let (mut send, mut recv) = timeout(NET_TIMEOUT, conn.open_bi()).await??;
    write_prefix(&mut send, CH_CONTROL).await?;
    write_msg(&mut send, &ours).await?;
    let theirs = check_hello(timeout(NET_TIMEOUT, read_msg(&mut recv)).await??)?;
    Ok(((send, recv), theirs))
}

async fn hello_respond(
    conn: &Connection,
    ours: Hello,
) -> Result<((SendStream, RecvStream), Hello)> {
    let (mut send, mut recv) = timeout(NET_TIMEOUT, conn.accept_bi()).await??;
    ensure!(
        timeout(NET_TIMEOUT, read_prefix(&mut recv)).await?? == CH_CONTROL,
        "first stream is not control"
    );
    let theirs = check_hello(timeout(NET_TIMEOUT, read_msg(&mut recv)).await??)?;
    write_msg(&mut send, &ours).await?;
    Ok(((send, recv), theirs))
}

fn check_hello(h: Hello) -> Result<Hello> {
    ensure!(
        h.protocol_version == PROTOCOL_VERSION,
        "peer speaks protocol {}",
        h.protocol_version
    );
    Ok(h)
}

pub(crate) fn addr_of(id: EndpointId, addrs: &[SocketAddr]) -> EndpointAddr {
    EndpointAddr::from_parts(id, addrs.iter().copied().map(TransportAddr::Ip))
}

/// Link-local v6 needs a scope id, which neither tickets nor iroh's lookup carry.
pub(crate) fn is_link_local_v6(ip: std::net::IpAddr) -> bool {
    matches!(ip, std::net::IpAddr::V6(v6) if v6.is_unicast_link_local())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_candidates_cover_each_private_24_once() {
        let ours: Vec<SocketAddr> = vec![
            "192.168.1.20:47101".parse().unwrap(),
            "192.168.1.20:5000".parse().unwrap(), // same network, another socket
            "10.0.5.7:47101".parse().unwrap(),
            "8.8.8.8:47101".parse().unwrap(), // public: never probed
            "127.0.0.1:47101".parse().unwrap(), // loopback: never probed
            "[fd00::1]:47101".parse().unwrap(), // v6: never probed
        ];
        let c = probe_candidates(&ours, 47101);
        assert_eq!(c.len(), 2 * 253, "both /24s, our own sockets left out");
        assert!(!c.contains(&"192.168.1.20:47101".parse().unwrap()));
        assert!(c.contains(&"192.168.1.1:47101".parse().unwrap()));
        assert!(c.contains(&"10.0.5.254:47101".parse().unwrap()));
        assert!(!c.iter().any(|a| a.ip().to_string().ends_with(".0") || a.ip().to_string().ends_with(".255")));
        assert!(probe_candidates(&["8.8.8.8:1".parse().unwrap()], 47101).is_empty());
    }

    #[test]
    fn network_tags() {
        let (k1, k2) = ([1u8; 32], [2u8; 32]);
        let ap = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
        assert_eq!(network_tag(&k1, Some(&ap)).len(), 8);
        assert_eq!(network_tag(&k1, Some(&ap)), network_tag(&k1, Some(&ap)));
        assert_ne!(
            network_tag(&k1, Some(&ap)),
            network_tag(&k2, Some(&ap)),
            "keyed per session"
        );
        assert_ne!(
            network_tag(&k1, Some(&ap)),
            network_tag(&k1, Some(&[0x02; 6]))
        );
        assert!(network_tag(&k1, None).is_empty());
        assert!(network_tag(&k1, Some(&[])).is_empty());
    }

    #[tokio::test]
    async fn dial_slots_clean_up() {
        let dials = DialLocks::default();
        let id = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let a = DialSlot::new(&dials, id);
        let held = a.lock.clone().lock_owned().await;
        let b = DialSlot::new(&dials, id);
        assert!(Arc::ptr_eq(&a.lock, &b.lock), "same peer shares one lock");
        assert!(b.lock.try_lock().is_err());
        drop(held);
        drop(a);
        assert_eq!(dials.lock().unwrap().len(), 1, "b still uses it");
        drop(b);
        assert!(dials.lock().unwrap().is_empty());
    }
}

/// A local address: loopback (the USB and Bluetooth bridges), private or link-local, IPv4 or IPv6.
pub fn local_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local(),
        std::net::IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return local_ip(v4.into());
            }
            let first = v.segments()[0];
            v.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Whether `a` is a public IPv6 address in the same /64 as one of `ours`: devices on one Wi-Fi
/// often reach each other that way.
fn same_v6_network(a: SocketAddr, ours: &[SocketAddr]) -> bool {
    use std::net::IpAddr::V6;
    let V6(a) = a.ip() else { return false };
    (ours.iter()).any(|o| matches!(o.ip(), V6(o) if o.segments()[..4] == a.segments()[..4]))
}

#[cfg(test)]
mod local_ip_tests {
    #[test]
    fn public_v6_on_the_same_wifi() {
        let a = |s: &str| s.parse::<std::net::SocketAddr>().unwrap();
        let ours = [a("192.168.1.2:1"), a("[2001:db8:1:2::5]:1")];
        assert!(super::same_v6_network(a("[2001:db8:1:2:9::1]:7"), &ours));
        assert!(
            !super::same_v6_network(a("[2001:db8:1:3::5]:7"), &ours),
            "mobile data"
        );
        assert!(!super::same_v6_network(a("192.0.2.1:7"), &ours));
    }

    #[test]
    fn which_network_packets_take() {
        let a = |s: &str| s.parse::<std::net::SocketAddr>().unwrap();
        let to = a("127.0.0.1:9");
        assert!(super::goes_over(to, &[a("127.0.0.77:1")]), "same network");
        assert!(super::goes_over(a("192.0.2.1:9"), &[a("192.0.2.1:1")]));
        assert!(!super::goes_over(to, &[a("192.0.2.1:1")]), "another one");
    }

    #[test]
    fn local_addresses() {
        for a in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.5",
            "172.16.0.9",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.1.5",
        ] {
            assert!(super::local_ip(a.parse().unwrap()), "{a}");
        }
        for a in ["8.8.8.8", "100.64.1.1", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert!(!super::local_ip(a.parse().unwrap()), "{a}");
        }
    }
}
