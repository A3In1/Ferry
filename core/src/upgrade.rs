//! Direct Wi-Fi upgrade, `link.upgrade/1` (P5.1).
//!
//! Two paired devices with no shared Wi-Fi (only Bluetooth between them, or on different
//! networks) get a Wi-Fi-speed path for a big transfer: one hosts a network, the other joins
//! it, and the host's addresses become one more path of the same QUIC session, so the
//! transfer moves without restarting and Bluetooth stays as backup.
//!
//! Who hosts comes from [`elect`] (the spec's "Who hosts the direct Wi-Fi link" table): an
//! Android phone hosts for anyone; Windows or Linux host for Macs and iPhones; Macs, iPhones
//! and iPads never host (their OS doesn't let an app), and Apple pairs use AWDL or Wi-Fi Aware
//! natively instead. The network name is fixed per pairing ([`ssid`]); the passphrase is fresh
//! each time ([`passphrase`]) and only ever sent inside the encrypted session.
//!
//! Wire (Control messages, both sides list `link.upgrade/1`):
//! - The side that needs bandwidth sends `UpgradeRequest` (or, if it is the host, starts
//!   hosting and sends `UpgradeOffer` straight away).
//! - The host starts its network and sends `UpgradeOffer`.
//! - The joiner asks its user if it must leave its Wi-Fi, joins, adds the host's addresses as
//!   a path and answers `UpgradeResult`.
//! - After 60 s without stream traffic the host sends `UpgradeClose` and stops; the joiner
//!   leaves the network (the app restores its previous Wi-Fi).
//!
//! Failures back off 10 s, 30 s, then 120 s per peer, and the next try lets the other side
//! host when it can.
//!
//! The radios are the app's: it implements [`DirectLink`] (LocalOnlyHotspot or Wi-Fi Direct
//! on Android, CoreWLAN on the Mac).

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::{Duration, Instant};

use anyhow::Result;
use iroh::EndpointId;

pub use crate::proto::upgrade_request::Purpose;
pub use crate::proto::upgrade_result::Reason;

/// A transfer at least this big triggers an upgrade (screen control and camera always do).
pub const MIN_BYTES: u64 = 5 << 20;
/// Files at least this big also upgrade when both share a Wi-Fi: a direct link skips the router,
/// but the joiner may lose its internet meanwhile, so it must be worth the switch.
pub const SAME_WIFI_MIN_BYTES: u64 = 500 << 20;
/// The host closes the network after this long without stream traffic.
pub const IDLE_CLOSE: Duration = Duration::from_secs(60);
/// The same after a file transfer between devices that also reach each other another way than
/// Bluetooth: nothing is lost by closing, and the joiner gets its internet back.
pub const IDLE_CLOSE_FILES: Duration = Duration::from_secs(10);
/// Waits after the 1st, 2nd and later failures with one peer.
pub const BACKOFF: [Duration; 3] = [
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(120),
];

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A network this device is hosting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hosted {
    pub channel_mhz: u32,
    /// This device's addresses on the hosted network (the core adds its port).
    pub ips: Vec<std::net::IpAddr>,
}

/// The app's radios. Every method may take seconds; none runs on the main thread.
pub trait DirectLink: Send + Sync {
    /// Starts a network named `ssid` with `passphrase` that admits only Ferry's UDP port, for
    /// a peer on `peer_platform` (an Android host uses Wi-Fi Direct for another phone, which
    /// joins without leaving its Wi-Fi, and a hotspot for a computer).
    fn host<'a>(
        &'a self,
        ssid: &'a str,
        passphrase: &'a str,
        peer_platform: &'a str,
    ) -> BoxFuture<'a, Result<Hosted>>;
    /// Stops the hosted network (idempotent).
    fn stop_host(&self);
    /// Whether this device may leave its Wi-Fi to join `peer_name`'s network for `bytes`
    /// (the app asks: Allow once, Always for this device, or Decline).
    fn allow_join<'a>(
        &'a self,
        peer_id: &'a str,
        peer_name: &'a str,
        bytes: u64,
        purpose: Purpose,
    ) -> BoxFuture<'a, bool>;
    /// Joins the network with no default route and no DNS. Remember the previous Wi-Fi, also
    /// across a crash, so [`DirectLink::leave`] (or the next start) can restore it.
    fn join<'a>(
        &'a self,
        ssid: &'a str,
        passphrase: &'a str,
        channel_mhz: u32,
    ) -> BoxFuture<'a, Result<()>>;
    /// Leaves the joined network and restores the previous Wi-Fi (idempotent).
    fn leave(&self);
}

/// One side, as the election needs it.
#[derive(Debug, Clone)]
pub struct Who<'a> {
    pub id: EndpointId,
    pub platform: &'a str,
    pub can_host: bool,
    pub can_join: bool,
}

/// What this device does in an upgrade with a peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Join,
}

/// How willing a platform is to host: higher hosts. 0 = never (Apple).
fn rank(platform: &str) -> u8 {
    match platform {
        "android" => 3,
        "windows" => 2,
        "linux" => 1,
        _ => 0,
    }
}

fn apple(platform: &str) -> bool {
    matches!(platform, "macos" | "ios" | "ipados")
}

