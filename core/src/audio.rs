//! Phone audio on the computer (`media.audio/1`): what the phone plays, heard on a paired
//! computer, like a Bluetooth speaker but over the Ferry session.
//!
//! The computer opens a bi stream on [`CH_AUDIO`] and sends [`Msg::Start`] with a session id it
//! picked. If the phone allows sound for that computer (off by default per device) and its app
//! can capture (Android asks the person with its own screen-capture prompt), it answers
//! [`Msg::Started`] and opens a uni stream on [`CH_AUDIO`]: `u32 session`, then the audio
//! record format below. The bi stream stays open for [`Msg::Stop`]; the phone sends
//! [`Msg::Stopped`] when it ends on its side. Closing either stream ends it.
//!
//! Control messages: `u8 type`, `u32 length`, payload, big-endian.
//! - 1 Start: `u32 session`, `u32 sample rate`, `u8 channels`
//! - 2 Stop: empty
//! - 16 Started: empty; 17 Refused and 18 Stopped: UTF-8 reason
//!
//! Audio records, after the 4 bytes `FAF1`:
//! - kind 0, format: `u32 sample rate`, `u8 channels`, `u8 encoding` (1 = signed 16-bit
//!   little-endian PCM, interleaved). Sent first and again if it changes.
//! - kind 1, chunk: `u32 length`, `u64 presentation time (µs)`, `length` bytes of samples.
//!
//! Plain PCM: 48 kHz stereo is 1.5 Mbit/s, small next to the screen and camera streams, and every
//! computer can play it without a codec. The phone's queue is bounded by time: when more than
//! [`MAX_QUEUED_US`] of sound is waiting, the oldest goes, so the sound never drifts behind.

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
use crate::node::Node;
use crate::services::{BoxFuture, Service};

/// Channel 0x06: phone audio.
pub const CH_AUDIO: u8 = 0x06;
pub const MAGIC: &[u8; 4] = b"FAF1";
/// Biggest control message (a reason string).
const MAX_MSG: usize = 4096;
/// Biggest chunk of samples (a quarter second of 48 kHz stereo is 48 KB).
pub const MAX_CHUNK: usize = 256 << 10;
/// Sound queued on the phone longer than this is dropped (oldest first).
pub const MAX_QUEUED_US: u64 = 200_000;
/// Encoding 1: signed 16-bit little-endian PCM, interleaved.
pub const PCM_S16LE: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioStart {
    pub session: u32,
    pub sample_rate: u32,
    pub channels: u8,
}

impl Default for AudioStart {
    fn default() -> Self {
        Self {
            session: 0,
            sample_rate: 48_000,
            channels: 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Start(AudioStart),
    Stop,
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
                p.extend(s.sample_rate.to_be_bytes());
                p.push(s.channels);
                1
            }
            Self::Stop => 2,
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
                if p.len() < 9 {
                    return None;
                }
                Self::Start(AudioStart {
                    session: u32::from_be_bytes(p[0..4].try_into().ok()?),
                    sample_rate: u32::from_be_bytes(p[4..8].try_into().ok()?),
                    channels: p[8],
                })
            }
            2 => Self::Stop,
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
        ensure!(len <= MAX_MSG, "audio control message of {len} bytes");
        let mut p = vec![0; len];
        r.read_exact(&mut p).await?;
        if let Some(m) = Msg::decode(head[0], &p) {
            return Ok(Some(m));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub sample_rate: u32,
    pub channels: u8,
    pub encoding: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub pts_us: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    Format(Format),
    Chunk(Chunk),
}

impl Record {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Format(f) => {
                let mut b = vec![0];
                b.extend(f.sample_rate.to_be_bytes());
                b.push(f.channels);
                b.push(f.encoding);
                b
            }
            Self::Chunk(c) => {
                let mut b = Vec::with_capacity(13 + c.data.len());
                b.push(1);
                b.extend((c.data.len() as u32).to_be_bytes());
                b.extend(c.pts_us.to_be_bytes());
                b.extend(&c.data);
                b
            }
        }
    }
}

/// Splits a byte stream (starting with [`MAGIC`]) into records.
#[derive(Default)]
pub struct Reader {
    buf: Vec<u8>,
    magic: bool,
}

