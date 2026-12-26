//! Sharing with anyone nearby (P13.3): for 10 minutes, off by default, a device takes files
//! from devices it isn't paired with, and every offer waits for its person's yes before a byte
//! is saved.
//!
//! Two ways in while the window is open:
//! - **Ferry apps** dial this device with ALPN [`ALPN_DROP`]. TLS encrypts it as usual, but the
//!   key isn't checked against the trust store: the sender is a stranger by design. It finds us
//!   through the mDNS record that pairing mode uses, with `r=1` in its TXT.
//! - **A browser** on any device on the same network opens `http://<this device>:<port>/?k=<key>`
//!   (shown as a link and a QR code) and gets a small page to send files, and to download the
//!   files this device chose to share. Plain HTTP: browsers can't reach a LAN page over HTTPS
//!   without a certificate warning. The random key in the link keeps other web pages and
//!   devices that weren't shown the link out; anyone on the network who sees the traffic can
//!   read what is sent, which the window says.
//!
//! App protocol, one bi stream: sender → `u32 length` + JSON [`WireOffer`]; receiver →
//! `u32 length` + JSON [`WireAnswer`]; if accepted, the sender writes each file's bytes in
//! order, then the receiver answers `u32 length` + JSON [`WireDone`].
//!
//! Browser API (key `k` on every request): `GET /` page, `GET /app.js`, `GET /api/info`,
//! `POST /api/offer` (JSON [`WireOffer`], answered when the person decides), `PUT
//! /api/upload?o=<offer>&i=<index>` (raw body, exactly the declared size), `GET /api/file?i=<n>`
//! (a shared file).
//!
//! Received files are cleaned by [`crate::sanitize::file_name`], never replace a file, and get the
//! download mark with origin `ferry://device/anyone`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, info, warn};

use crate::node::Node;
use crate::upgrade::BoxFuture;

/// ALPN for a file offer from a device that isn't paired.
pub const ALPN_DROP: &[u8] = b"ferry/drop/1";
/// How long "receive from anyone" stays on.
pub const WINDOW: Duration = Duration::from_mins(10);
/// Files in one offer.
pub const MAX_FILES: usize = 1000;
/// An offer's JSON.
const MAX_OFFER: usize = 256 << 10;
/// Offers waiting for the person at once; more are turned away (no prompt storms).
const MAX_PENDING: usize = 2;
/// How long an offer waits for the person.
pub const ASK_TIMEOUT: Duration = Duration::from_mins(2);
/// A sender that goes quiet for this long in the middle of a file has gone.
const STALL: Duration = Duration::from_mins(2);
/// Browser connections served at once.
const MAX_HTTP: usize = 16;
/// A request's head.
const MAX_HEAD: usize = 16 << 10;
/// Kept free on the disk after an offer.
const FREE_MARGIN: u64 = 256 << 20;
/// The origin the download mark names.
pub const ORIGIN: &str = "anyone";

/// One file in an offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropFile {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// Another Ferry app, not paired.
    App,
    /// The share page in a browser.
    Browser,
}

/// What the person is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropOffer {
    /// The name the sender gave (cleaned; unverified: anyone can type any name).
    pub from: String,
    pub via: Via,
    pub files: Vec<DropFile>,
    pub total: u64,
}

/// Something the app shows: a file saved, or an offer that ended badly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropEvent {
    Saved {
        from: String,
        path: PathBuf,
    },
    Failed {
        from: String,
        error: String,
    },
    /// The window closed (time up or turned off).
    Closed,
}

pub type AskDropFn = Arc<dyn Fn(DropOffer) -> BoxFuture<'static, bool> + Send + Sync>;
pub type DropEventFn = Arc<dyn Fn(DropEvent) + Send + Sync>;