/// Our role, or `None` when this upgrade doesn't apply (two Apple devices use AWDL or Wi-Fi
/// Aware natively; neither can host). `alternate` picks the other host, for the retry after
/// the first choice failed. Both sides compute the same answer.
pub fn elect(ours: &Who<'_>, theirs: &Who<'_>, alternate: bool) -> Option<Role> {
    if apple(ours.platform) && apple(theirs.platform) {
        return None;
    }
    let (ro, rt) = (rank(ours.platform), rank(theirs.platform));
    // the spec's table, ties (same platform) broken by the larger device id
    let we_first = ro > rt || (ro == rt && ours.id.as_bytes() > theirs.id.as_bytes());
    let order = if we_first {
        [Role::Host, Role::Join]
    } else {
        [Role::Join, Role::Host]
    };
    let able = |r: Role| match r {
        Role::Host => ours.can_host && theirs.can_join,
        Role::Join => theirs.can_host && ours.can_join,
    };
    let hosts = |r: Role| match r {
        Role::Host => rank(ours.platform) > 0,
        Role::Join => rank(theirs.platform) > 0,
    };
    let options: Vec<Role> = order.into_iter().filter(|&r| hosts(r) && able(r)).collect();
    match (options.as_slice(), alternate) {
        ([first, ..], false) => Some(*first),
        ([_, second], true) => Some(*second),
        ([only], true) => Some(*only),
        _ => None,
    }
}

/// `DIRECT-Fy-<6 hex of BLAKE3(pairing id)>`: the same on both devices and for every upgrade
/// between them (so a phone can remember it), different for every pairing. The pairing id is
/// both device ids, smaller first.
pub fn ssid(a: &EndpointId, b: &EndpointId) -> String {
    let (lo, hi) = if a.as_bytes() <= b.as_bytes() {
        (a, b)
    } else {
        (b, a)
    };
    let mut h = blake3::Hasher::new();
    h.update(b"ferry direct link");
    h.update(lo.as_bytes());
    h.update(hi.as_bytes());
    format!("DIRECT-Fy-{}", hex::encode(&h.finalize().as_bytes()[..3]))
}

/// 32 random letters and digits (~190 bits), fresh for every upgrade.
pub fn passphrase() -> String {
    const ABC: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    (0..32)
        .map(|_| {
            // rejection sampling keeps it uniform
            loop {
                let b: u8 = rand::random();
                if (b as usize) < 256 - 256 % ABC.len() {
                    return ABC[b as usize % ABC.len()] as char;
                }
            }
        })
        .collect()
}

/// What the session looks like for the trigger.
#[derive(Debug, Clone, Default)]
pub struct Paths {
    /// Some path goes over a USB cable (faster than any direct link: never upgrade).
    pub usb: bool,
    /// Every open path goes over a Bluetooth bridge.
    pub bluetooth_only: bool,
    /// The session runs across the internet, e.g. the phone's mobile data.
    pub internet: bool,
    /// Both network tags, as sent in LinkInfo (empty = no Wi-Fi).
    pub our_tag: Vec<u8>,
    pub their_tag: Vec<u8>,
}

/// Whether a transfer of `bytes` (or a screen or camera session) should ask for a direct link.
pub fn wanted(purpose: Purpose, bytes: u64, p: &Paths) -> Result<(), Reason> {
    if purpose == Purpose::Files && bytes < MIN_BYTES {
        return Err(Reason::NotSupported);
    }
    if p.usb {
        return Err(Reason::NotSupported);
    }
    if purpose == Purpose::Files && bytes >= SAME_WIFI_MIN_BYTES {
        return Ok(());
    }
    let same = !p.our_tag.is_empty() && p.our_tag == p.their_tag;
    if same {
        return Err(Reason::SameNetwork);
    }
    let apart = !p.our_tag.is_empty() && !p.their_tag.is_empty();
    // mobile data costs money; screen and camera may well be used from far away, so files only
    let costly = p.internet && purpose == Purpose::Files;
    if p.bluetooth_only || apart || costly {
        Ok(())
    } else {
        Err(Reason::NotSupported)
    }
}

/// Per peer: failures so far and when the next try may start.
#[derive(Debug, Default, Clone)]
pub struct Backoff {
    failures: usize,
    until: Option<Instant>,
}

impl Backoff {
    pub fn ready(&self, now: Instant) -> bool {
        self.until.is_none_or(|u| now >= u)
    }

    /// After a failed try: the next waits 10 s, then 30 s, then 120 s.
    pub fn failed(&mut self, now: Instant) {
        self.until = Some(now + BACKOFF[self.failures.min(BACKOFF.len() - 1)]);
        self.failures += 1;
    }

    pub fn succeeded(&mut self) {
        *self = Self::default();
    }

    /// The next try uses the other host when the first choice failed.
    pub fn alternate(&self) -> bool {
        self.failures % 2 == 1
    }
}

/// "ip:port" strings for an offer.
pub fn addrs(ips: &[std::net::IpAddr], port: u16) -> Vec<String> {
    ips.iter()
        .map(|ip| SocketAddr::new(*ip, port).to_string())
        .collect()
}

// --- The node side: state, triggers and the Control exchange ---

use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

use iroh::TransportAddr;
use iroh::endpoint::Connection;
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

