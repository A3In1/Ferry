//! Cross-system check: one process plays the phone, another the computer, each built for and run
//! on its own system (Android emulator, iPhone simulator, Windows, Mac, Linux). Every feature's
//! protocol is driven between them over a real connection; the apps' own screens are not.
//!
//! ```text
//! interop phone    --dir D [--port P] [--platform android|ios]
//!     prints `READY id=<id> port=<port> code=<8 digits> ticket=<ticket>` (also in D/ready.txt)
//! interop computer --dir D --ready <that line or D/ready.txt> --addr ip:port [--reach ip]
//!     --addr: where this side reaches the phone; --reach: the IP the phone reaches this side at
//!     prints one line per check and exits 1 if any failed
//! ```
//! The computer steers the phone with clipboard texts that start with `interop:`; the phone
//! answers with `interop-report:` texts and sends every other event straight back.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use ferry_core::audio::{AudioFeed, AudioSource, AudioStart, Chunk, Format, PCM_S16LE};
use ferry_core::camera::{CameraFeed, CameraSource, CameraStart};
use ferry_core::drop::DropEvent;
use ferry_core::file::FileEvent;
use ferry_core::fsp2::{self, Action, Edge, Injector, SourceEvent, SourceLink};
use ferry_core::media::{Codec, FLAG_CONFIG, Frame, Header};
use ferry_core::migrate::{Category, MigrateItem, ReportBuilder};
use ferry_core::node::{DeviceInfo, Node, NodeConfig};
use ferry_core::pairing::Ticket;
use ferry_core::proto::{self, Event, event::Kind};
use prost::Message;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use tokio::sync::mpsc;

const CMD: &str = "interop:";
const REPORT: &str = "interop-report:";
const WAIT: Duration = Duration::from_secs(20);
/// SubjectPublicKeyInfo header of an uncompressed P-256 key (Android's `getEncoded()`).
const P256_SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn clip(text: &str) -> Event {
    Event {
        kind: Some(Kind::Clipboard(proto::Clipboard { text: text.into() })),
    }
}