impl Reader {
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// The next record; `Ok(None)` = need more bytes.
    pub fn next_record(&mut self) -> Result<Option<Record>> {
        if !self.magic {
            if self.buf.len() < 4 {
                return Ok(None);
            }
            ensure!(&self.buf[..4] == MAGIC, "not an audio stream");
            self.buf.drain(..4);
            self.magic = true;
        }
        let Some(&kind) = self.buf.first() else {
            return Ok(None);
        };
        match kind {
            0 => {
                if self.buf.len() < 7 {
                    return Ok(None);
                }
                let b: Vec<u8> = self.buf.drain(..7).collect();
                let f = Format {
                    sample_rate: u32::from_be_bytes(b[1..5].try_into().unwrap()),
                    channels: b[5],
                    encoding: b[6],
                };
                ensure!(
                    f.encoding == PCM_S16LE,
                    "unknown audio encoding {}",
                    f.encoding
                );
                ensure!(
                    (1..=2).contains(&f.channels) && (8_000..=192_000).contains(&f.sample_rate),
                    "unusable audio format {f:?}"
                );
                Ok(Some(Record::Format(f)))
            }
            1 => {
                if self.buf.len() < 13 {
                    return Ok(None);
                }
                let len = u32::from_be_bytes(self.buf[1..5].try_into().unwrap()) as usize;
                ensure!(len <= MAX_CHUNK, "audio chunk of {len} bytes");
                if self.buf.len() < 13 + len {
                    return Ok(None);
                }
                let pts_us = u64::from_be_bytes(self.buf[5..13].try_into().unwrap());
                let data = self.buf[13..13 + len].to_vec();
                self.buf.drain(..13 + len);
                Ok(Some(Record::Chunk(Chunk { pts_us, data })))
            }
            k => bail!("unknown audio record {k}"),
        }
    }
}

/// The phone app's capture (Android: AudioPlaybackCapture after the person allows it).
pub trait AudioSource: Send + Sync {
    /// Starts capturing and pushing into `feed`. `Err` = refused, with a reason for the
    /// computer ("the person didn't allow it"). May ask the person first; it's called off the
    /// network task, and the computer waits up to a minute for the answer.
    fn start(&self, peer: &str, req: &AudioStart, feed: Arc<AudioFeed>) -> Result<(), String>;
    /// Stops capturing (the session ended).
    fn stop(&self);
}

/// Where the phone's captured sound goes. Bounded by time (see the module doc).
pub struct AudioFeed {
    queue: Mutex<Queue>,
    ready: Notify,
    closed: AtomicBool,
}

#[derive(Default)]
struct Queue {
    items: VecDeque<(Instant, Record)>,
    dropped: u64,
}

