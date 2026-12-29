//! USB link: the same QUIC session, carried over an `adb forward` TCP tunnel.
//!
//! adb tunnels TCP only, so each side runs a small shim: QUIC datagrams from the local
//! endpoint are length-framed into the TCP stream and replayed as UDP on the far side.
//! iroh just sees one more UDP path (a 127.0.0.1 address), so encryption, pairing and
//! channels are identical to Wi-Fi.
//!
//! Phone: [`Node::usb_serve`] listens on 127.0.0.1:[`USB_PORT`]. Mac: [`Node::usb_watch`]
//! polls `adb devices`, runs `adb forward tcp:0 tcp:USB_PORT` and attaches.
//!
//! Bridge protocol (TCP or any byte stream, both directions, version 2, P3):
//! - hello: `b"FRY2"` + the sender's 32-byte endpoint key + 16-byte random nonce + unix
//!   seconds (u64 big-endian) + Ed25519 signature (64) by that key over
//!   `ferry-bridge-v2 || key || nonce || time`; 124 bytes. Both sides send at once and read
//!   the peer's within 5 s. adb forward accepts the TCP connect even when nothing listens on
//!   the phone, so EOF/timeout here means "Ferry app not running".
//! - then frames: `u16 big-endian length (1..=65507)` + one UDP datagram.
//!
//! The receiver accepts a hello only with a valid signature, a time within 120 s of its own
//! clock and a nonce it hasn't seen; otherwise it closes the bridge. So nobody can claim a
//! paired device's key to take over (cut) its bridge, or replay an old hello. Over Bluetooth
//! the key must also be in the trust store. Over USB an unknown key is let in (pairing over
//! USB starts before either side trusts the other), up to [`MAX_UNTRUSTED_BRIDGES`]; such a
//! bridge carries only what any stranger's packets could: TLS still authenticates the peer
//! and the trust store still decides access.
//!
//! v1 (`FRY1` + key, unsigned) is refused with a message asking to update the other device.
//!
//! Caps (S4, T21): [`MAX_BRIDGES`] overall, one per device (a new one replaces the old), one
//! per adb serial, [`MAX_PENDING_HELLOS`] hellos in progress at once.
//!
//! Each bridge owns a UDP shim socket on 127.0.0.1:0. Datagrams our endpoint sends to it
//! go into the TCP stream; frames from TCP are sent from it to our endpoint. The shim
//! address is registered as an address of the remote device in the node's USB lookup
//! while the bridge lives, and removed when it dies.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use iroh::EndpointId;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tokio::time::timeout;
use tracing::{debug, info, warn};

use crate::node::{Node, addr_of};

/// TCP port the phone app listens on (loopback only, reachable through adb forward).
pub const USB_PORT: u16 = 47100;

const MAGIC: &[u8; 4] = b"FRY2";
const MAGIC_V1: &[u8; 4] = b"FRY1";
const SIGNED_PREFIX: &[u8] = b"ferry-bridge-v2";
pub(crate) const HELLO_LEN: usize = 4 + 32 + 16 + 8 + 64;
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest clock difference a bridge hello may show (either way).
pub const MAX_CLOCK_SKEW_S: u64 = 120;
/// Largest IPv4 UDP payload.
pub(crate) const MAX_DATAGRAM: usize = 65_507;
/// One TCP write carries up to this many bytes of queued datagrams.
const BATCH: usize = 64 << 10;
/// A local app on the phone can open bridges too; cap what it can make us allocate.
pub const MAX_BRIDGES: usize = 8;
/// Bridges to keys not in the trust store (USB only; see the module docs).
pub const MAX_UNTRUSTED_BRIDGES: usize = 2;
/// Hellos being read at once; more connections are closed unread.
pub const MAX_PENDING_HELLOS: usize = 4;
/// Bytes of datagrams a Bluetooth bridge holds for the radio before dropping new ones (P4.3).
/// About 0.3 s at the ~200 KiB/s an L2CAP channel manages: enough to keep it busy, small
/// enough that an event never waits seconds behind file data.
pub const BLE_QUEUE_CAP: usize = 64 << 10;

/// One phone currently attached over USB.
#[derive(Debug, Clone)]
pub struct UsbLink {
    pub serial: String,  // adb serial
    pub peer_id: String, // the phone's device id (learned from the bridge hello)
}

#[derive(Default)]
#[cfg_attr(target_os = "android", allow(dead_code))] // adb fields: Mac side only
pub(crate) struct UsbState {
    bridges: HashMap<EndpointId, Bridge>,
    /// usb_serve / usb_watch loops, aborted on shutdown.
    pub(crate) tasks: Vec<AbortHandle>,
    /// usb_watch is running, with this explicit adb binary (reused by usb_push_ticket).
    pub(crate) watching: bool,
    pub(crate) adb: Option<PathBuf>,
    /// Wakes the watcher early (e.g. after we launched the app on the phone).
    pub(crate) kick: Arc<Notify>,
    /// Nonces of hellos accepted in the last 2 × [`MAX_CLOCK_SKEW_S`] (replay check).
    seen_nonces: HashMap<[u8; 16], std::time::Instant>,
    pending_hellos: usize,
}

impl UsbState {
    fn is_shim(&self, a: SocketAddr) -> bool {
        self.bridges.values().any(|b| b.shim == a)
    }
}