fn clip_text(ev: &Event) -> Option<&str> {
    match &ev.kind {
        Some(Kind::Clipboard(c)) => Some(&c.text),
        _ => None,
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn base_config(dir: &Path, name: &str, port: u16) -> NodeConfig {
    NodeConfig {
        data_dir: dir.join("data"),
        device_name: name.into(),
        download_dir: dir.join("dl"),
        accept: Arc::new(|o| vec![true; o.items.len()]),
        events: Arc::new(|_| {}),
        confirm_pairing: Arc::new(|_| Box::pin(async { true })),
        on_screen: Arc::new(|_, _| {}),
        on_event: Arc::new(|_, _| {}),
        device: DeviceInfo {
            port,
            ..Default::default()
        },
        key_store: None,
        notices: Arc::new(|_| {}),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let args: Vec<String> = std::env::args().collect();
    let dir = PathBuf::from(arg(&args, "--dir").context("--dir")?);
    std::fs::create_dir_all(&dir)?;
    match args.get(1).map(String::as_str) {
        Some("phone") => phone(&dir, &args).await,
        Some("computer") => computer(&dir, &args).await,
        _ => bail!("interop phone|computer --dir D ..."),
    }
}

// ---------------------------------------------------------------- phone side

/// Records what the cursor (computer → phone) did, and says so once a click and a key arrived.
struct PhoneTarget {
    acts: Mutex<Vec<Action>>,
    done: mpsc::UnboundedSender<()>,
}

impl Injector for PhoneTarget {
    fn size(&self) -> (u32, u32) {
        (1080, 2400)
    }
    fn act(&self, a: &Action) {
        let mut acts = self.acts.lock().unwrap();
        acts.push(a.clone());
        let clicked = acts.iter().any(|a| matches!(a, Action::Button { .. }));
        if clicked && matches!(a, Action::Key { down: false, .. }) {
            let _ = self.done.send(());
        }
    }
}

struct FakeCamera(Mutex<Option<Arc<CameraFeed>>>);

impl CameraSource for FakeCamera {
    fn start(&self, _peer: &str, req: &CameraStart, feed: Arc<CameraFeed>) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(feed.clone());
        let (w, h) = (req.width, req.height);
        std::thread::spawn(move || {
            feed.header(Header {
                codec: Codec::H264,
                width: w,
                height: h,
                fps: 30,
                rotation: 90,
            });
            let mut pts = 0u64;
            let mut flags = FLAG_CONFIG;
            while feed.frame(Frame {
                pts_us: pts,
                flags,
                data: vec![0, 0, 0, 1, 0x65, pts as u8],
            }) {
                flags = 0;
                pts += 33_000;
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Ok(())
    }
    fn stop(&self) {
        if let Some(f) = self.0.lock().unwrap().take() {
            f.close();
        }
    }
    fn keyframe(&self) {}
}

struct FakeCapture(Mutex<Option<Arc<AudioFeed>>>);

impl AudioSource for FakeCapture {
    fn start(&self, _peer: &str, req: &AudioStart, feed: Arc<AudioFeed>) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(feed.clone());
        let (rate, ch) = (req.sample_rate, req.channels);
        std::thread::spawn(move || {
            feed.format(Format {
                sample_rate: rate,
                channels: ch,
                encoding: PCM_S16LE,
            });
            let per_10ms = (rate as usize / 100) * ch as usize * 2;
            let mut pts = 0u64;
            while feed.chunk(Chunk {
                pts_us: pts,
                data: vec![0; per_10ms],
            }) {
                pts += 10_000;
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Ok(())
    }
    fn stop(&self) {
        if let Some(f) = self.0.lock().unwrap().take() {
            f.close();
        }
    }
}

struct Phone {
    node: OnceLock<Arc<Node>>,
    dir: PathBuf,
    unlock_key: Mutex<Option<EcdsaKeyPair>>,
    quit: mpsc::UnboundedSender<()>,
}

impl Phone {
    fn node(&self) -> Arc<Node> {
        self.node.get().expect("started").clone()
    }

    async fn report(&self, peer: &str, text: String) {
        if let Err(e) = self.node().send_event(peer, &clip(&text)).await {
            eprintln!("report failed: {e:#}");
        }
    }

    async fn on_event(self: Arc<Self>, peer: String, ev: Event) {
        if let Some(cmd) = clip_text(&ev).and_then(|t| t.strip_prefix(CMD)) {
            let cmd = cmd.to_string();
            if cmd == "quit" {
                let _ = self.quit.send(());
                return;
            }
            let r = self.command(&peer, &cmd).await;
            let word = cmd.split(' ').next().unwrap_or_default().to_string();
            let text = match r {
                Ok(detail) => format!("{REPORT}{word} ok {detail}"),
                Err(e) => format!("{REPORT}{word} failed {e:#}"),
            };
            self.report(&peer, text).await;
            return;
        }
        if let Some(Kind::UnlockRequest(r)) = &ev.kind {
            let answer = self.answer_unlock(&peer, r);
            let ev = Event {
                kind: Some(Kind::UnlockAnswer(answer)),
            };
            let _ = self.node().send_event(&peer, &ev).await;
            return;
        }
        // everything else goes straight back: both systems encode and decode every event
        if let Err(e) = self.node().send_event(&peer, &ev).await {
            eprintln!("echo failed: {e:#}");
        }
    }

    fn answer_unlock(&self, computer: &str, r: &proto::UnlockRequest) -> proto::UnlockAnswer {
        let key = self.unlock_key.lock().unwrap();
        let Some(key) = key.as_ref() else {
            return proto::UnlockAnswer {
                challenge: r.challenge.clone(),
                ok: false,
                signature: vec![],
                detail: "not enrolled".into(),
            };
        };
        let m = ferry_core::unlock::message(
            computer,
            &self.node().device_id(),
            &r.account,
            &r.challenge,
            r.time_ms,
        );
        let sig = key.sign(&SystemRandom::new(), &m).expect("sign");
        proto::UnlockAnswer {
            challenge: r.challenge.clone(),
            ok: true,
            signature: sig.as_ref().to_vec(),
            detail: String::new(),
        }
    }

    async fn command(&self, peer: &str, cmd: &str) -> Result<String> {
        let node = self.node();
        let mut words = cmd.split(' ');
        match words.next().unwrap_or_default() {
            "allow" => {
                node.set_camera_peers(vec![peer.to_string()]);
                node.set_audio_peers(vec![peer.to_string()]);
                Ok(String::new())
            }
            "drop" => {
                let addrs: Vec<SocketAddr> = words
                    .next()
                    .unwrap_or_default()
                    .split(',')
                    .filter_map(|a| a.parse().ok())
                    .collect();
                let file = self.dir.join("nearby photo.jpg");
                std::fs::write(&file, vec![7u8; 300_000])?;
                let saved = node.send_drop(peer, addrs, &[file]).await?;
                Ok(saved.join(","))
            }
            "migrate" => {
                let out = self.dir.join("export");
                std::fs::create_dir_all(&out)?;
                let photo = out.join("IMG_0001.HEIC");
                std::fs::write(&photo, b"heic bytes")?;
                let vcf = out.join("contacts.vcf");
                std::fs::write(&vcf, b"BEGIN:VCARD\r\nFN:Ana\r\nEND:VCARD\r\n")?;
                let items = vec![
                    MigrateItem {
                        id: "asset-1".into(),
                        category: Category::Photos,
                        path: photo,
                        name: "IMG_0001.HEIC".into(),
                    },
                    MigrateItem {
                        id: "contacts".into(),
                        category: Category::Contacts,
                        path: vcf,
                        name: "contacts.vcf".into(),
                    },
                ];
                node.migrate_reset(peer)?;
                let sent = node.send_migrate(peer, &items).await?;
                ensure!(sent.failed.is_empty(), "failed: {:?}", sent.failed);
                let mut r = ReportBuilder::default();
                r.moved(Category::Photos, 1, 10);
                node.send_migrate_report(peer, r.finish(true, "android", "ios"))
                    .await?;
                Ok(sent.arrived.join(","))
            }
            "unlock-enroll" => {
                let rng = SystemRandom::new();
                let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
                    .map_err(|_| anyhow!("keygen"))?;
                let key =
                    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                        .map_err(|_| anyhow!("key"))?;
                let mut spki = P256_SPKI_PREFIX.to_vec();
                spki.extend_from_slice(key.public_key().as_ref());
                *self.unlock_key.lock().unwrap() = Some(key);
                let ev = Event {
                    kind: Some(Kind::UnlockEnroll(proto::UnlockEnroll { public_key: spki })),
                };
                node.send_event(peer, &ev).await?;
                Ok(String::new())
            }
            "remote" => {
                // the phone as a touchpad and keyboard for the computer
                let (tx, mut events) = mpsc::unbounded_channel();
                let link = SourceLink::connect(&node, peer, tx).await?;
                link.cross(Edge::Left, 0.5);
                match tokio::time::timeout(WAIT, events.recv()).await {
                    Ok(Some(SourceEvent::CrossAcked { .. })) => {}
                    other => bail!("no cross ack: {other:?}"),
                }
                for _ in 0..5 {
                    link.motion(20.0, 5.0);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                link.button(1, true);
                link.button(1, false);
                link.key(0x04, true, 0);
                link.key(0x04, false, 0);
                tokio::time::sleep(Duration::from_millis(500)).await;
                Ok(format!("{}x{}", link.target_size.0, link.target_size.1))
            }
            other => bail!("unknown command {other}"),
        }
    }
}

async fn phone(dir: &Path, args: &[String]) -> Result<()> {
    let port: u16 = arg(args, "--port").map_or(Ok(0), |p| p.parse())?;
    let platform = arg(args, "--platform").unwrap_or_else(|| "android".into());
    let (quit_tx, mut quit_rx) = mpsc::unbounded_channel();
    let me = Arc::new(Phone {
        node: OnceLock::new(),
        dir: dir.to_path_buf(),
        unlock_key: Mutex::new(None),
        quit: quit_tx,
    });
    let (cursor_tx, mut cursor_rx) = mpsc::unbounded_channel();
    let target = Arc::new(PhoneTarget {
        acts: Mutex::default(),
        done: cursor_tx,
    });
    let mut cfg = base_config(dir, &format!("interop {platform} phone"), port);
    let offers: Arc<Mutex<HashMap<[u8; 16], String>>> = Arc::default();
    let (p, o) = (me.clone(), offers.clone());
    let rt = tokio::runtime::Handle::current();
    let rt2 = rt.clone();
    cfg.events = Arc::new(move |e| match e {
        FileEvent::Offered {
            transfer_id, peer, ..
        } => {
            o.lock().unwrap().insert(transfer_id, peer);
        }
        FileEvent::Saved {
            transfer_id, path, ..
        } => {
            let Some(peer) = o.lock().unwrap().get(&transfer_id).cloned() else {
                return;
            };
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let node = p.node();
            // every received file goes back as echo-<name>: both directions, same bytes
            rt.spawn(async move {
                let files = [(path, Some(format!("echo-{name}")))];
                if let Err(e) = node.send_named(&peer, &files, None).await {
                    eprintln!("file echo failed: {e:#}");
                }
            });
        }
        _ => {}
    });
    let p = me.clone();
    cfg.on_event = Arc::new(move |peer, ev| {
        rt2.spawn(p.clone().on_event(peer, ev));
    });
    let t = target.clone();
    cfg.on_screen = Arc::new(move |_peer, screen| {
        let t = t.clone();
        tokio::spawn(async move {
            if screen.version == fsp2::CHANNEL_VERSION {
                let _ = fsp2::serve_target(screen, t, true).await;
            }
        });
    });
    let node = Node::start(cfg).await?;
    node.set_platform(&platform, "interop");
    node.set_camera_source(Some(Arc::new(FakeCamera(Mutex::default()))));
    node.set_audio_source(Some(Arc::new(FakeCapture(Mutex::default()))));
    me.node.set(node.clone()).ok();

    // the cursor check: once a click and a key arrived, say so to the computer that sent them
    let p = me.clone();
    tokio::spawn(async move {
        while cursor_rx.recv().await.is_some() {
            for peer in p.node().peers() {
                p.report(&peer.id, format!("{REPORT}cursor ok")).await;
            }
        }
    });

    let code = node.start_pairing_code();
    let ticket = node.new_pairing_ticket()?;
    let line = format!(
        "READY id={} port={} code={} ticket={}",
        node.device_id(),
        node.port(),
        code,
        ticket
    );
    std::fs::write(dir.join("ready.txt"), &line)?;
    println!("{line}");
    // `--pair-from FILE`: the computer can't dial in (an emulator's network), so this side
    // starts each pairing from the lines the computer writes there
    if let Some(file) = arg(args, "--pair-from") {
        let node = node.clone();
        tokio::spawn(async move {
            let mut done = 0;
            loop {
                let text = std::fs::read_to_string(&file).unwrap_or_default();
                let lines: Vec<String> = text.lines().map(String::from).collect();
                for l in lines.iter().skip(done) {
                    let w: Vec<&str> = l.split_whitespace().collect();
                    let r = match w.as_slice() {
                        ["code", id, addr, code] => match addr.parse() {
                            Ok(a) => node.pair_with_code(id, vec![a], code).await,
                            Err(e) => Err(anyhow!("{e}")),
                        },
                        ["ticket", t] => {
                            node.pair_with_ticket(t, Arc::new(|_| Box::pin(async { true })))
                                .await
                        }
                        _ => Err(anyhow!("can't read {l}")),
                    };
                    // open the session from this side too: the computer can't dial in
                    let r = match r {
                        Ok(p) => node.check_in(&p.id).await,
                        Err(e) => Err(e),
                    };
                    println!("pairing from the computer's line: {r:?}");
                }
                done = done.max(lines.len());
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        });
    }
    tokio::select! {
        _ = quit_rx.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    node.shutdown().await;
    Ok(())
}

// ---------------------------------------------------------------- computer side

#[derive(Default)]
struct ComputerTarget(Mutex<Vec<Action>>);

impl Injector for ComputerTarget {
    fn size(&self) -> (u32, u32) {
        (1920, 1080)
    }
    fn act(&self, a: &Action) {
        self.0.lock().unwrap().push(a.clone());
    }
}

struct Computer {
    node: Arc<Node>,
    phone: String,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<(String, Event)>>,
    /// Events that arrived while another was awaited.
    backlog: Mutex<Vec<Event>>,
    saved: tokio::sync::Mutex<mpsc::UnboundedReceiver<PathBuf>>,
    reach: Vec<SocketAddr>,
    target: Arc<ComputerTarget>,
    drops: tokio::sync::Mutex<mpsc::UnboundedReceiver<DropEvent>>,
    imported: Arc<Mutex<Vec<Category>>>,
}

impl Computer {
    /// The next event from the phone that `want` accepts; others wait for a later call.
    async fn next_event<T>(&self, mut want: impl FnMut(&Event) -> Option<T>) -> Result<T> {
        let mut rx = self.events.lock().await;
        let mut backlog = self.backlog.lock().unwrap().split_off(0);
        let found = backlog.iter().position(|ev| want(ev).is_some());
        if let Some(i) = found {
            let ev = backlog.remove(i);
            *self.backlog.lock().unwrap() = backlog;
            return Ok(want(&ev).unwrap());
        }
        *self.backlog.lock().unwrap() = backlog;
        let end = Instant::now() + WAIT;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let (_, ev) = tokio::time::timeout(left, rx.recv())
                .await
                .context("timed out")?
                .context("closed")?;
            match want(&ev) {
                Some(t) => return Ok(t),
                None => self.backlog.lock().unwrap().push(ev),
            }
        }
    }

    /// Sends `interop:<cmd>` and waits for the phone's report.
    async fn command(&self, cmd: &str) -> Result<String> {
        let word = cmd.split(' ').next().unwrap().to_string();
        self.node
            .send_event(&self.phone, &clip(&format!("{CMD}{cmd}")))
            .await?;
        let prefix = format!("{REPORT}{word} ");
        let r = self
            .next_event(|ev| clip_text(ev).and_then(|t| t.strip_prefix(&prefix).map(String::from)))
            .await?;
        match r.strip_prefix("ok") {
            Some(detail) => Ok(detail.trim().to_string()),
            None => bail!("the phone says: {r}"),
        }
    }

    async fn events_both_ways(&self) -> Result<String> {
        let kinds = event_kinds();
        let mut n = 0;
        for (field, ev) in &kinds {
            // the phone answers these instead of echoing them
            if matches!(ev.kind, Some(Kind::UnlockRequest(_))) {
                continue;
            }
            let want = ev.encode_to_vec();
            self.node
                .send_event(&self.phone, ev)
                .await
                .with_context(|| format!("send event {field}"))?;
            self.next_event(|got| (got.encode_to_vec() == want).then_some(()))
                .await
                .with_context(|| format!("event {field} didn't come back"))?;
            n += 1;
        }
        Ok(format!("{n} event kinds"))
    }

    async fn files_both_ways(&self, dir: &Path) -> Result<String> {
        let out = dir.join("send");
        std::fs::create_dir_all(&out)?;
        let mut big = vec![0u8; 24 << 20];
        for (i, b) in big.iter_mut().enumerate() {
            *b = (i.wrapping_mul(2654435761) >> 13) as u8;
        }
        let files = [
            ("small.txt", b"hello from the computer\n".to_vec()),
            ("Ünïcødé 名前 😀.txt", "ünïcødé".as_bytes().to_vec()),
            ("big.bin", big),
        ];
        let mut want = HashMap::new();
        let mut paths = vec![];
        for (name, bytes) in &files {
            let p = out.join(name);
            std::fs::write(&p, bytes)?;
            want.insert(blake3::hash(bytes), name.to_string());
            paths.push(p);
        }
        let report = self.node.send_files(&self.phone, &paths).await?;
        ensure!(report.failed.is_empty(), "failed: {:?}", report.failed);
        let mut rx = self.saved.lock().await;
        let end = Instant::now() + Duration::from_secs(60);
        while !want.is_empty() {
            let left = end.saturating_duration_since(Instant::now());
            let p = tokio::time::timeout(left, rx.recv())
                .await
                .with_context(|| format!("not back: {:?}", want.values()))?
                .context("closed")?;
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            let bytes = std::fs::read(&p).with_context(|| format!("read {}", p.display()))?;
            let h = blake3::hash(&bytes);
            match want.remove(&h) {
                Some(orig) => ensure!(name.starts_with("echo-"), "{orig} came back as {name}"),
                None => bail!("{name} came back with other bytes"),
            }
        }
        Ok(format!("{} files, 24 MiB", files.len()))
    }

    async fn camera(&self) -> Result<String> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let req = CameraStart {
            width: 1280,
            height: 720,
            ..Default::default()
        };
        let s = self
            .node
            .open_camera(
                &self.phone,
                req,
                move |r| {
                    let _ = tx.send(r);
                },
                |_| {},
            )
            .await?;
        let mut frames = 0;
        let mut header = None;
        while frames < 10 {
            match tokio::time::timeout(WAIT, rx.recv()).await? {
                Some(ferry_core::media::Record::Header(h)) => header = Some(h),
                Some(ferry_core::media::Record::Frame(_)) => frames += 1,
                None => bail!("ended"),
            }
        }
        s.stop().await;
        let h = header.context("no header")?;
        ensure!((h.width, h.height) == (1280, 720), "{h:?}");
        Ok(format!("{frames} frames"))
    }

    async fn sound(&self) -> Result<String> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let s = self
            .node
            .open_audio(
                &self.phone,
                AudioStart::default(),
                move |r| {
                    let _ = tx.send(r);
                },
                |_| {},
            )
            .await?;
        let mut chunks = 0;
        let mut format = None;
        while chunks < 10 {
            match tokio::time::timeout(WAIT, rx.recv()).await? {
                Some(ferry_core::audio::Record::Format(f)) => format = Some(f),
                Some(ferry_core::audio::Record::Chunk(_)) => chunks += 1,
                None => bail!("ended"),
            }
        }
        s.stop().await;
        let f = format.context("no format")?;
        Ok(format!("{chunks} chunks at {} Hz", f.sample_rate))
    }

    async fn cursor(&self) -> Result<String> {
        let (tx, mut events) = mpsc::unbounded_channel();
        let link = SourceLink::connect(&self.node, &self.phone, tx).await?;
        link.cross(Edge::Left, 0.5);
        match tokio::time::timeout(WAIT, events.recv()).await? {
            Some(SourceEvent::CrossAcked { .. }) => {}
            other => bail!("no cross ack: {other:?}"),
        }
        for _ in 0..5 {
            link.motion(20.0, 5.0);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        link.button(1, true);
        link.button(1, false);
        link.key(0x04, true, 0);
        link.key(0x04, false, 0);
        let prefix = format!("{REPORT}cursor ");
        let r = self
            .next_event(|ev| clip_text(ev).and_then(|t| t.strip_prefix(&prefix).map(String::from)))
            .await?;
        ensure!(r.starts_with("ok"), "{r}");
        Ok(format!(
            "phone screen {}x{}",
            link.target_size.0, link.target_size.1
        ))
    }

    async fn remote(&self) -> Result<String> {
        let size = self.command("remote").await?;
        let acts = self.target.0.lock().unwrap().clone();
        ensure!(
            acts.iter().any(|a| matches!(a, Action::Button { .. })),
            "no click: {acts:?}"
        );
        ensure!(
            acts.iter().any(|a| matches!(
                a,
                Action::Key {
                    hid_usage: 0x04,
                    ..
                }
            )),
            "no key: {acts:?}"
        );
        Ok(format!("{} actions on {size}", acts.len()))
    }

    async fn share_nearby(&self) -> Result<String> {
        self.node.open_drop().await?;
        let addrs: Vec<String> = self.reach.iter().map(|a| a.to_string()).collect();
        let saved = self.command(&format!("drop {}", addrs.join(","))).await?;
        let mut rx = self.drops.lock().await;
        loop {
            match tokio::time::timeout(WAIT, rx.recv())
                .await?
                .context("closed")?
            {
                DropEvent::Saved { path, .. } => {
                    ensure!(std::fs::read(&path)?.len() == 300_000, "size");
                    break;
                }
                DropEvent::Failed { error, .. } => bail!("{error}"),
                _ => {}
            }
        }
        self.node.close_drop();
        Ok(format!("saved as {saved}"))
    }

    async fn migrate(&self) -> Result<String> {
        let rec = self.imported.clone();
        self.node.set_migrate_from(
            Some(&self.phone),
            Arc::new(move |_p: &Path, c, _ms| {
                rec.lock().unwrap().push(c);
                true
            }),
        )?;
        let arrived = self.command("migrate").await?;
        let report = self
            .next_event(|ev| match &ev.kind {
                Some(Kind::MigrateReport(r)) => Some(r.clone()),
                _ => None,
            })
            .await?;
        ensure!(report.finished, "{report:?}");
        for _ in 0..100 {
            if self.imported.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let got = self.imported.lock().unwrap().clone();
        ensure!(
            got.contains(&Category::Photos) && got.contains(&Category::Contacts),
            "imported {got:?}"
        );
        self.node.set_migrate_from(None, Arc::new(|_, _, _| true))?;
        Ok(format!("arrived {arrived}"))
    }

    async fn unlock(&self) -> Result<String> {
        self.command("unlock-enroll").await?;
        let key = self
            .next_event(|ev| match &ev.kind {
                Some(Kind::UnlockEnroll(e)) => Some(e.public_key.clone()),
                _ => None,
            })
            .await?;
        let code = ferry_core::unlock::code(&key);
        let t0 = Instant::now();
        let mono = |t: Instant| t.duration_since(t0).as_millis() as u64 + 1;
        let mut gate =
            ferry_core::unlock::Gate::new(&self.node.device_id(), &self.phone, key, mono(t0));
        let req = gate
            .start("interop-user", true, mono(Instant::now()), now_ms())
            .map_err(|r| anyhow!("{}", r.text()))?;
        let ev = Event {
            kind: Some(Kind::UnlockRequest(proto::UnlockRequest {
                challenge: req.challenge.clone(),
                account: req.account.clone(),
                time_ms: req.time_ms,
            })),
        };
        self.node.send_event(&self.phone, &ev).await?;
        let a = self
            .next_event(|ev| match &ev.kind {
                Some(Kind::UnlockAnswer(a)) => Some(a.clone()),
                _ => None,
            })
            .await?;
        gate.finish(
            &a.challenge,
            a.ok,
            &a.signature,
            &a.detail,
            true,
            mono(Instant::now()),
        )
        .map_err(|r| anyhow!("{}", r.text()))?;
        Ok(format!("key {code}"))
    }
}

/// One `Event` of every kind, from the shared test vectors (one example of every message).
fn event_kinds() -> Vec<(u32, Event)> {
    let proto_src = include_str!("../../proto/proto/ferry.proto");
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("../../testvectors/proto.json")).unwrap();
    let mut hex_of = HashMap::new();
    for c in vectors["cases"].as_array().unwrap() {
        hex_of.insert(
            c["message"].as_str().unwrap().to_string(),
            c["hex"].as_str().unwrap().to_string(),
        );
    }
    let body = proto_src
        .split("message Event {")
        .nth(1)
        .unwrap()
        .split("\n}")
        .next()
        .unwrap();
    let mut out = vec![];
    for line in body.lines() {
        let line = line.split("//").next().unwrap().trim();
        let parts: Vec<&str> = line.split_whitespace().collect();
        // `MessageType field_name = N;`
        if parts.len() == 4 && parts[2] == "=" {
            let field: u32 = parts[3].trim_end_matches(';').parse().unwrap();
            let msg = hex::decode(&hex_of[parts[0]]).unwrap();
            // the oneof field: tag (field, length-delimited), length, message bytes
            let mut bytes = vec![];
            prost::encoding::encode_key(
                field,
                prost::encoding::WireType::LengthDelimited,
                &mut bytes,
            );
            prost::encoding::encode_varint(msg.len() as u64, &mut bytes);
            bytes.extend_from_slice(&msg);
            let ev = Event::decode(&bytes[..]).unwrap();
            assert!(ev.kind.is_some(), "field {field}");
            out.push((field, ev));
        }
    }
    out
}

async fn computer(dir: &Path, args: &[String]) -> Result<()> {
    let ready = arg(args, "--ready").context("--ready")?;
    let ready = if Path::new(&ready).exists() {
        std::fs::read_to_string(&ready)?
    } else {
        ready
    };
    let field = |k: &str| -> Result<String> {
        ready
            .split_whitespace()
            .find_map(|w| w.strip_prefix(&format!("{k}=")).map(String::from))
            .with_context(|| format!("{k}= missing in {ready}"))
    };
    let phone_id = field("id")?;
    let code = field("code")?;
    let ticket = field("ticket")?;
    let addrs: Vec<SocketAddr> = arg(args, "--addr")
        .context("--addr")?
        .split(',')
        .map(|a| a.parse())
        .collect::<Result<_, _>>()?;
    let reach: Option<IpAddr> = arg(args, "--reach").map(|a| a.parse()).transpose()?;
    // `--handoff FILE`: the phone half can't be dialed (an emulator's network); write the
    // pairing requests to FILE (the phone's `--pair-from`) and let the phone dial this side
    let handoff: Option<(PathBuf, IpAddr)> = match arg(args, "--handoff") {
        Some(f) => Some((PathBuf::from(f), reach.context("--handoff needs --reach")?)),
        None => None,
    };

    // INTEROP_SKIP=word,word leaves out checks whose name contains a word (for debugging)
    let skip: Vec<String> = std::env::var("INTEROP_SKIP")
        .unwrap_or_default()
        .split(',')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let skipped = |name: &str| skip.iter().any(|w| name.to_lowercase().contains(w));
    let mut results: Vec<(&str, Result<String>)> = vec![];

    // 1. Pairing with a typed code (a separate computer identity, so the QR pairing is fresh)
    let code_dir = dir.join("code-pc");
    let code_pc = Node::start(base_config(&code_dir, "interop code computer", 0)).await?;
    let r = match &handoff {
        // the phone types the code this side shows
        Some((file, ip)) => {
            let code = code_pc.start_pairing_code();
            let line = format!(
                "code {} {} {code}",
                code_pc.device_id(),
                SocketAddr::new(*ip, code_pc.port())
            );
            hand_over(file, &line)?;
            paired_by_phone(&code_pc, &phone_id).await
        }
        None => code_pc
            .pair_with_code(&phone_id, addrs.clone(), &code)
            .await
            .map(|p| format!("paired with {}", p.name)),
    };
    results.push(("Pair with a typed code", r));
    code_pc.shutdown().await;

    // 2. The main computer pairs by QR ticket
    let (etx, erx) = mpsc::unbounded_channel();
    let (stx, srx) = mpsc::unbounded_channel();
    let (dtx, drx) = mpsc::unbounded_channel();
    let target = Arc::new(ComputerTarget::default());
    let mut cfg = base_config(&dir.join("pc"), "interop computer", 0);
    cfg.on_event = Arc::new(move |peer, ev| {
        let _ = etx.send((peer, ev));
    });
    // the sender hears Saved too (with the receiver's name): count only what we received
    let incoming: Arc<Mutex<Vec<[u8; 16]>>> = Arc::default();
    cfg.events = Arc::new(move |e| match e {
        FileEvent::Offered { transfer_id, .. } => incoming.lock().unwrap().push(transfer_id),
        FileEvent::Saved {
            transfer_id, path, ..
        } if incoming.lock().unwrap().contains(&transfer_id) => {
            let _ = stx.send(path);
        }
        _ => {}
    });
    let t = target.clone();
    cfg.on_screen = Arc::new(move |_peer, screen| {
        let t = t.clone();
        tokio::spawn(async move {
            if screen.version == fsp2::CHANNEL_VERSION {
                let _ = fsp2::serve_target(screen, t, true).await;
            }
        });
    });
    let node = Node::start(cfg).await?;
    node.set_drop_handler(
        Arc::new(|_offer| Box::pin(async { true })),
        Arc::new(move |e| {
            let _ = dtx.send(e);
        }),
    );
    let r = match &handoff {
        // the phone scans this side's QR code
        Some((file, ip)) => {
            let mut t: Ticket = node.new_pairing_ticket()?.parse()?;
            t.addrs = vec![SocketAddr::new(*ip, node.port())];
            hand_over(file, &format!("ticket {t}"))?;
            paired_by_phone(&node, &phone_id).await
        }
        None => {
            let mut t: Ticket = ticket.parse()?;
            t.addrs = addrs.clone();
            node.pair_with_ticket(&t.to_string(), Arc::new(|_| Box::pin(async { true })))
                .await
                .map(|p| format!("paired with {}", p.name))
        }
    };
    let paired = r.is_ok();
    results.push(("Pair by QR code", r));
    if !paired {
        return finish(results);
    }
    let reach = match reach {
        Some(ip) => vec![SocketAddr::new(ip, node.port())],
        None => node.local_addrs(),
    };
    let c = Computer {
        node,
        phone: phone_id,
        events: tokio::sync::Mutex::new(erx),
        backlog: Mutex::default(),
        saved: tokio::sync::Mutex::new(srx),
        reach,
        target,
        drops: tokio::sync::Mutex::new(drx),
        imported: Arc::default(),
    };

    macro_rules! check {
        ($name:expr, $run:expr) => {
            if !skipped($name) {
                results.push(($name, $run.await));
            }
        };
    }
    check!(
        "Every event kind, both ways (notifications, texts, calls, media, battery, ring, DND, links, clipboard, files list, Wi-Fi, commands, hotspot, photos, unlock)",
        c.events_both_ways()
    );
    check!("Files both ways", c.files_both_ways(dir));
    let allowed = c.command("allow").await;
    let ok = allowed.is_ok();
    results.push(("Turn camera and sound on for this computer", allowed));
    if ok {
        check!("Phone as camera", c.camera());
        check!("Phone sound on the computer", c.sound());
    }
    check!("Share the cursor onto the phone", c.cursor());
    check!("Phone as a remote", c.remote());
    check!("Share with anyone nearby", c.share_nearby());
    check!(
        "Move to a new phone (this side as the new one)",
        c.migrate()
    );
    check!("Unlock with the phone", c.unlock());
    let _ = c
        .node
        .send_event(&c.phone, &clip(&format!("{CMD}quit")))
        .await;
    c.node.shutdown().await;
    finish(results)
}

fn hand_over(file: &Path, line: &str) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?;
    writeln!(f, "{line}")?;
    Ok(())
}

/// Waits until the phone, dialing in, has paired with `node`.
async fn paired_by_phone(node: &Node, phone: &str) -> Result<String> {
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        if let Some(p) = node.peers().into_iter().find(|p| p.id == phone) {
            return Ok(format!("{} paired from the phone's side", p.name));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!("the phone didn't pair within 60 s")
}

fn finish(results: Vec<(&str, Result<String>)>) -> Result<()> {
    let mut failed = 0;
    for (name, r) in &results {
        match r {
            Ok(d) => println!("PASS  {name}: {d}"),
            Err(e) => {
                failed += 1;
                println!("FAIL  {name}: {e:#}");
            }
        }
    }
    if failed > 0 {
        bail!("{failed} of {} checks failed", results.len());
    }
    println!("all {} checks passed", results.len());
    Ok(())
}