impl AudioFeed {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::default(),
            ready: Notify::new(),
            closed: AtomicBool::new(false),
        })
    }

    /// The format, before the first chunk and whenever it changes.
    pub fn format(&self, f: Format) -> bool {
        self.push(Record::Format(f))
    }

    /// Samples. `false` once the session has ended: stop capturing.
    pub fn chunk(&self, c: Chunk) -> bool {
        self.push(Record::Chunk(c))
    }

    fn push(&self, r: Record) -> bool {
        if self.is_closed() {
            return false;
        }
        {
            let mut q = self.queue.lock().unwrap();
            let now = Instant::now();
            // whatever has waited too long is already late: drop it, keep the format
            while let Some((t, Record::Chunk(_))) = q.items.front() {
                if now.duration_since(*t).as_micros() as u64 <= MAX_QUEUED_US {
                    break;
                }
                q.items.pop_front();
                q.dropped += 1;
            }
            q.items.push_back((now, r));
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

    /// Chunks dropped to keep the delay down.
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

/// Phone side: which computers may play its sound, and the app's capture.
#[derive(Default)]
pub struct AudioConfig {
    pub allowed: BTreeSet<String>,
    pub source: Option<Arc<dyn AudioSource>>,
    active: Option<Active>,
}

struct Active {
    peer: String,
    stop: Arc<Notify>,
}

pub type SharedAudio = Arc<Mutex<AudioConfig>>;

/// Ends the running session if its computer is no longer allowed (call after changing `allowed`).
pub fn enforce(cfg: &SharedAudio) {
    let c = cfg.lock().unwrap();
    if let Some(a) = &c.active
        && (!c.allowed.contains(&a.peer) || c.source.is_none())
    {
        a.stop.notify_one();
    }
}

type Sink = Box<dyn FnMut(Record) + Send>;
/// Computer side: open sessions by (phone, session id).
pub type Sinks = Arc<Mutex<HashMap<(String, u32), Sink>>>;

pub(crate) struct AudioService {
    pub config: SharedAudio,
    pub node: Arc<OnceLock<Weak<Node>>>,
    pub sinks: Sinks,
}

impl AudioService {
    async fn serve(&self, peer: &str, send: &mut SendStream, recv: &mut RecvStream) -> Result<()> {
        let Some(Msg::Start(req)) = read_msg(recv).await? else {
            bail!("audio stream didn't start with Start");
        };
        let decided: Result<(Arc<dyn AudioSource>, Arc<Notify>), &str> = {
            let mut c = self.config.lock().unwrap();
            if !c.allowed.contains(peer) {
                Err("Sound isn't turned on for this computer on the phone")
            } else if c.active.is_some() {
                Err("The phone's sound is already playing on another computer")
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
        result
    }

    async fn run(
        &self,
        peer: &str,
        req: AudioStart,
        source: Arc<dyn AudioSource>,
        stop: Arc<Notify>,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<()> {
        let feed = AudioFeed::new();
        // the app may ask the person first, so off the network task
        let started = {
            let (source, peer, feed) = (source.clone(), peer.to_string(), feed.clone());
            tokio::task::spawn_blocking(move || source.start(&peer, &req, feed)).await?
        };
        if let Err(why) = started {
            send.write_all(&Msg::Refused(why).encode()).await?;
            return Ok(());
        }
        let node = self
            .node
            .get()
            .and_then(Weak::upgrade)
            .context("node gone")?;
        let mut out = node.open_uni_on(peer).await?;
        write_prefix(&mut out, CH_AUDIO).await?;
        out.write_all(&req.session.to_be_bytes()).await?;
        out.write_all(MAGIC).await?;
        send.write_all(&Msg::Started.encode()).await?;

        let writer_feed = feed.clone();
        let writer = async move {
            while let Some(r) = writer_feed.next().await {
                out.write_all(&r.encode()).await?;
            }
            out.finish()?;
            anyhow::Ok(())
        };
        tokio::pin!(writer);
        let mut why = None;
        loop {
            tokio::select! {
                m = read_msg(recv) => match m {
                    Ok(Some(Msg::Stop) | None) => break,
                    Ok(Some(_)) => {}
                    Err(e) => { debug!("audio control: {e:#}"); break }
                },
                _ = stop.notified() => {
                    why = Some("Sound was turned off on the phone");
                    break;
                }
                r = &mut writer => {
                    if let Err(e) = r { debug!("audio out: {e:#}"); }
                    if feed.is_closed() { why = Some("The phone stopped sharing its sound"); }
                    break;
                }
            }
        }
        feed.close();
        if let Some(why) = why {
            let _ = send.write_all(&Msg::Stopped(why.into()).encode()).await;
        }
        let _ = send.finish();
        Ok(())
    }
}

impl Service for AudioService {
    fn channel(&self) -> u8 {
        CH_AUDIO
    }

    /// Phone side: a computer asks for the sound.
    fn on_bi(
        self: Arc<Self>,
        peer: String,
        _version: u8,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> BoxFuture {
        Box::pin(async move {
            if let Err(e) = self.serve(&peer, &mut send, &mut recv).await {
                warn!("audio session: {e:#}");
            }
        })
    }

    /// Computer side: the phone's sound for one of our sessions.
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
            let mut reader = Reader::default();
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
                            warn!("audio in: {e:#}");
                            return;
                        }
                    }
                }
            }
        })
    }
}

/// Computer side: the phone's sound playing here.
pub struct AudioSession {
    send: tokio::sync::Mutex<SendStream>,
    key: (String, u32),
    sinks: Sinks,
}