use crate::capabilities::LINK_UPGRADE;
use crate::node::{Node, Shared, paths_on, rx_by_path, send_control};
use crate::proto::{Control, UpgradeClose, UpgradeOffer, UpgradeRequest, UpgradeResult, control};

/// How long the host waits for the joiner's answer (it may be asking its user).
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the joiner waits for a path to the host after joining.
const PATH_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the session gets to find that path by itself before it is replaced by a new one.
const MOVE_AFTER: Duration = Duration::from_secs(3);
/// How often the idle watch looks.
const WATCH_EVERY: Duration = Duration::from_secs(5);

/// An upgrade's state with one peer, as the app can show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Asking, hosting or joining.
    Starting(Role),
    /// The direct network is up and part of the session.
    Up(Role),
}

#[derive(Default)]
struct PeerUp {
    backoff: Backoff,
    status: Option<Status>,
    /// The session (stable id) the status belongs to.
    conn: usize,
    /// Host: the joiner's answer. Joiner who asked: a failure from the host.
    answer: Option<oneshot::Sender<UpgradeResult>>,
    /// Joiner: what we asked for, shown when the offer comes.
    asked: (u64, i32),
}

/// Per-node upgrade state (in [`Node`]).
pub(crate) struct State {
    link: Mutex<Option<Arc<dyn DirectLink>>>,
    peers: Mutex<HashMap<EndpointId, PeerUp>>,
    idle: Mutex<Duration>,
    /// Tests: replace the session even though it already has a path to the host.
    always_move: std::sync::atomic::AtomicBool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            link: Mutex::new(None),
            peers: Mutex::default(),
            idle: Mutex::new(IDLE_CLOSE),
            always_move: Default::default(),
        }
    }
}

fn fail(reason: Reason, detail: impl Into<String>) -> UpgradeResult {
    UpgradeResult {
        ok: false,
        reason: reason as i32,
        detail: detail.into(),
    }
}

fn ok() -> UpgradeResult {
    UpgradeResult {
        ok: true,
        reason: Reason::Ok as i32,
        detail: String::new(),
    }
}

fn reason_of(r: &UpgradeResult) -> Reason {
    if r.ok {
        Reason::Ok
    } else {
        Reason::try_from(r.reason).unwrap_or(Reason::NotSupported)
    }
}

impl Node {
    /// Gives the core the app's radios (P5). Without them this device neither hosts nor joins,
    /// and answers upgrade requests with "not supported".
    pub fn set_direct_link(&self, link: Option<Arc<dyn DirectLink>>) {
        *self.up.link.lock().unwrap() = link;
    }

    /// Tests: a shorter idle close than [`IDLE_CLOSE`].
    #[doc(hidden)]
    pub fn set_direct_idle(&self, idle: Duration) {
        *self.up.idle.lock().unwrap() = idle;
    }

    /// Tests: see `State::always_move`.
    #[doc(hidden)]
    pub fn set_direct_always_move(&self) {
        self.up.always_move.store(true, Relaxed);
    }

    /// The session with `id` as it is now: joining may have replaced the one we started on.
    /// True if it did; the upgrade's state then belongs to the new one.
    fn current(&self, sh: &Arc<Shared>, conn: &Connection) -> (Arc<Shared>, Connection, bool) {
        let now = self
            .live_session(sh.id)
            .and_then(|c| self.shared(sh.id, &c).map(|s| (s, c)));
        let (sh, now) = now.unwrap_or_else(|| (sh.clone(), conn.clone()));
        let moved = now.stable_id() != conn.stable_id();
        if let Some(p) = self.up.peers.lock().unwrap().get_mut(&sh.id) {
            p.conn = now.stable_id();
        }
        (sh, now, moved)
    }

    /// The upgrade with `peer_id`, if one is starting or up.
    pub fn direct_link_status(&self, peer_id: &str) -> Option<Status> {
        let id = crate::identity::parse_device_id(peer_id).ok()?;
        self.up
            .peers
            .lock()
            .unwrap()
            .get(&id)
            .and_then(|p| p.status)
    }

    /// Asks for a direct Wi-Fi link with `peer_id` for `bytes` (files) or a screen or camera
    /// session, and waits until it is up or has failed. Transfers call this on their own;
    /// apps call it for screen control and camera.
    pub async fn request_direct_link(
        self: &Arc<Self>,
        peer_id: &str,
        purpose: Purpose,
        bytes: u64,
    ) -> Result<(), Reason> {
        let id = self.trusted(peer_id).map_err(|_| Reason::NotSupported)?;
        let conn = self.live_session(id).ok_or(Reason::NotSupported)?;
        self.upgrade(id, &conn, purpose, bytes).await
    }

    pub(crate) fn has_direct_link(&self) -> bool {
        self.up.link.lock().unwrap().is_some()
    }

    /// Starts an upgrade in the background when sending `files` would profit.
    pub(crate) fn maybe_upgrade(
        self: &Arc<Self>,
        id: EndpointId,
        conn: &Connection,
        files: &[(std::path::PathBuf, Option<String>)],
    ) {
        if !self.has_direct_link() {
            return;
        }
        let paths: Vec<std::path::PathBuf> = files.iter().map(|(p, _)| p.clone()).collect();
        let (node, conn) = (self.clone(), conn.clone());
        tokio::spawn(async move {
            let bytes = tokio::task::spawn_blocking(move || size_of(&paths))
                .await
                .unwrap_or(0);
            if bytes < MIN_BYTES {
                return;
            }
            match node.upgrade(id, &conn, Purpose::Files, bytes).await {
                Ok(()) => info!(peer = %id, "direct Wi-Fi link up"),
                Err(r) => debug!(peer = %id, "no direct link: {r:?}"),
            }
        });
    }