struct Bridge {
    serial: String,
    shim: SocketAddr,
    task: AbortHandle,
    #[cfg_attr(not(test), allow(dead_code))] // read by tests; the task logs its own copy
    bytes: Arc<AtomicU64>, // both directions
}

impl Node {
    /// Phone side: accept USB bridges on 127.0.0.1:`port` (returns once listening).
    pub async fn usb_serve(self: &Arc<Self>, port: u16) -> Result<()> {
        // loopback only: adb forward delivers here; never expose the bridge to the LAN
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .with_context(|| format!("USB listener on 127.0.0.1:{port}"))?;
        let n = self.clone();
        let task = tokio::spawn(async move {
            loop {
                let (tcp, from) = match listener.accept().await {
                    Ok(c) => c,
                    Err(e) => {
                        warn!("USB accept: {e}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                };
                let n = n.clone();
                tokio::spawn(async move {
                    let _ = tcp.set_nodelay(true);
                    if let Err(e) = n.start_bridge(tcp, String::new()).await {
                        debug!(%from, "USB bridge refused: {e:#}");
                    }
                });
            }
        });
        self.usb.lock().unwrap().tasks.push(task.abort_handle());
        info!(port, "USB bridge listening");
        Ok(())
    }

    /// Mac side: attach a bridge to an already-forwarded TCP port; returns the phone's id.
    pub async fn usb_attach(self: &Arc<Self>, tcp_port: u16, serial: String) -> Result<String> {
        let tcp = timeout(
            HELLO_TIMEOUT,
            TcpStream::connect((Ipv4Addr::LOCALHOST, tcp_port)),
        )
        .await
        .context("USB bridge connect timed out")?
        .with_context(|| format!("connect to 127.0.0.1:{tcp_port}"))?;
        tcp.set_nodelay(true)?;
        Ok(self.start_bridge(tcp, serial).await?.to_z32())
    }

    /// Bridge over any reliable byte stream the app owns, e.g. a Bluetooth L2CAP channel
    /// (`label` like "ble:<address>"). Same hello and framing as USB; returns the peer's id.
    /// A Bluetooth bridge never replaces a live USB one (far faster).
    pub async fn attach_stream<S>(self: &Arc<Self>, stream: S, label: String) -> Result<String>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        Ok(self.start_bridge(stream, label).await?.to_z32())
    }

    /// Mac side: background task that attaches/detaches phones as they are plugged in.
    /// `adb` = explicit adb binary, else found on PATH / ANDROID_HOME / Homebrew.
    pub fn usb_watch(self: &Arc<Self>, adb: Option<PathBuf>) -> Result<()> {
        #[cfg(not(target_os = "android"))]
        return crate::adb::watch(self, adb);
        #[cfg(target_os = "android")]
        {
            let _ = adb;
            anyhow::bail!("USB watching runs on the Mac (adb); the phone uses usb_serve")
        }
    }

    /// Phones attached right now.
    pub fn usb_links(&self) -> Vec<UsbLink> {
        let usb = self.usb.lock().unwrap();
        usb.bridges
            .iter()
            .map(|(id, b)| UsbLink {
                serial: b.serial.clone(),
                peer_id: id.to_z32(),
            })
            .collect()
    }

    /// Mac side: show a fresh pairing ticket on the USB phone (`serial`, or the only one)
    /// by opening the app's `ferry://pair` deep link via adb. No QR scan needed.
    pub async fn usb_push_ticket(&self, serial: Option<String>) -> Result<()> {
        #[cfg(not(target_os = "android"))]
        return crate::adb::push_ticket(self, serial).await;
        #[cfg(target_os = "android")]
        {
            let _ = serial;
            anyhow::bail!("pushing a ticket over USB runs on the Mac (adb)")
        }
    }

    /// The live shim address leading to `id`, if a bridge to it is up.
    pub(crate) fn usb_addr(&self, id: EndpointId) -> Option<SocketAddr> {
        self.usb.lock().unwrap().bridges.get(&id).map(|b| b.shim)
    }

    /// The live bridge to `id`: its label (`ble:...` for Bluetooth) and shim address.
    pub(crate) fn bridge_of(&self, id: EndpointId) -> Option<(String, SocketAddr)> {
        let usb = self.usb.lock().unwrap();
        usb.bridges.get(&id).map(|b| (b.serial.clone(), b.shim))
    }

    pub(crate) fn is_usb_addr(&self, a: SocketAddr) -> bool {
        self.usb.lock().unwrap().is_shim(a)
    }

    /// Drops the bridge attached under `serial` (device unplugged or went offline).
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) fn usb_detach(&self, serial: &str) {
        let mut usb = self.usb.lock().unwrap();
        usb.bridges.retain(|id, b| {
            let keep = b.serial != serial;
            if !keep {
                b.task.abort();
                self.usb_lookup.remove_endpoint_info(*id);
            }
            keep
        });
    }

    pub(crate) fn usb_shutdown(&self) {
        let mut usb = self.usb.lock().unwrap();
        for t in usb.tasks.drain(..) {
            t.abort();
        }
        for (id, b) in usb.bridges.drain() {
            b.task.abort();
            self.usb_lookup.remove_endpoint_info(id);
        }
    }

    async fn start_bridge<S>(self: &Arc<Self>, stream: S, serial: String) -> Result<EndpointId>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let mut stream = Box::pin(stream);
        let peer = {
            let _pending = PendingHello::take(self)?;
            let (peer, nonce) = hello(&mut stream, self.endpoint.secret_key()).await?;
            self.check_bridge_hello(peer, nonce, &serial)?;
            peer
        };
        let trusted: std::collections::HashSet<EndpointId> = (self.peers().iter())
            .filter_map(|p| crate::identity::parse_device_id(&p.id).ok())
            .collect();
        let port = self.port();
        ensure!(port != 0, "endpoint has no IPv4 socket");
        let endpoint = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let shim = udp.local_addr()?;
        let bytes = Arc::new(AtomicU64::new(0));

        let mut usb = self.usb.lock().unwrap();
        ensure!(
            usb.bridges.len() < MAX_BRIDGES || usb.bridges.contains_key(&peer),
            "too many USB bridges"
        );
        let replaced = |id: &EndpointId, b: &Bridge| {
            *id == peer || (!serial.is_empty() && !serial.starts_with("ble:") && b.serial == serial)
        };
        let untrusted = (usb.bridges.iter())
            .filter(|(id, b)| !trusted.contains(*id) && !replaced(id, b))
            .count();
        ensure!(
            trusted.contains(&peer) || untrusted < MAX_UNTRUSTED_BRIDGES,
            "too many bridges to unpaired devices"
        );
        if serial.starts_with("ble:")
            && let Some(b) = usb.bridges.get(&peer)
            && !b.serial.starts_with("ble:")
        {
            bail!("{} already has a USB bridge", peer.fmt_short());
        }
        let (n, b) = (self.clone(), bytes.clone());
        let slow = serial.starts_with("ble:");
        // spawned under the lock, so its cleanup can't run before the insert below
        let task = tokio::spawn(async move {
            let (r, w) = tokio::io::split(stream);
            let res = if slow {
                // Bluetooth (P4.3): a small queue with drop-tail, so QUIC sees loss instead of
                // seconds of buffer, and events (higher stream priority) overtake file data.
                tokio::select! {
                    r = tcp_to_udp(r, &udp, endpoint, &b) => r,
                    r = udp_to_stream_capped(&udp, endpoint, w, &b, BLE_QUEUE_CAP, None) => r,
                }
            } else {
                tokio::select! {
                    r = tcp_to_udp(r, &udp, endpoint, &b) => r,
                    r = udp_to_tcp(&udp, endpoint, w, &b) => r,
                }
            };
            n.bridge_closed(peer, shim, res, b.load(Ordering::Relaxed));
        });
        // one bridge per adb serial: a reinstalled app (new key) replaces the old bridge
        if !serial.is_empty() && !serial.starts_with("ble:") {
            usb.bridges.retain(|id, b| {
                let keep = *id == peer || b.serial != serial;
                if !keep {
                    b.task.abort();
                    self.usb_lookup.remove_endpoint_info(*id);
                }
                keep
            });
        }
        let old = usb.bridges.insert(
            peer,
            Bridge {
                serial: serial.clone(),
                shim,
                task: task.abort_handle(),
                bytes,
            },
        );
        if let Some(old) = old {
            old.task.abort();
        }
        self.usb_lookup.set_endpoint_info(addr_of(peer, &[shim]));
        info!(peer = %peer.fmt_short(), serial, %shim, "USB bridge up");
        Ok(peer)
    }

