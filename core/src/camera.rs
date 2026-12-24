//! P11.1: the media channel, a phone's camera on a desktop (`media.camera/1`).
//!
//! The desktop (viewer) opens a bi stream on [`CH_MEDIA`] and sends [`Msg::Start`] with a session
//! id it picked. If the phone allows camera for that desktop (off by default per device) and its
//! app can start the camera, it answers [`Msg::Started`] and opens a uni stream on [`CH_MEDIA`]:
//! `u32 session`, then the media frame format (core/src/media.rs). The bi stream stays open for
//! [`Msg::Keyframe`] and [`Msg::Stop`]; the phone sends [`Msg::Stopped`] when it ends on its own
//! side (camera taken by another app, permission turned off). Closing either stream ends it.
//!
//! Control messages: `u8 type`, `u32 length`, payload, big-endian.
//! - 1 Start: `u32 session`, `u8 lens` (0 back, 1 front, 2 external), `u16 width`,
//!   `u16 height`, `u8 fps`, `u8 codec` (1 H.264, 2 HEVC)
//! - 2 Stop, 3 Keyframe: empty
//! - 16 Started: empty; 17 Refused and 18 Stopped: UTF-8 reason
//!
//! The phone's queue is bounded by time: when more than 200 ms of video is waiting, it drops
//! frames until the next keyframe and asks the encoder for one ([`media::LatencyGate`]).

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use iroh::endpoint::{RecvStream, SendStream};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Notify;
use tracing::{debug, warn};

use crate::channel::write_prefix;
use crate::media::{self, Codec, Frame, Header, LatencyGate, Record};
use crate::node::{Node, Notice, NoticeFn};
use crate::services::{BoxFuture, Service};

/// Channel 0x04: camera sessions.
pub const CH_MEDIA: u8 = 0x04;
/// Biggest control message (a reason string).
const MAX_MSG: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lens {
    Back = 0,
    Front = 1,
    External = 2,
}

impl Lens {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Front,
            2 => Self::External,
            _ => Self::Back,
        }
    }
}

/// What the desktop asks for. The phone picks the nearest size it can do and says so in the
/// stream's first header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraStart {
    pub session: u32,
    pub lens: Lens,
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub codec: Codec,
}