    /// What the session's paths look like for [`wanted`].
    fn paths(&self, id: EndpointId, conn: &Connection, sh: &Shared) -> Paths {
        let bridge = self.bridge_of(id);
        let mut usb = false;
        let mut ips = 0;
        let mut ble = 0;
        for p in conn.paths().iter() {
            let TransportAddr::Ip(a) = p.remote_addr() else {
                continue;
            };
            ips += 1;
            if let Some((label, shim)) = &bridge
                && *a == *shim
            {
                if label.starts_with("ble:") {
                    ble += 1;
                } else {
                    usb = true;
                }
            }
        }
        let our_tag =
            crate::node::network_tag(&sh.net_key, self.link.lock().unwrap().bssid.as_deref());
        Paths {
            usb,
            bluetooth_only: ips > 0 && ble == ips,
            internet: self.route_of(id, conn) == crate::node::Route::Internet,
            our_tag,
            their_tag: sh.peer.lock().unwrap().link.network_tag.clone(),
        }
    }

    /// Both sides for the election, from our link and the peer's last LinkInfo.
    fn sides(&self, sh: &Shared) -> (String, bool, bool, String, bool, bool) {
        let ours = self.os.lock().unwrap().0.clone();
        let l = self.link.lock().unwrap().clone();
        let p = sh.peer.lock().unwrap();
        (
            ours,
            l.can_host,
            l.can_join,
            p.platform.clone(),
            p.link.can_host,
            p.link.can_join,
        )
    }

    fn role(&self, sh: &Shared, alternate: bool) -> Option<Role> {
        let (op, oh, oj, tp, th, tj) = self.sides(sh);
        elect(
            &Who {
                id: self.endpoint.id(),
                platform: &op,
                can_host: oh,
                can_join: oj,
            },
            &Who {
                id: sh.id,
                platform: &tp,
                can_host: th,
                can_join: tj,
            },
            alternate,
        )
    }

    /// Marks an upgrade with `id` as starting on `conn`; Err if one is running or backing off.
    fn begin(&self, id: EndpointId, conn: &Connection, role: Role) -> Result<(), Reason> {
        let mut peers = self.up.peers.lock().unwrap();
        let p = peers.entry(id).or_default();
        if p.conn != conn.stable_id() {
            // a new session: an old upgrade's state belongs to the old one
            p.status = None;
            p.answer = None;
        }
        if p.status.is_some() {
            return Err(Reason::Busy);
        }
        if !p.backoff.ready(Instant::now()) {
            return Err(Reason::Busy);
        }
        p.status = Some(Status::Starting(role));
        p.conn = conn.stable_id();
        Ok(())
    }

    fn finish(&self, id: EndpointId, result: Result<Role, Reason>) {
        let mut peers = self.up.peers.lock().unwrap();
        let p = peers.entry(id).or_default();
        match result {
            Ok(role) => {
                p.backoff.succeeded();
                p.status = Some(Status::Up(role));
            }
            Err(_) => {
                p.backoff.failed(Instant::now());
                p.status = None;
            }
        }
        p.answer = None;
    }

    /// The whole upgrade from the side that wants it.
    async fn upgrade(
        self: &Arc<Self>,
        id: EndpointId,
        conn: &Connection,
        purpose: Purpose,
        bytes: u64,
    ) -> Result<(), Reason> {
        let link = self
            .up
            .link
            .lock()
            .unwrap()
            .clone()
            .ok_or(Reason::NotSupported)?;
        let sh = self.shared(id, conn).ok_or(Reason::NotSupported)?;
        if sh.control.is_none() || !sh.has(LINK_UPGRADE) {
            return Err(Reason::NotSupported);
        }
        if matches!(self.direct_link_status(&id.to_z32()), Some(Status::Up(_))) {
            return Ok(());
        }
        wanted(purpose, bytes, &self.paths(id, conn, &sh))?;
        let alternate = {
            let peers = self.up.peers.lock().unwrap();
            peers.get(&id).is_some_and(|p| p.backoff.alternate())
        };
        let role = self.role(&sh, alternate).ok_or(Reason::NotSupported)?;
        self.begin(id, conn, role)?;
        let r = match role {
            Role::Host => self.host(&link, &sh, conn, purpose, bytes).await,
            Role::Join => self.ask(&sh, purpose, bytes).await,
        };
        if r.is_err() {
            self.finish(id, r.map(|_| role));
        }
        r
    }

