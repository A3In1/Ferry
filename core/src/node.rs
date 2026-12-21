//! The running device: iroh endpoint + trust store + channel routing.
//!
//! Relays and n0 DNS lookups are disabled (no traffic leaves the LAN). Peer addresses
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
use crate::pairing::{self, Me, PairedPeer, TICKET_TTL, Ticket};
use crate::proto::{Control, Event, Hello, LinkInfo, PeerSettings, control};
use crate::services::{EventService, FileService, ScreenService, Services};
use crate::trust::{TrustStore, TrustedPeer};
use crate::{ALPN_PAIR, ALPN_SESSION, PROTOCOL_VERSION, discovery, identity};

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

/// A CH_SCREEN bi stream carrying FSP1 bytes (after the channel prefix).
/// While any is alive the idle reaper leaves sessions open (cursor sharing can be silent).
pub struct Screen {
    pub send: SendStream,
    pub recv: RecvStream,
    pub live: ScreenLive,
}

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
struct Shared {
    /// What the peer said in Hello, plus Control updates.
    peer: Mutex<PeerSession>,
    /// Our side of the control stream when both speak control.v2/1.
    control: Option<tokio::sync::Mutex<SendStream>>,
    /// The ordered events stream (events.ordered/1), opened on first use.
    events: tokio::sync::Mutex<Option<SendStream>>,
    /// Without control.v2/1: the control stream, held open for the session's life.
    _hold: Mutex<Option<(SendStream, RecvStream)>>,
    /// Key for network tags on this session (TLS exporter "ferry net").
    net_key: [u8; 32],
}

impl Shared {
    fn has(&self, feature: &str) -> bool {
        self.peer
            .lock()
            .unwrap()
            .features
            .iter()
            .any(|f| f == feature)
    }
}

pub struct Node {
    pub(crate) endpoint: Endpoint,
    lookup: MemoryLookup,
    /// Only live USB shim addresses; iroh merges it with `lookup`.
    pub(crate) usb_lookup: MemoryLookup,
    pub(crate) usb: Mutex<crate::usb::UsbState>,
    name: String,
    presence_key: [u8; 32],
    presence_nonce: Mutex<([u8; 8], Instant)>,
    trust: Mutex<TrustStore>,
    /// The one live pairing ticket: (secret, expiry). A new ticket replaces the old one.
    ticket: Mutex<Option<([u8; 32], Instant)>>,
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
    services: Services,
    device: DeviceInfo,
    /// Platform and OS version for Hello; apps may set them after start ([`Node::set_platform`]).
    os: Mutex<(String, String)>,
    link: Mutex<LocalLink>,
    settings: Mutex<PeerSettings>,
    /// When the network last changed, and when each peer was last seen by any discovery.
    net_changed: Mutex<Instant>,
    seen: Mutex<HashMap<EndpointId, Instant>>,
    /// Pause switches of live file.manifest/1 sends.
    pauses: Mutex<HashMap<[u8; 16], tokio::sync::watch::Sender<bool>>>,
    #[cfg(feature = "mdns")]
    mdns: Mutex<Option<discovery::Mdns>>,
}