/// The open window, for the app to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropWindow {
    /// Links for a browser on the same network, one per LAN address (IPv4 first).
    pub urls: Vec<String>,
    /// When it closes, Unix milliseconds.
    pub until_unix_ms: u64,
    /// Files shared by link.
    pub shared: Vec<DropFile>,
    /// The page's port and key, for an app that builds its own link.
    pub port: u16,
    pub key: String,
}

// --- wire (app and browser share these) ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireOffer {
    #[serde(default)]
    pub from: String,
    pub files: Vec<DropFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireAnswer {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// Browser: the offer's id for the uploads.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireDone {
    pub saved: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// An offer from the wire, checked: names cleaned, sizes and counts within limits. The
/// receiver asks about what this returns, so the prompt shows the names files will get.
pub fn check_offer(w: WireOffer, via: Via) -> Result<DropOffer> {
    ensure!(!w.files.is_empty(), "no files");
    ensure!(w.files.len() <= MAX_FILES, "more than {MAX_FILES} files");
    let mut total = 0u64;
    let files = w
        .files
        .into_iter()
        .map(|f| {
            total = total.checked_add(f.size).context("sizes overflow")?;
            Ok(DropFile {
                name: crate::sanitize::file_name(&f.name),
                size: f.size,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut from = if w.from.trim().is_empty() {
        "Someone nearby".to_string()
    } else {
        crate::pairing::clean_name(&w.from)
    };
    if from.chars().count() > 64 {
        from = from.chars().take(64).collect();
    }
    Ok(DropOffer {
        from,
        via,
        files,
        total,
    })
}

/// Constant-time key check (both hashed, BLAKE3's comparison is constant-time).
fn key_ok(expected: &str, given: &str) -> bool {
    !expected.is_empty() && blake3::hash(expected.as_bytes()) == blake3::hash(given.as_bytes())
}

// --- state kept in the node ---

struct Shared {
    path: PathBuf,
    file: DropFile,
}

struct BrowserOffer {
    from: String,
    files: Vec<DropFile>,
    done: Vec<bool>,
}

#[derive(Default)]
pub(crate) struct DropState {
    until: Option<Instant>,
    key: String,
    port: u16,
    server: Option<tokio::task::JoinHandle<()>>,
    closer: Option<tokio::task::JoinHandle<()>>,
    shared: Vec<Shared>,
    ask: Option<AskDropFn>,
    events: Option<DropEventFn>,
    pending: usize,
    offers: HashMap<String, BrowserOffer>,
    /// Changes when the person turns receiving off: transfers under way end too.
    off: tokio::sync::watch::Sender<u64>,
}

impl DropState {
    pub(crate) fn is_open(&self) -> bool {
        self.until.is_some_and(|u| Instant::now() < u)
    }

    fn event(&self, e: DropEvent) {
        if let Some(f) = &self.events {
            f(e);
        }
    }
}

pub(crate) type SharedDrop = Arc<Mutex<DropState>>;

fn unix_ms(at: Instant) -> u64 {
    let left = at.saturating_duration_since(Instant::now());
    (SystemTime::now() + left)
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The window as the app shows it.
pub(crate) fn window(state: &DropState, addrs: &[SocketAddr]) -> Option<DropWindow> {
    let until = state.until.filter(|u| Instant::now() < *u)?;
    let mut ips: Vec<std::net::IpAddr> = addrs
        .iter()
        .map(SocketAddr::ip)
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .filter(|ip| !crate::node::is_link_local_v6(*ip))
        .collect();
    ips.sort_by_key(|ip| (ip.is_ipv6(), *ip));
    ips.dedup();
    Some(DropWindow {
        urls: ips
            .into_iter()
            .map(|ip| match ip {
                std::net::IpAddr::V4(v4) => format!("http://{v4}:{}/?k={}", state.port, state.key),
                std::net::IpAddr::V6(v6) => {
                    format!("http://[{v6}]:{}/?k={}", state.port, state.key)
                }
            })
            .collect(),
        until_unix_ms: unix_ms(until),
        shared: state.shared.iter().map(|s| s.file.clone()).collect(),
        port: state.port,
        key: state.key.clone(),
    })
}

/// Opens (or extends) the window: starts the page's server if it isn't running.
pub(crate) async fn open(node: &Arc<Node>, state: &SharedDrop) -> Result<()> {
    let running = state.lock().unwrap().server.is_some();
    if !running {
        let listener = TcpListener::bind(("0.0.0.0", 0))
            .await
            .context("open the share page's port")?;
        let port = listener.local_addr()?.port();
        let key = data_encoding_key();
        let server = tokio::spawn(serve(listener, Arc::downgrade(node), state.clone()));
        let mut s = state.lock().unwrap();
        s.port = port;
        s.key = key;
        s.server = Some(server);
        info!(port, "share page open for 10 minutes");
    }
    let until = Instant::now() + WINDOW;
    let weak = Arc::downgrade(node);
    let closer = tokio::spawn(async move {
        tokio::time::sleep_until(until.into()).await;
        if let Some(n) = weak.upgrade() {
            close(&n.drop, false);
        }
    });
    let mut s = state.lock().unwrap();
    s.until = Some(until);
    if let Some(old) = s.closer.replace(closer) {
        old.abort();
    }
    Ok(())
}

/// Closes the window: the page stops, waiting offers end, shared links stop working. `now` (the
/// person turned it off) also ends transfers under way; when only the time is up, those finish.
pub(crate) fn close(state: &SharedDrop, now: bool) -> bool {
    let mut s = state.lock().unwrap();
    if now {
        s.off.send_modify(|n| *n += 1);
    }
    let was = s.until.take().is_some();
    if let Some(h) = s.server.take() {
        h.abort();
    }
    if let Some(h) = s.closer.take() {
        h.abort();
    }
    s.key.clear();
    s.shared.clear();
    s.offers.clear();
    if was {
        s.event(DropEvent::Closed);
    }
    was
}

/// Adds files to share by link (the window must be open).
pub(crate) fn share(state: &SharedDrop, paths: &[PathBuf]) -> Result<()> {
    let mut add = vec![];
    for p in paths {
        let meta = std::fs::metadata(p).with_context(|| format!("read {}", p.display()))?;
        ensure!(meta.is_file(), "{} isn't a file", p.display());
        let name = p
            .file_name()
            .map(|n| crate::sanitize::file_name(&n.to_string_lossy()))
            .unwrap_or_else(|| "file".into());
        add.push(Shared {
            path: p.clone(),
            file: DropFile {
                name,
                size: meta.len(),
            },
        });
    }
    let mut s = state.lock().unwrap();
    ensure!(s.is_open(), "turn on receiving from anyone first");
    ensure!(
        s.shared.len() + add.len() <= MAX_FILES,
        "too many shared files"
    );
    s.shared.extend(add);
    Ok(())
}

fn data_encoding_key() -> String {
    // 128 bits, URL-safe
    hex::encode(rand::random::<[u8; 16]>())
}

/// One of the few pending slots; given back also when the wait is cut short.
struct Pending(SharedDrop);
impl Drop for Pending {
    fn drop(&mut self) {
        self.0.lock().unwrap().pending -= 1;
    }
}

/// Asks the person, holding one of the few pending slots. `None` = no slot (too many waiting).
async fn ask(state: &SharedDrop, offer: DropOffer) -> Option<bool> {
    let asker = {
        let mut s = state.lock().unwrap();
        if !s.is_open() || s.pending >= MAX_PENDING {
            return None;
        }
        s.pending += 1;
        s.ask.clone()
    };
    let _slot = Pending(state.clone());
    let yes = match asker {
        Some(a) => tokio::time::timeout(ASK_TIMEOUT, a(offer))
            .await
            .unwrap_or(false),
        None => false,
    };
    let open = state.lock().unwrap().is_open();
    Some(yes && open)
}

/// Whether `total` more bytes fit with room to spare.
fn fits(dir: &Path, total: u64) -> bool {
    crate::file::manifest::free_space(dir)
        .is_none_or(|free| free >= total.saturating_add(FREE_MARGIN))
}

/// A partial file, deleted when dropped: also when the transfer is cut in the middle.
struct Partial(PathBuf);
impl Drop for Partial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0); // already moved into place when it worked
    }
}

/// Writes exactly `size` bytes from `r` into a partial file in `dir`, then places it.
async fn receive_file<R: AsyncRead + Unpin>(
    node: &Node,
    r: &mut R,
    dir: &Path,
    file: &DropFile,
) -> Result<PathBuf> {
    let part = Partial(dir.join(format!(
        ".ferry-drop-{}.partial",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    tokio::fs::create_dir_all(dir).await?;
    let mut out = tokio::fs::File::create_new(&part.0).await?;
    let mut left = file.size;
    let mut buf = vec![0u8; 256 << 10];
    while left > 0 {
        let want = buf.len().min(left.min(usize::MAX as u64) as usize);
        let n = tokio::time::timeout(STALL, r.read(&mut buf[..want]))
            .await
            .with_context(|| format!("the sender stopped in the middle of {}", file.name))??;
        ensure!(n > 0, "the sender stopped before the end of {}", file.name);
        out.write_all(&buf[..n]).await?;
        left -= n as u64;
    }
    out.flush().await?;
    drop(out);
    node.files().place_unpaired(&part.0, &file.name, ORIGIN)
}

// --- app to app (ALPN_DROP) ---

async fn read_json<T: for<'de> Deserialize<'de>, R: AsyncRead + Unpin>(r: &mut R) -> Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    ensure!(len <= MAX_OFFER, "message of {len} bytes");
    let mut b = vec![0; len];
    r.read_exact(&mut b).await?;
    Ok(serde_json::from_slice(&b)?)
}

async fn write_json<T: Serialize, W: AsyncWrite + Unpin>(w: &mut W, v: &T) -> Result<()> {
    let b = serde_json::to_vec(v)?;
    w.write_all(&(b.len() as u32).to_be_bytes()).await?;
    w.write_all(&b).await?;
    Ok(())
}

/// Receiver: one connection from an unpaired Ferry app, until it's done or receiving is turned off.
pub(crate) async fn handle_app(
    node: &Node,
    state: &SharedDrop,
    conn: iroh::endpoint::Connection,
) -> Result<()> {
    let mut off = state.lock().unwrap().off.subscribe();
    tokio::select! {
        r = receive_app(node, state, conn.clone()) => r,
        _ = off.changed() => {
            conn.close(0u32.into(), b"receiving was turned off");
            Ok(())
        }
    }
}

async fn receive_app(
    node: &Node,
    state: &SharedDrop,
    conn: iroh::endpoint::Connection,
) -> Result<()> {
    let (mut send, mut recv) = tokio::time::timeout(Duration::from_secs(10), conn.accept_bi())
        .await
        .context("no offer")??;
    let wire: WireOffer = tokio::time::timeout(Duration::from_secs(10), read_json(&mut recv))
        .await
        .context("no offer")??;
    let offer = match check_offer(wire, Via::App) {
        Ok(o) => o,
        Err(e) => {
            let a = WireAnswer {
                ok: false,
                error: format!("{e:#}"),
                id: String::new(),
            };
            write_json(&mut send, &a).await?;
            let _ = send.finish();
            return Ok(());
        }
    };
    let dir = node.files().dest_dir().to_path_buf();
    let refuse = |error: &str| WireAnswer {
        ok: false,
        error: error.into(),
        id: String::new(),
    };
    let answer = if !fits(&dir, offer.total) {
        refuse("There isn't enough free space on the other device")
    } else {
        match ask(state, offer.clone()).await {
            None => refuse("The other device is busy. Try again in a moment."),
            Some(false) => refuse("The other device said no"),
            Some(true) => WireAnswer {
                ok: true,
                error: String::new(),
                id: String::new(),
            },
        }
    };
    write_json(&mut send, &answer).await?;
    if !answer.ok {
        let _ = send.finish();
        // let the answer reach the sender before the connection goes
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        return Ok(());
    }
    let mut saved = vec![];
    let mut error = String::new();
    for f in &offer.files {
        match receive_file(node, &mut recv, &dir, f).await {
            Ok(p) => {
                saved.push(
                    p.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                );
                state.lock().unwrap().event(DropEvent::Saved {
                    from: offer.from.clone(),
                    path: p,
                });
            }
            Err(e) => {
                error = format!("{e:#}");
                state.lock().unwrap().event(DropEvent::Failed {
                    from: offer.from.clone(),
                    error: error.clone(),
                });
                break;
            }
        }
    }
    write_json(&mut send, &WireDone { saved, error }).await?;
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    Ok(())
}

/// Sender: offers `paths` to an unpaired device listening at `id`/`addrs`; waits for its
/// person, then sends. Returns the names it saved them as.
pub(crate) async fn send_app(
    node: &Node,
    id: iroh::EndpointId,
    addrs: Vec<SocketAddr>,
    paths: &[PathBuf],
) -> Result<Vec<String>> {
    let mut files = vec![];
    for p in paths {
        let meta = tokio::fs::metadata(p)
            .await
            .with_context(|| format!("read {}", p.display()))?;
        ensure!(meta.is_file(), "{} isn't a file", p.display());
        files.push(DropFile {
            name: p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".into()),
            size: meta.len(),
        });
    }
    ensure!(!files.is_empty(), "no files");
    let conn = node.connect_drop(id, addrs).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    write_json(
        &mut send,
        &WireOffer {
            from: node.device_name(),
            files,
        },
    )
    .await?;
    let answer: WireAnswer =
        tokio::time::timeout(ASK_TIMEOUT + Duration::from_secs(10), read_json(&mut recv))
            .await
            .context("the other device didn't answer")??;
    if !answer.ok {
        bail!("{}", answer.error);
    }
    for p in paths {
        let mut f = tokio::fs::File::open(p).await?;
        tokio::io::copy(&mut f, &mut send).await?;
    }
    send.finish()?;
    let done: WireDone = read_json(&mut recv).await?;
    conn.close(0u32.into(), b"done");
    if !done.error.is_empty() {
        bail!("{}", done.error);
    }
    Ok(done.saved)
}

// --- the browser page ---

const PAGE: &str = include_str!("drop_page/index.html");
const SCRIPT: &str = include_str!("drop_page/app.js");

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    content_length: Option<u64>,
    chunked: bool,
}

fn parse_query(q: &str) -> HashMap<String, String> {
    q.split('&')
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            Some((k.to_string(), percent_decode(v)?))
        })
        .collect()
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(h, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Reads a request's head; the body (if any) stays in `rest` and the stream.
async fn read_head(s: &mut TcpStream) -> Result<(Request, Vec<u8>)> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    loop {
        let n = s.read(&mut tmp).await?;
        ensure!(n > 0, "closed");
        buf.extend_from_slice(&tmp[..n]);
        let mut headers = [httparse::EMPTY_HEADER; 48];
        let mut req = httparse::Request::new(&mut headers);
        match req.parse(&buf)? {
            httparse::Status::Complete(len) => {
                let target = req.path.unwrap_or("/");
                let (path, q) = target.split_once('?').unwrap_or((target, ""));
                let mut content_length = None;
                let mut chunked = false;
                for h in req.headers.iter() {
                    if h.name.eq_ignore_ascii_case("content-length") {
                        content_length = std::str::from_utf8(h.value)
                            .ok()
                            .and_then(|v| v.trim().parse().ok());
                    }
                    if h.name.eq_ignore_ascii_case("transfer-encoding") {
                        chunked = true;
                    }
                }
                let r = Request {
                    method: req.method.unwrap_or("").to_string(),
                    path: path.to_string(),
                    query: parse_query(q),
                    content_length,
                    chunked,
                };
                return Ok((r, buf[len..].to_vec()));
            }
            httparse::Status::Partial => ensure!(buf.len() < MAX_HEAD, "head too big"),
        }
    }
}

async fn respond(
    s: &mut TcpStream,
    status: &str,
    ctype: &str,
    body: &[u8],
    extra: &str,
) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n\
         Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'\r\n\
         {extra}Connection: close\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).await?;
    s.write_all(body).await?;
    s.flush().await?;
    Ok(())
}

async fn json<T: Serialize>(s: &mut TcpStream, status: &str, v: &T) -> Result<()> {
    respond(s, status, "application/json", &serde_json::to_vec(v)?, "").await
}

async fn error(s: &mut TcpStream, status: &str, text: &str) -> Result<()> {
    json(s, status, &serde_json::json!({ "error": text })).await
}

/// A file name for a Content-Disposition header (RFC 6266 / 5987).
pub fn content_disposition(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut enc = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            enc.push(b as char);
        } else {
            enc.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{enc}")
}

async fn serve(listener: TcpListener, node: Weak<Node>, state: SharedDrop) {
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_HTTP));
    loop {
        let Ok((sock, from)) = listener.accept().await else {
            break;
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            drop(sock); // busy: the browser retries
            continue;
        };
        let (node, state) = (node.clone(), state.clone());
        let mut off = state.lock().unwrap().off.subscribe();
        tokio::spawn(async move {
            let _permit = permit;
            tokio::select! {
                r = handle_http(sock, &node, &state) => if let Err(e) = r {
                    debug!(%from, "share page: {e:#}");
                },
                _ = off.changed() => {} // turned off: the connection drops
            }
        });
    }
}