impl AudioSession {
    pub(crate) async fn open(
        node: &Arc<Node>,
        sinks: Sinks,
        peer: &str,
        mut req: AudioStart,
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
            let (mut send, mut recv) = node.open_bi_on(peer, CH_AUDIO).await?;
            write_prefix(&mut send, CH_AUDIO).await?;
            send.write_all(&Msg::Start(req).encode()).await?;
            // the phone may be asking its person first
            match tokio::time::timeout(Duration::from_secs(60), read_msg(&mut recv)).await {
                Ok(Ok(Some(Msg::Started))) => Ok((send, recv)),
                Ok(Ok(Some(Msg::Refused(why)))) => bail!("{why}"),
                Ok(Ok(_)) => bail!("the phone ended the sound session"),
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
        {
            let sinks = sinks.clone();
            let key = key.clone();
            tokio::spawn(async move {
                let why = loop {
                    match read_msg(&mut recv).await {
                        Ok(Some(Msg::Stopped(why))) => break why,
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => break "The phone's sound stopped".to_string(),
                    }
                };
                // a local stop already removed the sink: nobody to tell
                if sinks.lock().unwrap().remove(&key).is_some() {
                    on_end(why);
                }
            });
        }
        Ok(Self {
            send: tokio::sync::Mutex::new(send),
            key,
            sinks,
        })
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
            Msg::Start(AudioStart {
                session: 7,
                sample_rate: 44_100,
                channels: 1,
            }),
            Msg::Stop,
            Msg::Started,
            Msg::Refused("no".into()),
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
        // a long reason is cut on a character boundary
        let long = "é".repeat(MAX_MSG);
        let b = Msg::Stopped(long).encode();
        assert!(b.len() <= 5 + MAX_MSG);
        assert!(matches!(Msg::decode(b[0], &b[5..]), Some(Msg::Stopped(_))));
    }

    #[test]
    fn records_round_trip_in_pieces() {
        let recs = vec![
            Record::Format(Format {
                sample_rate: 48_000,
                channels: 2,
                encoding: PCM_S16LE,
            }),
            Record::Chunk(Chunk {
                pts_us: 10_000,
                data: vec![1, 0, 2, 0, 3, 0, 4, 0],
            }),
            Record::Chunk(Chunk {
                pts_us: 20_000,
                data: vec![],
            }),
        ];
        let mut bytes = MAGIC.to_vec();
        for r in &recs {
            bytes.extend(r.encode());
        }
        let mut rd = Reader::default();
        let mut got = vec![];
        for b in bytes.chunks(3) {
            rd.push(b);
            while let Some(r) = rd.next_record().unwrap() {
                got.push(r);
            }
        }
        assert_eq!(got, recs);
    }

    #[test]
    fn reader_refuses_bad_streams() {
        let mut rd = Reader::default();
        rd.push(b"FMF1");
        assert!(rd.next_record().is_err());
        // unknown encoding
        let mut rd = Reader::default();
        rd.push(MAGIC);
        rd.push(&[0, 0, 0, 0xBB, 0x80, 2, 9]);
        assert!(rd.next_record().is_err());
        // silly sample rate
        let mut rd = Reader::default();
        rd.push(MAGIC);
        rd.push(&[0, 0, 0, 0, 1, 2, 1]);
        assert!(rd.next_record().is_err());
        // oversized chunk
        let mut rd = Reader::default();
        rd.push(MAGIC);
        let mut b = vec![1];
        b.extend(((MAX_CHUNK + 1) as u32).to_be_bytes());
        b.extend([0; 8]);
        rd.push(&b);
        assert!(rd.next_record().is_err());
    }

    #[tokio::test]
    async fn feed_drops_what_waited_too_long() {
        let feed = AudioFeed::new();
        let fmt = Format {
            sample_rate: 48_000,
            channels: 2,
            encoding: PCM_S16LE,
        };
        assert!(feed.format(fmt));
        let c = |pts| Chunk {
            pts_us: pts,
            data: vec![0; 4],
        };
        assert!(feed.chunk(c(0)));
        assert!(feed.chunk(c(1)));
        std::thread::sleep(Duration::from_micros(MAX_QUEUED_US + 20_000));
        assert!(feed.chunk(c(2)));
        assert_eq!(
            feed.dropped(),
            0,
            "the format is never dropped, so nothing went"
        );
        // drain the format: now the stale chunks are at the front and go
        assert_eq!(feed.next().await, Some(Record::Format(fmt)));
        std::thread::sleep(Duration::from_micros(MAX_QUEUED_US + 20_000));
        assert!(feed.chunk(c(3)));
        assert_eq!(feed.dropped(), 3);
        feed.close();
        assert_eq!(feed.next().await, Some(Record::Chunk(c(3))));
        assert_eq!(feed.next().await, None);
        assert!(!feed.chunk(c(4)));
    }

    #[test]
    fn enforce_stops_a_session_whose_computer_was_removed() {
        let cfg: SharedAudio = Arc::default();
        let stop = Arc::new(Notify::new());
        {
            let mut c = cfg.lock().unwrap();
            c.allowed.insert("a".into());
            c.active = Some(Active {
                peer: "a".into(),
                stop: stop.clone(),
            });
        }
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