impl Node {
    /// Load identity + trust store, bind the endpoint, start the accept loop
    /// (and mDNS advertise/browse when the `mdns` feature is on).
    pub async fn start(cfg: NodeConfig) -> Result<Arc<Node>> {
        let ident = identity::load_or_create(&cfg.data_dir)?;
        let trust = TrustStore::load(&cfg.data_dir)?;
        let lookup = MemoryLookup::new();
        let usb_lookup = MemoryLookup::with_provenance("usb");
        for p in trust.list() {
            if let Ok(id) = identity::parse_device_id(&p.id) {
                lookup.add_endpoint_info(addr_of(id, &p.last_addrs));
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
            Ok(Endpoint::builder(presets::Minimal)
                .transport_config(transport.clone())
                .secret_key(ident.secret_key.clone())
                .alpns(vec![ALPN_SESSION.to_vec(), ALPN_PAIR.to_vec()])
                .relay_mode(RelayMode::Disabled)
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
        let receiver = Receiver::new(cfg.download_dir, cfg.accept, cfg.events.clone());
        let mut services = Services::default();
        services.register(Arc::new(FileService(receiver.clone())));
        services.register(Arc::new(EventService(cfg.on_event)));
        services.register(Arc::new(ScreenService {
            on_screen: cfg.on_screen,
            live: screens.clone(),
        }));
        let mut device = cfg.device;
        if device.platform.is_empty() {
            device.platform = capabilities::this_platform().into();
        }
        let node = Arc::new(Node {
            endpoint,
            lookup,
            usb_lookup,
            usb: Mutex::default(),
            name: pairing::clean_name(&cfg.device_name),
            presence_key: ident.presence_key,
            presence_nonce: Mutex::new((rand::random(), Instant::now())),
            trust: Mutex::new(trust),
            ticket: Mutex::new(None),
            confirm: cfg.confirm_pairing,
            receiver,
            events: cfg.events,
            sessions: Mutex::default(),
            dials: Mutex::default(),
            screens,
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
        *self.ticket.lock().unwrap() = Some((secret, Instant::now() + TICKET_TTL));
        let addrs = self.lan_addrs();
        Ok(Ticket {
            id: self.endpoint.id(),
            secret,
            name: self.name.clone(),
            addrs,
        }
        .to_string())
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
        Ok(())
    }

    /// Addresses found by native discovery (Bonjour / NsdManager) for a paired peer.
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
        discovery::ble_uuid(&self.presence_key, &self.nonce())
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
        discovery::presence_txt(&self.presence_key, &self.nonce())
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
                crate::proto::manifest::Origin::User,
                self.events.clone(),
                cancels,
                Some(pause),
            )
            .await;
            self.pauses.lock().unwrap().remove(&tid);
            r
        } else {
            file::send_named(conn, files, tid, self.events.clone(), cancels).await
        }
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
    fn shared(&self, id: EndpointId, conn: &Connection) -> Option<Arc<Shared>> {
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
        match &self.device.features {
            Some(f) => f.clone(),
            None => capabilities::SUPPORTED
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }

    /// What this device lets its peers do; sent to every live session and each new one.
    pub async fn set_settings(self: &Arc<Self>, settings: PeerSettings) {
        *self.settings.lock().unwrap() = settings;
        let msg = Control {
            kind: Some(control::Kind::Settings(settings)),
        };
        self.broadcast_control(&msg).await;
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

    async fn send_link_update(&self, sh: &Shared) -> Result<()> {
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
    fn link_info(&self, net_key: &[u8; 32]) -> LinkInfo {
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
        })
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
            self.endpoint.connect(addr_of(id, &extra), ALPN_SESSION),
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
        self.session_started(&shared).await;
        let node = self.clone();
        let c = conn.clone();
        tokio::spawn(async move {
            node.serve_streams(&c).await;
            node.drop_session(id, &c);
        });
        Ok(conn)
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
            tokio::spawn(read_control(Arc::downgrade(&shared), recv));
        }
        shared
    }

    /// Right after a session is adopted: tell a control.v2/1 peer our settings.
    async fn session_started(&self, sh: &Shared) {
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

    fn live_session(&self, id: EndpointId) -> Option<Connection> {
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
            name: &self.name,
            presence_key: &self.presence_key,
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
        let addrs: Vec<SocketAddr> = (h.addrs.iter().take(MAX_TICKET_ADDRS))
            .filter_map(|a| a.parse().ok())
            .filter(|a: &SocketAddr| !a.ip().is_loopback() && !a.ip().is_unspecified())
            .collect();
        if !addrs.is_empty() {
            self.remember_addrs(id, &addrs);
        }
    }

    /// Parses `peer_id` and checks it is paired.
    fn trusted(&self, peer_id: &str) -> Result<EndpointId> {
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
        let conn = inc.await.context("handshake")?;
        if conn.alpn() == ALPN_PAIR {
            self.handle_pair(conn, from).await
        } else if conn.alpn() == ALPN_SESSION {
            self.handle_session(conn, from).await
        } else {
            bail!("unexpected ALPN") // TLS only negotiates the ALPNs we configured
        }
    }

    async fn handle_pair(&self, conn: Connection, from: Option<SocketAddr>) -> Result<()> {
        if self.ticket.lock().unwrap().is_none() {
            conn.close(pairing::ERR_PAIR_REJECTED.into(), b"not pairing");
            bail!("pairing attempt while no ticket is shown");
        }
        let take = || {
            let t = self.ticket.lock().unwrap().take();
            t.filter(|(_, exp)| Instant::now() < *exp).map(|(s, _)| s)
        };
        let peer = pairing::show(&conn, take, &self.me(), &self.confirm).await?;
        // a USB shim address is per bridge: never persist it
        let from = from.filter(|a| !self.is_usb_addr(*a));
        self.store_peer(conn.remote_id(), peer, from.into_iter().collect())?;
        Ok(())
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
        if self.adopt(id, &conn, false, shared.clone()).is_err() {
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
            }
        }
        debug!(remote = %peer, reason = ?conn.close_reason(), "session ended");
    }
}

/// Per peer: the dial lock, holding when and why the last dial failed.
type DialLock = tokio::sync::Mutex<Option<(Instant, String)>>;
type DialLocks = Mutex<HashMap<EndpointId, Arc<DialLock>>>;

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

async fn send_control(sh: &Shared, msg: &Control) -> Result<()> {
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
async fn read_control(shared: std::sync::Weak<Shared>, mut recv: RecvStream) {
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
            // Direct-link upgrades are P5 (link.upgrade/1); a peer only sends them once both list it.
            Some(other) => debug!("control message not handled yet: {other:?}"),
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