async fn handle_http(mut s: TcpStream, node: &Weak<Node>, state: &SharedDrop) -> Result<()> {
    let (req, rest) = tokio::time::timeout(Duration::from_secs(15), read_head(&mut s))
        .await
        .context("slow request")??;
    if req.chunked {
        return error(&mut s, "411 Length Required", "send a length").await;
    }
    let (open, key, name) = {
        let st = state.lock().unwrap();
        (
            st.is_open(),
            st.key.clone(),
            node.upgrade().map(|n| n.device_name()),
        )
    };
    let Some(name) = name else { return Ok(()) };
    let given = req.query.get("k").map(String::as_str).unwrap_or("");
    if !open || !key_ok(&key, given) {
        let page = "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width'>\
                    <title>Ferry</title><p style='font:16px system-ui;margin:2em'>This link has expired. \
                    Ask for a new one.</p>";
        return respond(
            &mut s,
            "404 Not Found",
            "text/html; charset=utf-8",
            page.as_bytes(),
            "",
        )
        .await;
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => {
            respond(
                &mut s,
                "200 OK",
                "text/html; charset=utf-8",
                PAGE.replace("app.js?k=KEY", &format!("app.js?k={key}")) // its script needs the key too
                    .as_bytes(),
                "",
            )
            .await
        }
        ("GET", "/app.js") => {
            respond(
                &mut s,
                "200 OK",
                "text/javascript; charset=utf-8",
                SCRIPT.as_bytes(),
                "",
            )
            .await
        }
        ("GET", "/api/info") => {
            let shared: Vec<DropFile> = state
                .lock()
                .unwrap()
                .shared
                .iter()
                .map(|x| x.file.clone())
                .collect();
            json(
                &mut s,
                "200 OK",
                &serde_json::json!({ "name": name, "shared": shared }),
            )
            .await
        }
        ("GET", "/api/file") => {
            let i: usize = req
                .query
                .get("i")
                .and_then(|v| v.parse().ok())
                .unwrap_or(usize::MAX);
            let found = state
                .lock()
                .unwrap()
                .shared
                .get(i)
                .map(|x| (x.path.clone(), x.file.clone()));
            let Some((path, file)) = found else {
                return error(&mut s, "404 Not Found", "no such file").await;
            };
            let mut f = tokio::fs::File::open(&path).await?;
            let size = f.metadata().await?.len();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\n\
                 Content-Disposition: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
                 Referrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
                content_disposition(&file.name)
            );
            s.write_all(head.as_bytes()).await?;
            tokio::io::copy(&mut f, &mut s).await?;
            s.flush().await?;
            Ok(())
        }
        ("POST", "/api/offer") => {
            let len = req.content_length.unwrap_or(0) as usize;
            if len == 0 || len > MAX_OFFER {
                return error(&mut s, "413 Content Too Large", "offer too big").await;
            }
            let mut body = rest;
            body.truncate(len);
            let have = body.len();
            body.resize(len, 0);
            tokio::time::timeout(Duration::from_secs(15), s.read_exact(&mut body[have..]))
                .await
                .context("slow offer")??;
            let offer = match serde_json::from_slice::<WireOffer>(&body)
                .map_err(anyhow::Error::from)
                .and_then(|w| check_offer(w, Via::Browser))
            {
                Ok(o) => o,
                Err(e) => return error(&mut s, "400 Bad Request", &format!("{e:#}")).await,
            };
            let Some(node) = node.upgrade() else {
                return Ok(());
            };
            if !fits(node.files().dest_dir(), offer.total) {
                return error(
                    &mut s,
                    "507 Insufficient Storage",
                    "There isn't enough free space on it.",
                )
                .await;
            }
            match ask(state, offer.clone()).await {
                None => {
                    error(
                        &mut s,
                        "429 Too Many Requests",
                        "It's busy. Try again in a moment.",
                    )
                    .await
                }
                Some(false) => error(&mut s, "403 Forbidden", "The offer wasn't accepted.").await,
                Some(true) => {
                    let id = hex::encode(rand::random::<[u8; 12]>());
                    state.lock().unwrap().offers.insert(
                        id.clone(),
                        BrowserOffer {
                            from: offer.from.clone(),
                            done: vec![false; offer.files.len()],
                            files: offer.files,
                        },
                    );
                    json(
                        &mut s,
                        "200 OK",
                        &WireAnswer {
                            ok: true,
                            error: String::new(),
                            id,
                        },
                    )
                    .await
                }
            }
        }
        ("PUT", "/api/upload") => {
            let o = req.query.get("o").cloned().unwrap_or_default();
            let i: usize = req
                .query
                .get("i")
                .and_then(|v| v.parse().ok())
                .unwrap_or(usize::MAX);
            // claim the file before reading: one upload per accepted file, ever
            let claimed = {
                let mut st = state.lock().unwrap();
                st.offers.get_mut(&o).and_then(|b| {
                    let done = b.done.get_mut(i)?;
                    if *done {
                        return None;
                    }
                    *done = true;
                    Some((b.from.clone(), b.files[i].clone()))
                })
            };
            let Some((from, file)) = claimed else {
                return error(
                    &mut s,
                    "404 Not Found",
                    "This file wasn't part of an accepted offer.",
                )
                .await;
            };
            if req.content_length != Some(file.size) {
                return error(&mut s, "400 Bad Request", "The file's size changed.").await;
            }
            let Some(node) = node.upgrade() else {
                return Ok(());
            };
            let dir = node.files().dest_dir().to_path_buf();
            let mut body = std::io::Cursor::new(rest).chain(&mut s);
            let r = receive_file(&node, &mut body, &dir, &file).await;
            match r {
                Ok(path) => {
                    let saved = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    state.lock().unwrap().event(DropEvent::Saved { from, path });
                    json(&mut s, "200 OK", &serde_json::json!({ "saved": saved })).await
                }
                Err(e) => {
                    warn!("share page upload: {e:#}");
                    state.lock().unwrap().event(DropEvent::Failed {
                        from,
                        error: format!("{e:#}"),
                    });
                    error(&mut s, "500 Internal Server Error", "It couldn't be saved.").await
                }
            }
        }
        _ => error(&mut s, "404 Not Found", "not here").await,
    }
}