    fn bridge_closed(&self, peer: EndpointId, shim: SocketAddr, res: Result<()>, bytes: u64) {
        let mut usb = self.usb.lock().unwrap();
        // a newer bridge for the same peer may have replaced this one
        if usb.bridges.get(&peer).is_some_and(|b| b.shim == shim) {
            usb.bridges.remove(&peer);
            self.usb_lookup.remove_endpoint_info(peer);
        }
        usb.kick.notify_one(); // let the Mac's watcher reattach now rather than at its next check
        let mib = bytes as f64 / (1 << 20) as f64;
        match res {
            Ok(()) => info!(peer = %peer.fmt_short(), "USB bridge closed after {mib:.1} MiB"),
            Err(e) => {
                info!(peer = %peer.fmt_short(), "USB bridge failed after {mib:.1} MiB: {e:#}")
            }
        }
    }

    #[cfg(test)]
    fn usb_bytes(&self, id: EndpointId) -> u64 {
        let usb = self.usb.lock().unwrap();
        usb.bridges[&id].bytes.load(Ordering::Relaxed)
    }
}

/// Sends our signed hello and reads the peer's: (their key, their nonce), signature and
/// clock already checked. The node still checks the nonce and the trust store.
async fn hello<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
    ours: &iroh::SecretKey,
) -> Result<(EndpointId, [u8; 16])> {
    let out = hello_bytes(ours, unix_now(), rand::random());
    let mut got = [0u8; HELLO_LEN];
    timeout(HELLO_TIMEOUT, async {
        s.write_all(&out).await?;
        s.read_exact(&mut got[..4]).await?;
        if &got[..4] == MAGIC_V1 {
            return Ok(4); // v1 is shorter; refuse it below without waiting for more
        }
        s.read_exact(&mut got[4..]).await?;
        Ok::<_, std::io::Error>(HELLO_LEN)
    })
    .await
    .context("no USB bridge hello within 5 s (is the Ferry app running on the phone?)")?
    .context("no USB bridge hello (is the Ferry app running on the phone?)")?;
    parse_hello(&got, ours.public(), unix_now())
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn signed_part(key: &[u8; 32], nonce: &[u8; 16], time: u64) -> Vec<u8> {
    let mut m = Vec::with_capacity(SIGNED_PREFIX.len() + 56);
    m.extend_from_slice(SIGNED_PREFIX);
    m.extend_from_slice(key);
    m.extend_from_slice(nonce);
    m.extend_from_slice(&time.to_be_bytes());
    m
}

/// Our bridge hello (v2): `FRY2` + key + nonce + time + signature.
pub(crate) fn hello_bytes(ours: &iroh::SecretKey, time: u64, nonce: [u8; 16]) -> [u8; HELLO_LEN] {
    let key = *ours.public().as_bytes();
    let sig = ours.sign(&signed_part(&key, &nonce, time));
    let mut out = [0u8; HELLO_LEN];
    out[..4].copy_from_slice(MAGIC);
    out[4..36].copy_from_slice(&key);
    out[36..52].copy_from_slice(&nonce);
    out[52..60].copy_from_slice(&time.to_be_bytes());
    out[60..].copy_from_slice(&sig.to_bytes());
    out
}

/// Checks magic, key, clock and signature (not the nonce or trust: see [`Node`]).
/// Errors name the reason; they go to the log, never to the other side.
pub fn parse_hello(b: &[u8], ours: EndpointId, now: u64) -> Result<(EndpointId, [u8; 16])> {
    ensure!(b.len() >= 4, "not a Ferry USB bridge");
    if &b[..4] == MAGIC_V1 {
        bail!("the other device runs an older Ferry (bridge v1): update it");
    }
    ensure!(
        &b[..4] == MAGIC && b.len() == HELLO_LEN,
        "not a Ferry USB bridge"
    );
    let key: [u8; 32] = b[4..36].try_into().unwrap();
    let nonce: [u8; 16] = b[36..52].try_into().unwrap();
    let time = u64::from_be_bytes(b[52..60].try_into().unwrap());
    let sig = iroh::Signature::from_bytes(b[60..].try_into().unwrap());
    let id = EndpointId::from_bytes(&key).context("bad device id in USB bridge hello")?;
    ensure!(id != ours, "USB bridge loops back to this device");
    ensure!(
        now.abs_diff(time) <= MAX_CLOCK_SKEW_S,
        "bridge hello time is {}s off (clocks differ, or a replayed hello)",
        now as i128 - time as i128
    );
    id.verify(&signed_part(&key, &nonce, time), &sig)
        .map_err(|_| anyhow::anyhow!("bad signature in USB bridge hello"))?;
    Ok((id, nonce))
}

/// One hello being read; released on drop.
struct PendingHello<'a>(&'a Node);