    /// Joiner: asks the host, then waits until our join finished (or the host said no).
    async fn ask(&self, sh: &Shared, purpose: Purpose, bytes: u64) -> Result<(), Reason> {
        let (tx, rx) = oneshot::channel();
        {
            let mut peers = self.up.peers.lock().unwrap();
            let p = peers.entry(sh.id).or_default();
            p.answer = Some(tx);
            p.asked = (bytes, purpose as i32);
        }
        let msg = Control {
            kind: Some(control::Kind::UpgradeRequest(UpgradeRequest {
                pending_bytes: bytes,
                purpose: purpose as i32,
            })),
        };
        send_control(sh, &msg)
            .await
            .map_err(|_| Reason::NotSupported)?;
        match tokio::time::timeout(ANSWER_TIMEOUT + PATH_TIMEOUT, rx).await {
            Ok(Ok(r)) if r.ok => Ok(()),
            Ok(Ok(r)) => Err(reason_of(&r)),
            _ => Err(Reason::JoinFailed),
        }
    }

    /// Host: starts the network, offers it and waits for the joiner's answer.
    async fn host(
        self: &Arc<Self>,
        link: &Arc<dyn DirectLink>,
        sh: &Arc<Shared>,
        conn: &Connection,
        purpose: Purpose,
        bytes: u64,
    ) -> Result<(), Reason> {
        let mut idle = *self.up.idle.lock().unwrap();
        if purpose == Purpose::Files && !self.paths(sh.id, conn, sh).bluetooth_only {
            idle = idle.min(IDLE_CLOSE_FILES);
        }
        let ssid = ssid(&self.endpoint.id(), &sh.id);
        let pass = passphrase();
        let platform = sh.peer.lock().unwrap().platform.clone();
        let hosted = match link.host(&ssid, &pass, &platform).await {
            Ok(h) => h,
            Err(e) => {
                warn!("direct link: hosting failed: {e:#}");
                let _ = send_control(sh, &result_msg(fail(Reason::HostFailed, ""))).await;
                return Err(Reason::HostFailed);
            }
        };
        // our new interface becomes a path candidate the peer can reach
        self.endpoint.network_change().await;
        let (tx, rx) = oneshot::channel();
        if let Some(p) = self.up.peers.lock().unwrap().get_mut(&sh.id) {
            p.answer = Some(tx);
        }
        let offer = UpgradeOffer {
            ssid,
            passphrase: pass,
            channel_mhz: hosted.channel_mhz,
            host_addrs: addrs(&hosted.ips, self.port()),
            idle_close_s: idle.as_secs() as u32,
            pending_bytes: bytes,
            purpose: purpose as i32,
        };
        let msg = Control {
            kind: Some(control::Kind::UpgradeOffer(offer)),
        };
        if send_control(sh, &msg).await.is_err() {
            link.stop_host();
            return Err(Reason::HostFailed);
        }
        let r = match tokio::time::timeout(ANSWER_TIMEOUT + PATH_TIMEOUT, rx).await {
            Ok(Ok(r)) => r,
            _ => fail(Reason::JoinFailed, "no answer"),
        };
        if !r.ok {
            link.stop_host();
            return Err(reason_of(&r));
        }
        let (sh, conn, moved) = self.current(sh, conn);
        self.finish(sh.id, Ok(Role::Host));
        self.watch(link.clone(), sh, conn, Role::Host, idle, moved);
        Ok(())
    }

    /// Control messages of link.upgrade/1 (from read_control).
    pub(crate) fn on_upgrade(self: &Arc<Self>, sh: &Arc<Shared>, kind: control::Kind) {
        let Some(conn) = self.live_session(sh.id) else {
            return;
        };
        if self
            .shared(sh.id, &conn)
            .is_none_or(|s| !Arc::ptr_eq(&s, sh))
        {
            return; // an old session's message
        }
        let node = self.clone();
        let sh = sh.clone();
        match kind {
            control::Kind::UpgradeRequest(req) => {
                tokio::spawn(async move { node.on_request(&sh, &conn, req).await });
            }
            control::Kind::UpgradeOffer(offer) => {
                tokio::spawn(async move { node.on_offer(&sh, &conn, offer).await });
            }
            control::Kind::UpgradeResult(r) => {
                let waiting = {
                    let mut peers = self.up.peers.lock().unwrap();
                    peers.get_mut(&sh.id).and_then(|p| p.answer.take())
                };
                match waiting {
                    Some(tx) => drop(tx.send(r)),
                    None => debug!("upgrade result nobody waits for: {r:?}"),
                }
            }
            control::Kind::UpgradeClose(_) => {
                let role = {
                    let mut peers = self.up.peers.lock().unwrap();
                    peers.get_mut(&sh.id).and_then(|p| p.status.take())
                };
                if let (Some(s), Some(link)) = (role, self.up.link.lock().unwrap().clone()) {
                    match s {
                        Status::Up(Role::Join) | Status::Starting(Role::Join) => link.leave(),
                        Status::Up(Role::Host) | Status::Starting(Role::Host) => link.stop_host(),
                    }
                    info!(peer = %sh.id, "direct Wi-Fi link closed by the peer");
                }
            }
            _ => {}
        }
    }