pub(crate) fn set_handler(state: &SharedDrop, ask: AskDropFn, events: DropEventFn) {
    let mut s = state.lock().unwrap();
    s.ask = Some(ask);
    s.events = Some(events);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_are_cleaned_and_capped() {
        let o = check_offer(
            WireOffer {
                from: "  ".into(),
                files: vec![
                    DropFile {
                        name: "../../etc/passwd".into(),
                        size: 3,
                    },
                    DropFile {
                        name: "a\u{202e}gpj.exe".into(),
                        size: 4,
                    },
                ],
            },
            Via::Browser,
        )
        .unwrap();
        assert_eq!(o.from, "Someone nearby");
        assert_eq!(o.total, 7);
        assert!(!o.files[0].name.contains('/'));
        assert!(!o.files[1].name.contains('\u{202e}'));
        assert!(
            check_offer(
                WireOffer {
                    from: "x".into(),
                    files: vec![]
                },
                Via::App
            )
            .is_err()
        );
        let many = vec![
            DropFile {
                name: "f".into(),
                size: 1
            };
            MAX_FILES + 1
        ];
        assert!(
            check_offer(
                WireOffer {
                    from: "x".into(),
                    files: many
                },
                Via::App
            )
            .is_err()
        );
        let huge = vec![
            DropFile {
                name: "a".into(),
                size: u64::MAX,
            },
            DropFile {
                name: "b".into(),
                size: 1,
            },
        ];
        assert!(
            check_offer(
                WireOffer {
                    from: "x".into(),
                    files: huge
                },
                Via::App
            )
            .is_err()
        );
        let long = check_offer(
            WireOffer {
                from: "é".repeat(100),
                files: vec![DropFile {
                    name: "a".into(),
                    size: 1,
                }],
            },
            Via::App,
        )
        .unwrap();
        assert_eq!(long.from.chars().count(), 64);
    }

    #[test]
    fn keys_and_queries() {
        assert!(key_ok("abc", "abc"));
        assert!(!key_ok("abc", "abd"));
        assert!(!key_ok("", ""));
        let q = parse_query("k=a%20b&o=x+y&i=3&bad=%zz");
        assert_eq!(q["k"], "a b");
        assert_eq!(q["o"], "x y");
        assert_eq!(q["i"], "3");
        assert!(!q.contains_key("bad"));
    }

    #[test]
    fn download_names_are_safe_in_a_header() {
        let d = content_disposition("Résumé \"final\".pdf\r\nX: y");
        assert!(!d.contains('\r') && !d.contains('\n'));
        assert!(d.starts_with("attachment; filename=\"R_sum_ _final_.pdf__X: y\""));
        assert!(d.contains("filename*=UTF-8''R%C3%A9sum%C3%A9%20%22final%22.pdf%0D%0AX%3A%20y"));
    }

    #[test]
    fn window_links() {
        let st = DropState {
            until: Some(Instant::now() + WINDOW),
            key: "k1".into(),
            port: 8080,
            ..Default::default()
        };
        let addrs: Vec<SocketAddr> = vec![
            "127.0.0.1:1".parse().unwrap(),
            "[fe80::1]:1".parse().unwrap(),
            "[2001:db8::1]:1".parse().unwrap(),
            "192.168.1.5:1".parse().unwrap(),
            "192.168.1.5:2".parse().unwrap(),
        ];
        let w = window(&st, &addrs).unwrap();
        assert_eq!(
            w.urls,
            [
                "http://192.168.1.5:8080/?k=k1",
                "http://[2001:db8::1]:8080/?k=k1"
            ]
        );
        let closed = DropState::default();
        assert!(window(&closed, &addrs).is_none());
    }
}