impl<'a> PendingHello<'a> {
    fn take(node: &'a Node) -> Result<Self> {
        let mut usb = node.usb.lock().unwrap();
        ensure!(
            usb.pending_hellos < MAX_PENDING_HELLOS,
            "too many bridge hellos in progress"
        );
        usb.pending_hellos += 1;
        Ok(Self(node))
    }
}

impl Drop for PendingHello<'_> {
    fn drop(&mut self) {
        self.0.usb.lock().unwrap().pending_hellos -= 1;
    }
}

impl Node {
    /// Replay and trust checks on a hello whose signature and clock are good.
    fn check_bridge_hello(&self, peer: EndpointId, nonce: [u8; 16], label: &str) -> Result<()> {
        if label.starts_with("ble:") {
            ensure!(
                self.is_trusted(peer),
                "Bluetooth bridge from a device that isn't paired"
            );
        }
        let mut usb = self.usb.lock().unwrap();
        let keep = Duration::from_secs(2 * MAX_CLOCK_SKEW_S + 1);
        usb.seen_nonces.retain(|_, at| at.elapsed() < keep);
        ensure!(
            usb.seen_nonces.len() < 4096,
            "too many bridge hellos lately"
        );
        ensure!(
            usb.seen_nonces
                .insert(nonce, std::time::Instant::now())
                .is_none(),
            "replayed bridge hello"
        );
        Ok(())
    }
}