    /// The peer wants bandwidth and expects us to host.
    async fn on_request(
        self: &Arc<Self>,
        sh: &Arc<Shared>,
        conn: &Connection,
        req: UpgradeRequest,
    ) {
        let answer = |r: UpgradeResult| async move {
            let _ = send_control(sh, &result_msg(r)).await;
        };
        let Some(link) = self.up.link.lock().unwrap().clone() else {
            return answer(fail(Reason::NotSupported, "no direct link here")).await;
        };
        let alternate = {
            let peers = self.up.peers.lock().unwrap();
            peers.get(&sh.id).is_some_and(|p| p.backoff.alternate())
        };
        // the asker elected us host; accept whichever choice we see as long as we can host
        let ours = self
            .role(sh, alternate)
            .or_else(|| self.role(sh, !alternate));
        let can = self.link.lock().unwrap().can_host;
        if !can || ours.is_none() {
            return answer(fail(Reason::NotSupported, "can't host")).await;
        }
        // their backoff, not ours, decides when they ask; a running upgrade still blocks
        let busy = {
            let mut peers = self.up.peers.lock().unwrap();
            let p = peers.entry(sh.id).or_default();
            let busy = p.conn == conn.stable_id() && p.status.is_some();
            if !busy {
                p.status = Some(Status::Starting(Role::Host));
                p.conn = conn.stable_id();
            }
            busy
        };
        if busy {
            return answer(fail(Reason::Busy, "")).await;
        }
        let purpose = Purpose::try_from(req.purpose).unwrap_or(Purpose::Files);
        let r = self.host(&link, sh, conn, purpose, req.pending_bytes).await;
        if r.is_err() {
            let mut peers = self.up.peers.lock().unwrap();
            if let Some(p) = peers.get_mut(&sh.id) {
                p.status = None;
                p.answer = None;
            }
        }
    }

    /// The host offers its network: ask our user, join, check the path, answer.
    async fn on_offer(self: &Arc<Self>, sh: &Arc<Shared>, conn: &Connection, offer: UpgradeOffer) {
        let link = self.up.link.lock().unwrap().clone();
        let r = match &link {
            None => fail(Reason::NotSupported, "no direct link here"),
            Some(link) => self.join(link, sh, conn, &offer).await,
        };
        let ok = r.ok;
        let (sh, conn, moved) = self.current(sh, conn);
        let waiting = {
            let mut peers = self.up.peers.lock().unwrap();
            peers.entry(sh.id).or_default().answer.take()
        };
        // the state first, so whoever waits sees it up
        self.finish(
            sh.id,
            if ok {
                Ok(Role::Join)
            } else {
                Err(reason_of(&r))
            },
        );
        if let Some(tx) = waiting {
            let _ = tx.send(r.clone());
        }
        let sent = send_control(&sh, &result_msg(r)).await;
        if let (true, Some(link)) = (ok, link) {
            if sent.is_err() {
                link.leave();
                self.finish(sh.id, Err(Reason::JoinFailed));
                return;
            }
            let idle = *self.up.idle.lock().unwrap();
            self.watch(link, sh, conn, Role::Join, idle, moved);
        }
    }

