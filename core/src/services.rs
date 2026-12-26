//! Service registry (T37): one handler per channel id, so a new channel (media in P11, ...)
//! is one more registration instead of another branch in the session's stream router.
//!
//! The router reads each stream's `[channel][version]` prefix and hands the rest of the stream
//! to the service registered for that channel. Unknown channels are refused per stream with
//! close code 0x03 ([`crate::node::ERR_UNKNOWN_CHANNEL`]); the session stays up, so a newer
//! peer keeps working.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use iroh::endpoint::{RecvStream, SendStream};
use tokio::time::timeout;
use tracing::{debug, warn};

use crate::channel::{CH_EVENTS, CH_FILE, CH_SCREEN, CHANNEL_VERSION, read_msg, read_prefix_any};
use crate::file::Receiver;
use crate::node::{ERR_UNKNOWN_CHANNEL, EventFn, MotionSinks, Screen, ScreenFn, ScreenLive};
use crate::proto::Event;

pub type BoxFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

const PREFIX_TIMEOUT: Duration = Duration::from_secs(10);

/// A channel's handler. Streams arrive with their prefix already read.
pub trait Service: Send + Sync {
    fn channel(&self) -> u8;
    /// Channel versions this service reads; streams with any other version are refused.
    fn versions(&self) -> &'static [u8] {
        &[CHANNEL_VERSION]
    }
    /// A bi stream the peer opened on this channel, at `version`.
    fn on_bi(
        self: Arc<Self>,
        peer: String,
        version: u8,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture {
        let _ = (peer, version);
        Box::pin(refuse_bi(send, recv))
    }
    /// A uni stream the peer opened on this channel, at `version`.
    fn on_uni(self: Arc<Self>, peer: String, version: u8, recv: RecvStream) -> BoxFuture {
        let _ = (peer, version);
        Box::pin(async move {
            refuse_uni(recv);
        })
    }
}

async fn refuse_bi(mut send: SendStream, mut recv: RecvStream) {
    let _ = recv.stop(ERR_UNKNOWN_CHANNEL.into());
    let _ = send.reset(ERR_UNKNOWN_CHANNEL.into());
}

fn refuse_uni(mut recv: RecvStream) {
    let _ = recv.stop(ERR_UNKNOWN_CHANNEL.into());
}

#[derive(Default, Clone)]
pub struct Services(BTreeMap<u8, Arc<dyn Service>>);

impl Services {
    pub fn register(&mut self, s: Arc<dyn Service>) {
        let ch = s.channel();
        assert!(
            self.0.insert(ch, s).is_none(),
            "channel {ch:#04x} registered twice"
        );
    }

    /// Channel ids for `Hello.channels` (control is always there and not a service).
    pub fn channels(&self) -> impl Iterator<Item = u8> + '_ {
        self.0.keys().copied()
    }

    fn get(&self, ch: u8, version: u8) -> Option<Arc<dyn Service>> {
        self.0
            .get(&ch)
            .filter(|s| s.versions().contains(&version))
            .cloned()
    }

    pub(crate) async fn route_bi(&self, peer: String, send: SendStream, mut recv: RecvStream) {
        match timeout(PREFIX_TIMEOUT, read_prefix_any(&mut recv)).await {
            Ok(Ok((ch, v))) if let Some(s) = self.get(ch, v) => s.on_bi(peer, v, send, recv).await,
            other => {
                debug!("refusing bi stream: {other:?}");
                refuse_bi(send, recv).await;
            }
        }
    }

    pub(crate) async fn route_uni(&self, peer: String, mut recv: RecvStream) {
        match timeout(PREFIX_TIMEOUT, read_prefix_any(&mut recv)).await {
            Ok(Ok((ch, v))) if let Some(s) = self.get(ch, v) => s.on_uni(peer, v, recv).await,
            other => {
                debug!("refusing uni stream: {other:?}");
                refuse_uni(recv);
            }
        }
    }
}

/// Channel 0x01: offers on bi streams, file data on uni streams.
pub(crate) struct FileService(pub Arc<Receiver>);

impl Service for FileService {
    fn channel(&self) -> u8 {
        CH_FILE
    }
    fn versions(&self) -> &'static [u8] {
        &[CHANNEL_VERSION, crate::file::manifest::VERSION]
    }
    fn on_bi(
        self: Arc<Self>,
        peer: String,
        version: u8,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture {
        Box::pin(async move {
            let r = if version == CHANNEL_VERSION {
                self.0.clone().handle_control(peer, send, recv).await
            } else {
                self.0.clone().handle_manifest(peer, send, recv).await
            };
            if let Err(e) = r {
                warn!("file control stream: {e:#}");
            }
        })
    }
    fn on_uni(self: Arc<Self>, _peer: String, version: u8, recv: RecvStream) -> BoxFuture {
        Box::pin(async move {
            let r = if version == CHANNEL_VERSION {
                self.0.clone().handle_data(recv).await
            } else {
                self.0.clone().handle_manifest_data(recv).await
            };
            if let Err(e) = r {
                warn!("file data stream: {e:#}");
            }
        })
    }
}

/// Channel 0x02: Events on uni streams. A peer without `events.ordered/1` sends one Event per
/// stream; with it, one long-lived stream per direction carries them all in order. The reader
/// is the same for both: Events until the stream ends.
pub(crate) struct EventService(pub EventFn);

impl Service for EventService {
    fn channel(&self) -> u8 {
        CH_EVENTS
    }
    fn on_uni(self: Arc<Self>, peer: String, _v: u8, mut recv: RecvStream) -> BoxFuture {
        Box::pin(async move {
            loop {
                match read_msg::<_, Event>(&mut recv).await {
                    // an Event without a kind is a variant this version doesn't know: ignore it
                    Ok(ev) if ev.kind.is_some() => (self.0)(peer.clone(), ev),
                    Ok(_) => {}
                    // clean end of stream (one-event streams, or the session closing)
                    Err(e) if is_eof(&e) => break,
                    Err(e) if e.downcast_ref::<prost::DecodeError>().is_some() => {
                        warn!("event stream: {e:#}");
                        break;
                    }
                    // the session ended under a long-lived stream
                    Err(e) => {
                        debug!("event stream ended: {e:#}");
                        break;
                    }
                }
            }
        })
    }
}

fn is_eof(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::UnexpectedEof)
    })
}

/// Channel 0x03: Share Cursor (FSP1) on one bi stream; the app takes it from here.
pub(crate) struct ScreenService {
    pub on_screen: ScreenFn,
    pub live: Arc<AtomicUsize>,
    pub motion: MotionSinks,
}

impl Service for ScreenService {
    fn channel(&self) -> u8 {
        CH_SCREEN
    }
    /// 1: FSP1 (phones), 2: FSP2 (P9, with motion datagrams).
    fn versions(&self) -> &'static [u8] {
        &[CHANNEL_VERSION, crate::fsp2::CHANNEL_VERSION]
    }
    fn on_bi(
        self: Arc<Self>,
        peer: String,
        version: u8,
        send: SendStream,
        recv: RecvStream,
    ) -> BoxFuture {
        Box::pin(async move {
            let motion = (version == crate::fsp2::CHANNEL_VERSION).then(|| {
                // the newest FSP2 session takes the peer's datagrams
                let (tx, rx) = tokio::sync::mpsc::channel(256);
                self.motion.lock().unwrap().insert(peer.clone(), tx);
                rx
            });
            (self.on_screen)(
                peer,
                Screen {
                    send,
                    recv,
                    live: ScreenLive::new(&self.live),
                    version,
                    motion,
                },
            );
        })
    }
}