/// Next frame into `buf`; `None` on clean EOF between frames.
pub(crate) async fn read_frame<R: AsyncRead + Unpin>(
    r: &mut R,
    buf: &mut [u8],
) -> Result<Option<usize>> {
    let n = match r.read_u16().await {
        Ok(n) => n as usize,
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!((1..=MAX_DATAGRAM).contains(&n), "bad USB frame length {n}");
    r.read_exact(&mut buf[..n])
        .await
        .context("truncated USB frame")?;
    Ok(Some(n))
}

async fn tcp_to_udp<R: AsyncRead + Unpin>(
    r: R,
    udp: &UdpSocket,
    endpoint: SocketAddr,
    bytes: &AtomicU64,
) -> Result<()> {
    let mut r = BufReader::with_capacity(4 * BATCH, r);
    let mut buf = vec![0u8; MAX_DATAGRAM];
    while let Some(n) = read_frame(&mut r, &mut buf).await? {
        // UDP semantics: a failed send (e.g. ENOBUFS) drops the datagram, QUIC resends
        if let Err(e) = udp.send_to(&buf[..n], endpoint).await {
            debug!("USB shim send: {e}");
        }
        bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    Ok(())
}

async fn udp_to_tcp<W: AsyncWrite + Unpin>(
    udp: &UdpSocket,
    endpoint: SocketAddr,
    mut w: W,
    bytes: &AtomicU64,
) -> Result<()> {
    let mut buf = vec![0u8; BATCH + 2 + 65_535];
    loop {
        udp.readable().await?;
        // drain everything queued into one TCP write
        let mut len = 0;
        while len < BATCH {
            match udp.try_recv_from(&mut buf[len + 2..]) {
                // only our own endpoint may inject into the tunnel
                Ok((n, from)) if from == endpoint && (1..=MAX_DATAGRAM).contains(&n) => {
                    buf[len..len + 2].copy_from_slice(&(n as u16).to_be_bytes());
                    len += 2 + n;
                }
                Ok((_, from)) => debug!(%from, "USB shim: dropped datagram"),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        if len > 0 {
            w.write_all(&buf[..len]).await?;
            bytes.fetch_add(len as u64, Ordering::Relaxed);
        }
    }
}

/// [`udp_to_tcp`] for slow links: datagrams wait in a queue of at most `cap` bytes while the
/// stream is busy; a datagram that doesn't fit is dropped (QUIC treats it as loss and slows
/// down). `dropped` counts them, for tests and measurements.
async fn udp_to_stream_capped<W: AsyncWrite + Unpin>(
    udp: &UdpSocket,
    endpoint: SocketAddr,
    mut w: W,
    bytes: &AtomicU64,
    cap: usize,
    dropped: Option<&AtomicU64>,
) -> Result<()> {
    let mut queue: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    let mut queued = 0usize;
    let mut buf = vec![0u8; 65_535];
    let mut out = Vec::with_capacity(BATCH + 2 + MAX_DATAGRAM);
    loop {
        // Take what's waiting and write it as one batch; while the write blocks, keep reading,
        // so this queue (not the kernel's socket buffer) decides what is dropped.
        out.clear();
        while let Some(d) = queue.front() {
            if !out.is_empty() && out.len() + 2 + d.len() > BATCH {
                break;
            }
            let d = queue.pop_front().expect("front");
            queued -= d.len();
            out.extend_from_slice(&(d.len() as u16).to_be_bytes());
            out.extend_from_slice(&d);
        }
        let idle = out.is_empty();
        let write = async {
            if idle {
                std::future::pending::<std::io::Result<()>>().await
            } else {
                w.write_all(&out).await
            }
        };
        tokio::pin!(write);
        loop {
            tokio::select! {
                r = &mut write => {
                    r?;
                    bytes.fetch_add(out.len() as u64, Ordering::Relaxed);
                    break;
                }
                r = udp.recv_from(&mut buf) => {
                    let (n, from) = r?;
                    if from != endpoint || !(1..=MAX_DATAGRAM).contains(&n) {
                        debug!(%from, "bridge shim: dropped datagram");
                        continue;
                    }
                    if queued + n > cap {
                        if let Some(d) = dropped {
                            d.fetch_add(1, Ordering::Relaxed);
                        }
                        continue;
                    }
                    queued += n;
                    queue.push_back(buf[..n].to_vec());
                    if idle {
                        break; // nothing being written: start a write with it
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::{ConfirmFn, NodeConfig};
    use crate::pairing::Ticket;

    fn key() -> iroh::SecretKey {
        iroh::SecretKey::from_bytes(&rand::random())
    }

    #[tokio::test]
    async fn hello_exchange_and_rejects() {
        let (a, b) = (key(), key());
        let (mut x, mut y) = tokio::io::duplex(1024);
        let (ra, rb) = tokio::join!(hello(&mut x, &a), hello(&mut y, &b));
        assert_eq!((ra.unwrap().0, rb.unwrap().0), (b.public(), a.public()));

        // EOF before a full hello = app not running behind adb forward
        let (mut x, y) = tokio::io::duplex(1024);
        drop(y);
        assert!(hello(&mut x, &a).await.is_err());

        // an old (v1) peer is refused with a clear reason, without waiting for 124 bytes
        let (mut x, mut y) = tokio::io::duplex(1024);
        let old = async {
            let mut v1 = b"FRY1".to_vec();
            v1.extend_from_slice(b.public().as_bytes());
            y.write_all(&v1).await.unwrap();
            y
        };
        let (r, _y) = tokio::join!(hello(&mut x, &a), old);
        assert!(format!("{:#}", r.unwrap_err()).contains("older Ferry"));
    }

    /// Bridge attack tests: forged, altered, stale and replayed hellos are refused.
    #[test]
    fn forged_hellos_are_refused() {
        let (us, them, mallory) = (key(), key(), key());
        let now = unix_now();
        let good = hello_bytes(&them, now, [1; 16]);
        assert_eq!(
            parse_hello(&good, us.public(), now).unwrap(),
            (them.public(), [1; 16])
        );
        let err = |b: &[u8]| format!("{:#}", parse_hello(b, us.public(), now).unwrap_err());

        // a paired device's key, signed by someone else
        let mut forged = hello_bytes(&mallory, now, [2; 16]);
        forged[4..36].copy_from_slice(them.public().as_bytes());
        assert!(err(&forged).contains("signature"));
        // any changed byte breaks the signature
        for i in [36, 51, 59, 60, HELLO_LEN - 1] {
            let mut b = good;
            b[i] ^= 1;
            assert!(parse_hello(&b, us.public(), now).is_err(), "byte {i}");
        }
        // clocks: 120 s either way is fine, more is not
        assert!(parse_hello(&good, us.public(), now + MAX_CLOCK_SKEW_S).is_ok());
        assert!(parse_hello(&good, us.public(), now - MAX_CLOCK_SKEW_S).is_ok());
        assert!(err(&hello_bytes(&them, now - 121, [3; 16])).contains("off"));
        assert!(err(&hello_bytes(&them, now + 121, [3; 16])).contains("off"));
        // our own key, wrong magic, short
        assert!(err(&hello_bytes(&us, now, [4; 16])).contains("loops back"));
        let mut http = good;
        http[..4].copy_from_slice(b"HTTP");
        assert!(err(&http).contains("not a Ferry"));
        assert!(err(&good[..100]).contains("not a Ferry"));
    }

    /// A byte stream whose far end sends `hello` and then stays open.
    fn far_end(hello: Vec<u8>) -> (tokio::io::DuplexStream, tokio::task::JoinHandle<()>) {
        let (near, mut far) = tokio::io::duplex(4096);
        let t = tokio::spawn(async move {
            far.write_all(&hello).await.unwrap();
            let mut sink = [0u8; 1024];
            while far.read(&mut sink).await.is_ok_and(|n| n > 0) {}
        });
        (near, t)
    }

    /// S4 and the bridge attack tests at node level: replay, Bluetooth from strangers,
    /// caps on untrusted bridges and on bridges per serial.
    #[tokio::test]
    async fn node_bridge_checks() {
        let root = tempfile::tempdir().unwrap();
        let n = node(root.path(), "mac").await;
        let now = unix_now();

        // Bluetooth bridges only from paired devices
        let (s, _t) = far_end(hello_bytes(&key(), now, [1; 16]).to_vec());
        let e = n.attach_stream(s, "ble:aa".into()).await.unwrap_err();
        assert!(format!("{e:#}").contains("isn't paired"), "{e:#}");

        // a replayed hello is refused even though its signature is good
        let k = key();
        let h = hello_bytes(&k, now, [2; 16]).to_vec();
        let (s, _t1) = far_end(h.clone());
        n.attach_stream(s, "usb-1".into()).await.unwrap();
        let (s, _t2) = far_end(h);
        let e = n.attach_stream(s, "usb-2".into()).await.unwrap_err();
        assert!(format!("{e:#}").contains("replayed"), "{e:#}");

        // at most MAX_UNTRUSTED_BRIDGES unpaired devices (usb-1 is one)
        let mut keep = Vec::new();
        for i in 0..MAX_UNTRUSTED_BRIDGES {
            let (s, t) = far_end(hello_bytes(&key(), now, [10 + i as u8; 16]).to_vec());
            keep.push(t);
            let r = n.attach_stream(s, format!("usb-x{i}")).await;
            if i + 1 < MAX_UNTRUSTED_BRIDGES {
                r.unwrap();
            } else {
                assert!(format!("{:#}", r.unwrap_err()).contains("unpaired"));
            }
        }
        assert_eq!(n.usb_links().len(), MAX_UNTRUSTED_BRIDGES);

        // one bridge per adb serial: a new key on the same serial replaces the old one
        let (s, _t3) = far_end(hello_bytes(&key(), now, [3; 16]).to_vec());
        let id = n.attach_stream(s, "usb-1".into()).await.unwrap();
        let links = n.usb_links();
        assert_eq!(links.iter().filter(|l| l.serial == "usb-1").count(), 1);
        assert!(links.iter().any(|l| l.peer_id == id));
        n.shutdown().await;
    }

    /// How long a datagram sent right after a flood takes to cross a ~200 KiB/s "radio", and
    /// how many were dropped, with the given shim loop.
    async fn marker_delay(capped: bool) -> (Duration, u64) {
        let shim = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let ep = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let (shim_addr, ep_addr) = (shim.local_addr().unwrap(), ep.local_addr().unwrap());
        let (near, mut far) = tokio::io::duplex(4096);
        let (bytes, dropped) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (b, d) = (bytes.clone(), dropped.clone());
        let pump = tokio::spawn(async move {
            if capped {
                let _ =
                    udp_to_stream_capped(&shim, ep_addr, near, &b, BLE_QUEUE_CAP, Some(&d)).await;
            } else {
                let _ = udp_to_tcp(&shim, ep_addr, near, &b).await;
            }
        });
        // the "radio": paced at 200 KiB/s; reports when the marker frame arrives
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        let radio = tokio::spawn(async move {
            let mut buf = vec![0u8; MAX_DATAGRAM];
            let mut seen_tx = Some(seen_tx);
            let mut r = tokio::io::BufReader::with_capacity(4096, &mut far);
            // paced against a clock, not frame by frame: Windows' timers round each short sleep
            // up, which made this radio slower than 200 KiB/s there
            let start = tokio::time::Instant::now();
            let mut sent = 0u64;
            while let Ok(Some(n)) = read_frame(&mut r, &mut buf).await {
                if n == 7
                    && buf[0] == 0xff
                    && let Some(t) = seen_tx.take()
                {
                    let _ = t.send(std::time::Instant::now());
                }
                sent += n as u64 + 2;
                let due = start + Duration::from_micros(sent * 1_000_000 / (200 << 10));
                tokio::time::sleep_until(due).await;
            }
        });
        let junk = vec![1u8; 1200];
        for _ in 0..1500 {
            ep.send_to(&junk, shim_addr).await.unwrap();
        }
        // like QUIC, resend until it gets through (a full queue drops it)
        let t0 = std::time::Instant::now();
        let resend = tokio::spawn(async move {
            loop {
                ep.send_to(&[0xff; 7], shim_addr).await.unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let at = tokio::time::timeout(Duration::from_secs(30), seen_rx)
            .await
            .expect("marker arrives")
            .unwrap();
        for t in [resend, pump, radio] {
            t.abort();
        }
        (at - t0, dropped.load(Ordering::Relaxed))
    }

    /// P4.3: behind a slow radio, a datagram sent after a flood waits at most for the capped
    /// queue, not for everything the kernel would buffer; the rest is dropped.
    #[tokio::test(flavor = "multi_thread")]
    async fn slow_link_queue_is_capped() {
        let (waited, dropped) = marker_delay(true).await;
        assert!(dropped > 0, "the flood overflows the cap");
        // cap + one batch + the 4 KiB pipe at 200 KiB/s is about 0.65 s
        assert!(
            waited < Duration::from_millis(1500),
            "marker waited {waited:?}"
        );
        eprintln!("capped queue: marker after {waited:?}; {dropped} datagrams dropped");
    }

    /// P4.4 numbers for the README: the same flood with and without the cap.
    /// `cargo test --release -p ferry-core -- --ignored slow_link_numbers --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn slow_link_numbers() {
        for capped in [false, true] {
            let mut v = Vec::new();
            for _ in 0..5 {
                v.push(marker_delay(capped).await.0);
            }
            v.sort();
            println!(
                "{}: marker behind a flood at 200 KiB/s: median {:?}, worst {:?}",
                if capped {
                    "capped 64 KiB"
                } else {
                    "uncapped (kernel buffer)"
                },
                v[2],
                v[4]
            );
        }
    }

    #[tokio::test]
    async fn frames() {
        let mut buf = vec![0u8; MAX_DATAGRAM];
        let mut ok: &[u8] = &[0, 3, 1, 2, 3, 0, 1, 9];
        assert_eq!(read_frame(&mut ok, &mut buf).await.unwrap(), Some(3));
        assert_eq!(&buf[..3], &[1, 2, 3]);
        assert_eq!(read_frame(&mut ok, &mut buf).await.unwrap(), Some(1));
        assert_eq!(read_frame(&mut ok, &mut buf).await.unwrap(), None);

        let mut zero: &[u8] = &[0, 0];
        assert!(read_frame(&mut zero, &mut buf).await.is_err());
        let mut huge: &[u8] = &[0xff, 0xff];
        assert!(read_frame(&mut huge, &mut buf).await.is_err());
        let mut short: &[u8] = &[0, 5, 1, 2];
        assert!(read_frame(&mut short, &mut buf).await.is_err());
    }

    fn yes() -> ConfirmFn {
        Arc::new(|_| Box::pin(async { true }))
    }

    async fn node(root: &std::path::Path, name: &str) -> Arc<Node> {
        Node::start(NodeConfig {
            data_dir: root.join(name).join("data"),
            device_name: name.into(),
            download_dir: root.join(name).join("dl"),
            accept: Arc::new(|o| vec![true; o.items.len()]),
            events: Arc::new(|_| {}),
            confirm_pairing: yes(),
            on_screen: Arc::new(|_, _| {}),
            on_event: Arc::new(|_, _| {}),
            device: Default::default(),
            key_store: None,
            notices: Arc::new(|_| {}),
        })
        .await
        .unwrap()
    }

    async fn until(what: &str, f: impl Fn() -> bool) {
        for _ in 0..100 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for {what}");
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    struct Rig {
        root: tempfile::TempDir,
        mac: Arc<Node>,
        phone: Arc<Node>,
    }

    impl Rig {
        /// Fresh endpoints (same identities) bridged over loopback TCP. On one machine the
        /// nodes also reach each other directly, and a new connection takes whichever path
        /// answers first; with no earlier direct paths known, that is the bridge, and iroh's
        /// sticky path selection then keeps it over the direct paths hole punching finds.
        async fn bridged(root: tempfile::TempDir) -> Rig {
            let (mac, phone) = (
                node(root.path(), "mac").await,
                node(root.path(), "phone").await,
            );
            let port = free_port();
            phone.usb_serve(port).await.unwrap();
            let id = mac.usb_attach(port, "test".into()).await.unwrap();
            assert_eq!(id, phone.device_id());
            until("phone side of the bridge", || phone.usb_links().len() == 1).await;
            Rig { root, mac, phone }
        }

        async fn restart(self) -> Rig {
            self.mac.shutdown().await;
            self.phone.shutdown().await;
            Rig::bridged(self.root).await
        }

        /// Bytes the mac's bridge carried while `f` ran.
        async fn carried<T>(&self, f: impl Future<Output = T>) -> (T, u64) {
            let id = self.phone.endpoint.id();
            let before = self.mac.usb_bytes(id);
            let t = f.await;
            (t, self.mac.usb_bytes(id) - before)
        }
    }

    /// Paired through the bridge with an address-less ticket, then restarted.
    async fn rig() -> Rig {
        let r = Rig::bridged(tempfile::tempdir().unwrap()).await;
        // no addresses: the bridge is the only way the phone can reach the mac
        let mut t: Ticket = r.mac.new_pairing_ticket().unwrap().parse().unwrap();
        t.addrs.clear();
        r.phone
            .pair_with_ticket(&t.to_string(), yes())
            .await
            .unwrap();
        until("mac stores the pairing", || r.mac.peers().len() == 1).await;
        assert!(
            r.mac.peers()[0].last_addrs.is_empty() && r.phone.peers()[0].last_addrs.is_empty(),
            "shim addresses must not be persisted"
        );
        r.restart().await
    }

    /// The nodes also learn each other's LAN addresses (Hello, mDNS) and iroh may move a transfer
    /// to that direct path once it finds it, which a busy CI runner often does mid-transfer. So
    /// by default the bridge must have carried part of it; `FERRY_BRIDGE_ONLY=1` (a quiet Mac,
    /// where the bridge answers first and stays) asks for every byte.
    fn bridge_carried(carried: u64, len: usize) {
        if std::env::var_os("FERRY_BRIDGE_ONLY").is_some() {
            assert!(carried >= len as u64, "bridge carried only {carried} bytes");
        } else {
            assert!(carried > 0, "the bridge carried nothing");
            if carried < len as u64 {
                eprintln!("bridge carried {carried} of {len} bytes (rest on a direct path)");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pair_and_send_over_bridge() {
        let r = rig().await;
        let src = r.root.path().join("big.bin");
        let big: Vec<u8> = (0..6_000_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        std::fs::write(&src, &big).unwrap();
        let files = std::slice::from_ref(&src);

        let (sent, carried) = r
            .carried(r.phone.send_files(&r.mac.device_id(), files))
            .await;
        assert_eq!(sent.unwrap().bytes_sent, big.len() as u64);
        if carried >= big.len() as u64 {
            // it stayed on the bridge: both ends say so
            let usb = Some(crate::node::Route::Usb);
            assert_eq!(r.mac.route(&r.phone.device_id()), usb);
            assert_eq!(r.phone.route(&r.mac.device_id()), usb);
        }
        bridge_carried(carried, big.len());
        let dl = r.root.path().join("mac/dl/big.bin");
        assert_eq!(std::fs::read(dl).unwrap(), big);

        let r = r.restart().await;
        let (sent, carried) = r
            .carried(r.mac.send_files(&r.phone.device_id(), files))
            .await;
        assert_eq!(sent.unwrap().bytes_sent, big.len() as u64);
        bridge_carried(carried, big.len());
        let dl = r.root.path().join("phone/dl/big.bin");
        assert_eq!(std::fs::read(dl).unwrap(), big);

        // phone goes away: its bridge closes, the mac drops the link and the address
        let phone_id = r.phone.endpoint.id();
        r.phone.shutdown().await;
        until("mac drops the link", || r.mac.usb_links().is_empty()).await;
        assert!(r.mac.usb_lookup.get_endpoint_info(phone_id).is_none());
        r.mac.shutdown().await;
    }

    /// `cargo test --release -p ferry-core -- --ignored usb_bridge_throughput --nocapture`
    /// Prints the bridge rate next to a direct-UDP loopback baseline.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn usb_bridge_throughput() {
        let rate = |r: crate::file::SendReport| {
            r.bytes_sent as f64 / (1 << 20) as f64 / r.elapsed.as_secs_f64()
        };
        let r = rig().await;
        let src = r.root.path().join("bench.bin");
        let mut data = vec![0u8; 256 << 20];
        rand::fill(&mut data[..]);
        std::fs::write(&src, &data).unwrap();
        let files = std::slice::from_ref(&src);
        let (sent, carried) = r
            .carried(r.phone.send_files(&r.mac.device_id(), files))
            .await;
        let sent = sent.unwrap();
        assert!(carried >= sent.bytes_sent);
        let usb = rate(sent);
        r.mac.shutdown().await;
        r.phone.shutdown().await;

        let d = tempfile::tempdir().unwrap();
        let (mac, phone) = (node(d.path(), "mac").await, node(d.path(), "phone").await);
        let mut t: Ticket = mac.new_pairing_ticket().unwrap().parse().unwrap();
        t.addrs = vec![SocketAddr::from((Ipv4Addr::LOCALHOST, mac.port()))];
        phone.pair_with_ticket(&t.to_string(), yes()).await.unwrap();
        until("mac stores the pairing", || mac.peers().len() == 1).await;
        let direct = rate(phone.send_files(&mac.device_id(), &[src]).await.unwrap());
        println!("256 MiB: USB bridge {usb:.1} MiB/s, direct UDP {direct:.1} MiB/s");
        for n in [mac, phone] {
            n.shutdown().await;
        }
    }
}