    async fn join(
        self: &Arc<Self>,
        link: &Arc<dyn DirectLink>,
        sh: &Shared,
        conn: &Connection,
        offer: &UpgradeOffer,
    ) -> UpgradeResult {
        {
            let mut peers = self.up.peers.lock().unwrap();
            let p = peers.entry(sh.id).or_default();
            if p.conn == conn.stable_id() && matches!(p.status, Some(Status::Up(_))) {
                return fail(Reason::Busy, "");
            }
            p.status = Some(Status::Starting(Role::Join));
            p.conn = conn.stable_id();
        }
        let host: Vec<SocketAddr> = (offer.host_addrs.iter())
            .filter_map(|a| a.parse().ok())
            .collect();
        if host.is_empty() || offer.ssid != ssid(&self.endpoint.id(), &sh.id) {
            return fail(Reason::NotSupported, "bad offer");
        }
        let (bytes, purpose) = {
            let peers = self.up.peers.lock().unwrap();
            let asked = peers.get(&sh.id).map(|p| p.asked).unwrap_or_default();
            if asked.0 > 0 {
                asked
            } else {
                (offer.pending_bytes, offer.purpose)
            }
        };
        let purpose = Purpose::try_from(purpose).unwrap_or(Purpose::Files);
        let name = self.peer_name(sh.id);
        if !link
            .allow_join(&sh.id.to_z32(), &name, bytes, purpose)
            .await
        {
            return fail(Reason::UserDeclined, "");
        }
        if let Err(e) = link
            .join(&offer.ssid, &offer.passphrase, offer.channel_mhz)
            .await
        {
            return fail(Reason::JoinFailed, format!("{e:#}"));
        }
        let before = rx_by_path(conn);
        self.endpoint.network_change().await;
        // the session must carry on over the host's network; an answer to this shows it does
        let _ = self.send_link_update(sh).await;
        let force = self.up.always_move.load(Relaxed);
        // a send resumes on a new session, a screen or camera would end with the old one
        let movable = purpose == Purpose::Files && !self.screen_live();
        let started = Instant::now();
        let deadline = started + PATH_TIMEOUT;
        loop {
            // alive there: a new path (opened, so answered), or one that received since we joined
            let on = paths_on(conn, &host);
            if !force
                && on
                    .iter()
                    .any(|(p, rx)| before.get(p).is_none_or(|b| rx > b))
            {
                return ok();
            }
            if movable && (force || started.elapsed() >= MOVE_AFTER) {
                let back = || link.leave();
                return if self.move_session(conn, host, PATH_TIMEOUT, back).await {
                    ok()
                } else {
                    fail(Reason::JoinFailed, "no path to the host")
                };
            }
            if Instant::now() >= deadline || conn.close_reason().is_some() {
                link.leave();
                return fail(Reason::JoinFailed, "no path to the host");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// While the link is up: the host closes it after the idle time; either side cleans up
    /// when the session ends.
    fn watch(
        self: &Arc<Self>,
        link: Arc<dyn DirectLink>,
        sh: Arc<Shared>,
        conn: Connection,
        role: Role,
        idle: Duration,
        moved: bool,
    ) {
        let node = Arc::downgrade(self);
        tokio::spawn(async move {
            let stream = |c: &Connection| {
                let s = c.stats();
                s.frame_tx.stream + s.frame_rx.stream
            };
            let mut last = stream(&conn);
            let mut quiet_since = Instant::now();
            loop {
                tokio::time::sleep((idle / 4).clamp(Duration::from_millis(50), WATCH_EVERY)).await;
                let Some(n) = node.upgrade() else {
                    return match role {
                        Role::Host => link.stop_host(),
                        Role::Join => link.leave(),
                    };
                };
                let still = {
                    let peers = n.up.peers.lock().unwrap();
                    peers.get(&sh.id).is_some_and(|p| {
                        p.conn == conn.stable_id() && p.status == Some(Status::Up(role))
                    })
                };
                if !still {
                    return; // closed by the peer (on_upgrade cleaned up)
                }
                if conn.close_reason().is_some() {
                    n.end(&link, sh.id, role);
                    return;
                }
                let busy = n.transfer_live();
                if role == Role::Join {
                    if busy {
                        // the host may not know of it yet: any message keeps the network up
                        let _ = n.send_link_update(&sh).await;
                    }
                    continue;
                }
                let now = stream(&conn);
                if busy || now != last {
                    last = now;
                    quiet_since = Instant::now();
                    continue;
                }
                if quiet_since.elapsed() >= idle {
                    if moved {
                        // the session lives on this network only: end it, so both dial afresh
                        conn.close(crate::node::ERR_IDLE.into(), b"direct link idle");
                        tokio::time::sleep(Duration::from_millis(300)).await; // let it out
                    } else {
                        let msg = Control {
                            kind: Some(control::Kind::UpgradeClose(UpgradeClose {})),
                        };
                        let _ = send_control(&sh, &msg).await;
                    }
                    n.end(&link, sh.id, role);
                    info!(peer = %sh.id, "direct Wi-Fi link closed after {idle:?} idle");
                    return;
                }
            }
        });
    }

    fn end(&self, link: &Arc<dyn DirectLink>, id: EndpointId, role: Role) {
        if let Some(p) = self.up.peers.lock().unwrap().get_mut(&id) {
            p.status = None;
        }
        match role {
            Role::Host => link.stop_host(),
            Role::Join => link.leave(),
        }
    }
}

/// Bytes under `paths` (files, and folders walked), counting at most 100 000 entries.
fn size_of(paths: &[std::path::PathBuf]) -> u64 {
    let mut total = 0u64;
    let mut left = 100_000usize;
    // The paths themselves may be links (Android sends `/proc/self/fd/N`); links inside folders
    // are never followed.
    let mut stack: Vec<(std::path::PathBuf, bool)> =
        paths.iter().map(|p| (p.clone(), true)).collect();
    while let Some((p, given)) = stack.pop() {
        if left == 0 {
            break;
        }
        left -= 1;
        let m = if given {
            std::fs::metadata(&p)
        } else {
            std::fs::symlink_metadata(&p)
        };
        let Ok(m) = m else {
            continue;
        };
        if m.is_file() {
            total = total.saturating_add(m.len());
        } else if m.is_dir()
            && let Ok(rd) = std::fs::read_dir(&p)
        {
            stack.extend(rd.flatten().map(|e| (e.path(), false)));
        }
    }
    total
}

fn result_msg(r: UpgradeResult) -> Control {
    Control {
        kind: Some(control::Kind::UpgradeResult(r)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> EndpointId {
        iroh::SecretKey::from_bytes(&[n; 32]).public()
    }

    fn who(n: u8, platform: &str) -> Who<'_> {
        Who {
            id: id(n),
            platform,
            can_host: !apple(platform),
            can_join: true,
        }
    }

    /// The spec's table, both directions.
    #[test]
    fn election_follows_the_table() {
        fn host(a: &Who<'static>, b: &Who<'static>) -> Option<&'static str> {
            let (x, y) = (elect(a, b, false), elect(b, a, false));
            match (x, y) {
                (Some(Role::Host), Some(Role::Join)) => Some(a.platform),
                (Some(Role::Join), Some(Role::Host)) => Some(b.platform),
                (None, None) => None,
                other => panic!("sides disagree: {other:?}"),
            }
        }
        let cases = [
            ("android", "macos", Some("android")),
            ("android", "ios", Some("android")),
            ("android", "windows", Some("android")),
            ("android", "linux", Some("android")),
            ("macos", "windows", Some("windows")),
            ("macos", "linux", Some("linux")),
            ("ios", "windows", Some("windows")),
            ("ipados", "linux", Some("linux")),
            ("windows", "linux", Some("windows")),
            ("macos", "ios", None),
            ("ios", "ipados", None),
            ("macos", "macos", None),
        ];
        for (a, b, want) in cases {
            assert_eq!(host(&who(1, a), &who(2, b)), want, "{a} with {b}");
        }
        // same platform: exactly one hosts, the same one seen from both sides
        for p in ["android", "windows", "linux"] {
            let (a, b) = (who(1, p), who(2, p));
            assert!(host(&a, &b).is_some());
            assert_ne!(elect(&a, &b, false), elect(&b, &a, false));
        }
    }

    #[test]
    fn election_respects_what_each_side_can_do() {
        let mut phone = who(1, "android");
        let win = who(2, "windows");
        // the phone can't host right now (say hotspot off by policy): Windows hosts instead
        phone.can_host = false;
        assert_eq!(elect(&phone, &win, false), Some(Role::Join));
        assert_eq!(elect(&win, &phone, false), Some(Role::Host));
        // a Mac that can't join (no Wi-Fi): nothing to do
        let mut mac = who(3, "macos");
        mac.can_join = false;
        assert_eq!(elect(&mac, &who(4, "android"), false), None);
        // retry after a failure: the other host when there is one
        let (a, w) = (who(1, "android"), who(2, "windows"));
        assert_eq!(elect(&a, &w, false), Some(Role::Host));
        assert_eq!(elect(&a, &w, true), Some(Role::Join));
        assert_eq!(elect(&w, &a, true), Some(Role::Host));
        // with a Mac there is no other host: the retry asks the same one again
        let m = who(3, "macos");
        assert_eq!(elect(&a, &m, true), Some(Role::Host));
    }

    #[test]
    fn credentials() {
        let (a, b) = (id(1), id(2));
        let s = ssid(&a, &b);
        assert_eq!(s, ssid(&b, &a), "same on both sides");
        assert!(s.starts_with("DIRECT-Fy-") && s.len() == "DIRECT-Fy-".len() + 6);
        assert_ne!(s, ssid(&a, &id(3)), "differs per pairing");
        let p = passphrase();
        assert_eq!(p.len(), 32);
        assert!(p.bytes().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(p, passphrase(), "fresh each time");
    }

    #[test]
    fn trigger_rules() {
        let ble = Paths {
            bluetooth_only: true,
            ..Default::default()
        };
        assert_eq!(wanted(Purpose::Files, MIN_BYTES, &ble), Ok(()));
        assert!(
            wanted(Purpose::Files, MIN_BYTES - 1, &ble).is_err(),
            "small file"
        );
        assert_eq!(wanted(Purpose::Screen, 0, &ble), Ok(()), "screen always");
        let usb = Paths {
            usb: true,
            ..ble.clone()
        };
        assert!(
            wanted(Purpose::Files, 1 << 30, &usb).is_err(),
            "a cable wins"
        );
        let apart = Paths {
            our_tag: vec![1],
            their_tag: vec![2],
            ..Default::default()
        };
        assert_eq!(wanted(Purpose::Files, 1 << 30, &apart), Ok(()));
        let same = Paths {
            our_tag: vec![1],
            their_tag: vec![1],
            bluetooth_only: true,
            ..Default::default()
        };
        assert_eq!(
            wanted(Purpose::Files, SAME_WIFI_MIN_BYTES - 1, &same),
            Err(Reason::SameNetwork)
        );
        assert_eq!(wanted(Purpose::Screen, 0, &same), Err(Reason::SameNetwork));
        // Android never sends a tag, so this is also what a phone on the same Wi-Fi looks like
        let lan = Paths::default();
        assert!(wanted(Purpose::Files, SAME_WIFI_MIN_BYTES - 1, &lan).is_err());
        assert!(wanted(Purpose::Screen, 0, &lan).is_err());
        let far = Paths {
            internet: true,
            ..Default::default()
        };
        assert_eq!(wanted(Purpose::Files, MIN_BYTES, &far), Ok(()));
        assert!(wanted(Purpose::Files, MIN_BYTES - 1, &far).is_err());
        assert!(wanted(Purpose::Screen, 0, &far).is_err());
        // huge files skip the router
        assert_eq!(wanted(Purpose::Files, SAME_WIFI_MIN_BYTES, &same), Ok(()));
        assert_eq!(wanted(Purpose::Files, SAME_WIFI_MIN_BYTES, &lan), Ok(()));
    }

    #[cfg(unix)]
    #[test]
    fn size_of_follows_only_the_given_paths() {
        let d = tempfile::tempdir().unwrap();
        let big = d.path().join("big");
        std::fs::write(&big, [0u8; 1000]).unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&big, &link).unwrap();
        assert_eq!(size_of(&[link]), 1000);
        assert_eq!(size_of(&[d.path().to_path_buf()]), 1000);
    }

    #[test]
    fn backoff_steps() {
        let t = Instant::now();
        let mut b = Backoff::default();
        assert!(b.ready(t) && !b.alternate());
        b.failed(t);
        assert!(!b.ready(t + Duration::from_secs(9)) && b.ready(t + Duration::from_secs(10)));
        assert!(b.alternate());
        b.failed(t);
        assert!(!b.ready(t + Duration::from_secs(29)) && b.ready(t + Duration::from_secs(30)));
        b.failed(t);
        b.failed(t);
        assert!(!b.ready(t + Duration::from_secs(119)) && b.ready(t + Duration::from_secs(120)));
        b.succeeded();
        assert!(b.ready(t));
    }
}