impl Default for CameraStart {
    fn default() -> Self {
        Self {
            session: 0,
            lens: Lens::Back,
            width: 1280,
            height: 720,
            fps: 30,
            codec: Codec::H264,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Start(CameraStart),
    Stop,
    Keyframe,
    Started,
    Refused(String),
    Stopped(String),
}

impl Msg {
    pub fn encode(&self) -> Vec<u8> {
        let mut p = Vec::new();
        let t = match self {
            Self::Start(s) => {
                p.extend(s.session.to_be_bytes());
                p.push(s.lens as u8);
                p.extend(s.width.to_be_bytes());
                p.extend(s.height.to_be_bytes());
                p.push(s.fps);
                p.push(s.codec as u8);
                1
            }
            Self::Stop => 2,
            Self::Keyframe => 3,
            Self::Started => 16,
            Self::Refused(r) => {
                p.extend(clip(r).as_bytes());
                17
            }
            Self::Stopped(r) => {
                p.extend(clip(r).as_bytes());
                18
            }
        };
        let mut out = vec![t];
        out.extend((p.len() as u32).to_be_bytes());
        out.extend(p);
        out
    }

    /// `None` for a type this build doesn't know (skipped) or a short payload.
    pub fn decode(t: u8, p: &[u8]) -> Option<Self> {
        let text = || String::from_utf8_lossy(p).into_owned();
        Some(match t {
            1 => {
                if p.len() < 11 {
                    return None;
                }
                Self::Start(CameraStart {
                    session: u32::from_be_bytes(p[0..4].try_into().ok()?),
                    lens: Lens::from_u8(p[4]),
                    width: u16::from_be_bytes([p[5], p[6]]),
                    height: u16::from_be_bytes([p[7], p[8]]),
                    fps: p[9],
                    codec: if p[10] == 2 { Codec::Hevc } else { Codec::H264 },
                })
            }
            2 => Self::Stop,
            3 => Self::Keyframe,
            16 => Self::Started,
            17 => Self::Refused(text()),
            18 => Self::Stopped(text()),
            _ => return None,
        })
    }
}

fn clip(s: &str) -> &str {
    let mut end = s.len().min(MAX_MSG);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// The next control message; `Ok(None)` at the end of the stream. Unknown types are skipped.
pub async fn read_msg<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<Msg>> {
    loop {
        let mut head = [0u8; 5];
        match r.read_exact(&mut head[..1]).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        r.read_exact(&mut head[1..]).await?;
        let len = u32::from_be_bytes(head[1..5].try_into().unwrap()) as usize;
        ensure!(len <= MAX_MSG, "camera control message of {len} bytes");
        let mut p = vec![0; len];
        r.read_exact(&mut p).await?;
        if let Some(m) = Msg::decode(head[0], &p) {
            return Ok(Some(m));
        }
    }
}

/// The phone app's camera (Camera2 + MediaCodec on Android, AVCapture + VideoToolbox on iPhone).
pub trait CameraSource: Send + Sync {
    /// Opens the camera and encoder and starts pushing into `feed`. `Err` = refused, with a
    /// reason for the desktop ("camera in use").
    fn start(&self, peer: &str, req: &CameraStart, feed: Arc<CameraFeed>) -> Result<(), String>;
    /// Stops the camera (the session ended).
    fn stop(&self);
    /// Asks the encoder for a keyframe now.
    fn keyframe(&self);
}

/// Where the phone's encoder output goes. Bounded by time, not count (see the module doc).
pub struct CameraFeed {
    queue: Mutex<Queue>,
    ready: Notify,
    closed: AtomicBool,
    /// Why the phone ended it, for the desktop.
    why: Mutex<Option<String>>,
    keyframe: Box<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct Queue {
    items: VecDeque<(Instant, Record)>,
    gate: LatencyGate,
    dropped: u64,
}

impl CameraFeed {
    pub fn new(keyframe: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::default(),
            ready: Notify::new(),
            closed: AtomicBool::new(false),
            why: Mutex::default(),
            keyframe: Box::new(keyframe),
        })
    }

    pub fn header(&self, h: Header) -> bool {
        self.push(Record::Header(h))
    }

    /// One encoded access unit. `false` once the session has ended: stop pushing.
    pub fn frame(&self, f: Frame) -> bool {
        self.push(Record::Frame(f))
    }

    fn push(&self, r: Record) -> bool {
        if self.is_closed() {
            return false;
        }
        let ask = {
            let mut q = self.queue.lock().unwrap();
            let now = Instant::now();
            let queued_us = q
                .items
                .front()
                .map(|(t, _)| now.duration_since(*t).as_micros() as u64)
                .unwrap_or(0);
            let (send, ask) = match &r {
                Record::Header(_) => (true, false),
                Record::Frame(f) => q.gate.admit(f, queued_us),
            };
            if ask {
                // backed up: what's waiting is already too late, keep only headers and config
                q.items.retain(|(_, r)| match r {
                    Record::Header(_) => true,
                    Record::Frame(f) => f.is_config(),
                });
                for (t, _) in q.items.iter_mut() {
                    *t = now;
                }
            }
            if send {
                q.items.push_back((now, r));
            } else {
                q.dropped += 1;
            }
            ask
        };
        if ask {
            (self.keyframe)();
        }
        self.ready.notify_one();
        true
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.ready.notify_one();
    }

    /// The phone's camera stopped on its own (another app took it): ends the session and tells
    /// the desktop `why`. Nothing happens once the session has already ended.
    pub fn finish(&self, why: &str) {
        if !self.is_closed() {
            *self.why.lock().unwrap() = Some(why.to_string());
            self.close();
        }
    }

    /// Frames dropped to keep the delay down (for the benchmark and logs).
    pub fn dropped(&self) -> u64 {
        self.queue.lock().unwrap().dropped
    }

    /// The next record to send; `None` once closed and drained.
    pub async fn next(&self) -> Option<Record> {
        loop {
            let notified = self.ready.notified();
            if let Some((_, r)) = self.queue.lock().unwrap().items.pop_front() {
                return Some(r);
            }
            if self.is_closed() {
                return None;
            }
            notified.await;
        }
    }
}

/// Phone side: who may use the camera, and the app's camera.
#[derive(Default)]
pub struct CameraConfig {
    pub allowed: BTreeSet<String>,
    pub source: Option<Arc<dyn CameraSource>>,
    active: Option<Active>,
}

struct Active {
    peer: String,
    stop: Arc<Notify>,
}

pub type SharedCamera = Arc<Mutex<CameraConfig>>;

/// Ends the running session if its desktop is no longer allowed (call after changing `allowed`).
pub fn enforce(cfg: &SharedCamera) {
    let c = cfg.lock().unwrap();
    if let Some(a) = &c.active
        && (!c.allowed.contains(&a.peer) || c.source.is_none())
    {
        a.stop.notify_one();
    }
}

type Sink = Box<dyn FnMut(Record) + Send>;
/// Desktop side: open sessions by (phone, session id).
pub type Sinks = Arc<Mutex<HashMap<(String, u32), Sink>>>;

pub(crate) struct CameraService {
    pub config: SharedCamera,
    pub notices: NoticeFn,
    pub node: Arc<OnceLock<Weak<Node>>>,
    /// Desktop side: sessions waiting for (or receiving) their frame stream.
    pub sinks: Sinks,
}

impl CameraService {
    async fn serve(&self, peer: &str, send: &mut SendStream, recv: &mut RecvStream) -> Result<()> {
        let Some(Msg::Start(req)) = read_msg(recv).await? else {
            bail!("camera stream didn't start with Start");
        };
        let decided: Result<(Arc<dyn CameraSource>, Arc<Notify>), &str> = {
            let mut c = self.config.lock().unwrap();
            if !c.allowed.contains(peer) {
                Err("Camera isn't turned on for this computer on the phone")
            } else if c.active.is_some() {
                Err("The phone's camera is already in use by Ferry")
            } else if let Some(source) = c.source.clone() {
                let stop = Arc::new(Notify::new());
                c.active = Some(Active {
                    peer: peer.to_string(),
                    stop: stop.clone(),
                });
                Ok((source, stop))
            } else {
                Err("Open Ferry on the phone")
            }
        };
        let (source, stop) = match decided {
            Ok(d) => d,
            Err(why) => {
                send.write_all(&Msg::Refused(why.into()).encode()).await?;
                let _ = send.finish();
                return Ok(());
            }
        };
        let result = self.run(peer, req, source.clone(), stop, send, recv).await;
        source.stop();
        self.config.lock().unwrap().active = None;
        (self.notices)(Notice::Camera {
            peer: peer.to_string(),
            active: false,
        });
        result
    }

    async fn run(
        &self,
        peer: &str,
        req: CameraStart,
        source: Arc<dyn CameraSource>,
        stop: Arc<Notify>,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<()> {
        let key_source = source.clone();
        let feed = CameraFeed::new(move || key_source.keyframe());
        if let Err(why) = source.start(peer, &req, feed.clone()) {
            send.write_all(&Msg::Refused(why).encode()).await?;
            return Ok(());
        }
        (self.notices)(Notice::Camera {
            peer: peer.to_string(),
            active: true,
        });
        let node = self
            .node
            .get()
            .and_then(Weak::upgrade)
            .context("node gone")?;
        let mut frames = node.open_uni_on(peer).await?;
        write_prefix(&mut frames, CH_MEDIA).await?;
        frames.write_all(&req.session.to_be_bytes()).await?;
        frames.write_all(media::MAGIC).await?;
        send.write_all(&Msg::Started.encode()).await?;

        let writer_feed = feed.clone();
        let writer = async move {
            while let Some(r) = writer_feed.next().await {
                frames.write_all(&r.encode()).await?;
            }
            frames.finish()?;
            anyhow::Ok(())
        };
        tokio::pin!(writer);
        let mut why = None;
        loop {
            tokio::select! {
                m = read_msg(recv) => match m {
                    Ok(Some(Msg::Keyframe)) => source.keyframe(),
                    Ok(Some(Msg::Stop) | None) => break,
                    Ok(Some(_)) => {}
                    Err(e) => { debug!("camera control: {e:#}"); break }
                },
                _ = stop.notified() => {
                    why = Some("Camera was turned off on the phone".to_string());
                    break;
                }
                r = &mut writer => {
                    if let Err(e) = r { debug!("camera frames: {e:#}"); }
                    why = feed.why.lock().unwrap().take();
                    break;
                }
            }
        }
        feed.close();
        if let Some(why) = why {
            let _ = send.write_all(&Msg::Stopped(why).encode()).await;
        }
        let _ = send.finish();
        Ok(())
    }
}

impl Service for CameraService {
    fn channel(&self) -> u8 {
        CH_MEDIA
    }

    /// Phone side: a desktop asks for the camera.
    fn on_bi(
        self: Arc<Self>,
        peer: String,
        _version: u8,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> BoxFuture {
        Box::pin(async move {
            if let Err(e) = self.serve(&peer, &mut send, &mut recv).await {
                warn!("camera session: {e:#}");
            }
        })
    }

    /// Desktop side: the phone's frames for one of our sessions.
    fn on_uni(self: Arc<Self>, peer: String, _version: u8, mut recv: RecvStream) -> BoxFuture {
        Box::pin(async move {
            let mut id = [0u8; 4];
            if recv.read_exact(&mut id).await.is_err() {
                return;
            }
            let key = (peer, u32::from_be_bytes(id));
            if !self.sinks.lock().unwrap().contains_key(&key) {
                let _ = recv.stop(crate::node::ERR_UNKNOWN_CHANNEL.into());
                return;
            }
            let mut reader = media::Reader::default();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = match recv.read(&mut buf).await {
                    Ok(Some(n)) => n,
                    _ => break,
                };
                reader.push(&buf[..n]);
                loop {
                    match reader.next_record() {
                        Ok(Some(r)) => {
                            let mut sinks = self.sinks.lock().unwrap();
                            let Some(sink) = sinks.get_mut(&key) else {
                                return;
                            };
                            sink(r);
                        }
                        Ok(None) => break,
                        Err(e) => {
                            warn!("camera frames: {e:#}");
                            return;
                        }
                    }
                }
            }
        })
    }
}

/// Desktop side: a running camera session.
pub struct CameraSession {
    send: tokio::sync::Mutex<SendStream>,
    key: (String, u32),
    sinks: Sinks,
    ended: Arc<Mutex<Option<String>>>,
}

impl CameraSession {
    pub(crate) async fn open(
        node: &Arc<Node>,
        sinks: Sinks,
        peer: &str,
        mut req: CameraStart,
        on_record: impl FnMut(Record) + Send + 'static,
        on_end: impl FnOnce(String) + Send + 'static,
    ) -> Result<Self> {
        req.session = rand::random();
        let key = (peer.to_string(), req.session);
        sinks
            .lock()
            .unwrap()
            .insert(key.clone(), Box::new(on_record));
        let opened = async {
            let (mut send, mut recv) = node.open_bi_on(peer, CH_MEDIA).await?;
            write_prefix(&mut send, CH_MEDIA).await?;
            send.write_all(&Msg::Start(req).encode()).await?;
            match tokio::time::timeout(Duration::from_secs(15), read_msg(&mut recv)).await {
                Ok(Ok(Some(Msg::Started))) => Ok((send, recv)),
                Ok(Ok(Some(Msg::Refused(why)))) => bail!("{why}"),
                Ok(Ok(_)) => bail!("the phone ended the camera session"),
                Ok(Err(e)) => Err(e),
                Err(_) => bail!("the phone didn't answer"),
            }
        };
        let (send, mut recv) = match opened.await {
            Ok(s) => s,
            Err(e) => {
                sinks.lock().unwrap().remove(&key);
                return Err(e);
            }
        };
        let ended = Arc::new(Mutex::new(None::<String>));
        {
            let sinks = sinks.clone();
            let key = key.clone();
            let ended = ended.clone();
            tokio::spawn(async move {
                let why = loop {
                    match read_msg(&mut recv).await {
                        Ok(Some(Msg::Stopped(why))) => break why,
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => break "The camera session ended".to_string(),
                    }
                };
                // a local stop already removed the sink: nobody to tell
                if sinks.lock().unwrap().remove(&key).is_some() {
                    *ended.lock().unwrap() = Some(why.clone());
                    on_end(why);
                }
            });
        }
        Ok(Self {
            send: tokio::sync::Mutex::new(send),
            key,
            sinks,
            ended,
        })
    }

    pub async fn keyframe(&self) -> Result<()> {
        self.send
            .lock()
            .await
            .write_all(&Msg::Keyframe.encode())
            .await?;
        Ok(())
    }

    /// Why the phone ended it, if it did.
    pub fn ended(&self) -> Option<String> {
        self.ended.lock().unwrap().clone()
    }

    pub async fn stop(&self) {
        self.sinks.lock().unwrap().remove(&self.key);
        let mut s = self.send.lock().await;
        let _ = s.write_all(&Msg::Stop.encode()).await;
        let _ = s.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let msgs = vec![
            Msg::Start(CameraStart {
                session: 7,
                lens: Lens::Front,
                width: 1920,
                height: 1080,
                fps: 30,
                codec: Codec::Hevc,
            }),
            Msg::Stop,
            Msg::Keyframe,
            Msg::Started,
            Msg::Refused("busy".into()),
            Msg::Stopped("off".into()),
        ];
        for m in msgs {
            let b = m.encode();
            let len = u32::from_be_bytes(b[1..5].try_into().unwrap()) as usize;
            assert_eq!(len, b.len() - 5);
            assert_eq!(Msg::decode(b[0], &b[5..]), Some(m));
        }
        assert_eq!(Msg::decode(99, &[]), None);
        assert_eq!(Msg::decode(1, &[0; 3]), None);
    }

    #[tokio::test]
    async fn reader_skips_unknown_types() {
        let mut b = vec![99, 0, 0, 0, 2, 1, 2];
        b.extend(Msg::Keyframe.encode());
        let mut r = &b[..];
        assert_eq!(read_msg(&mut r).await.unwrap(), Some(Msg::Keyframe));
        assert_eq!(read_msg(&mut r).await.unwrap(), None);
    }

    fn frame(flags: u8) -> Frame {
        Frame {
            pts_us: 0,
            flags,
            data: vec![0, 0, 0, 1, 0x65],
        }
    }

    #[tokio::test]
    async fn feed_skips_to_a_keyframe_when_backed_up() {
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = asked.clone();
        let feed = CameraFeed::new(move || {
            a.fetch_add(1, Ordering::SeqCst);
        });
        assert!(feed.frame(frame(media::FLAG_CONFIG)));
        assert!(feed.frame(frame(media::FLAG_KEY)));
        assert!(feed.frame(frame(0)));
        // nobody drained it for longer than the limit
        std::thread::sleep(Duration::from_micros(media::MAX_QUEUED_US + 20_000));
        assert!(feed.frame(frame(0))); // triggers the skip and the keyframe request
        assert!(feed.frame(frame(0))); // dropped while skipping
        assert!(feed.frame(frame(media::FLAG_KEY)));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(feed.dropped(), 2);
        // left: the config (kept) and the new keyframe; the stale frames went
        let mut got = vec![];
        feed.close();
        while let Some(Record::Frame(f)) = feed.next().await {
            got.push(f.flags);
        }
        assert_eq!(got, vec![media::FLAG_CONFIG, media::FLAG_KEY]);
        assert!(!feed.frame(frame(0)));
    }

    #[test]
    fn enforce_stops_a_session_whose_desktop_was_removed() {
        let cfg: SharedCamera = Arc::default();
        let stop = Arc::new(Notify::new());
        {
            let mut c = cfg.lock().unwrap();
            c.allowed.insert("a".into());
            c.active = Some(Active {
                peer: "a".into(),
                stop: stop.clone(),
            });
        }
        // no source set: enforce asks it to stop (a stored permit)
        enforce(&cfg);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            tokio::time::timeout(Duration::from_millis(100), stop.notified())
                .await
                .expect("stop was asked")
        });
    }
}
