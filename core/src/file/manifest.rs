//! File channel v2 (feature `file.manifest/1`, streams at channel version 2): a file is
//! complete or absent, for batches of any size.
//!
//! - The sender hashes every file first and sends one [`Manifest`]; the receiver answers with a
//!   [`ManifestReply`] (accept per entry and a chunk-aligned resume offset, or a refusal for the
//!   whole batch: declined, no space, over this device's limits, busy).
//! - Data moves in chunk frames: `u32` big-endian length, the bytes, the chunk's 32-byte BLAKE3.
//!   The receiver checks every chunk before it writes it, so a partial file only ever holds
//!   verified chunks and a resume restarts at the last good one.
//! - Files under 256 KiB travel together on pack streams, one chunk each, in index order; larger
//!   ones get a stream each from their resume offset. At most 8 data streams are open at once.
//! - Placement: the partial (in `.ferry-partial/v2-<hash>-<size>`, keyed by content so any later batch
//!   with the same file resumes it) is checked against the whole-file hash, fsynced and moved into
//!   place without replacing anything (`name (1).ext`), then the download mark is set, then
//!   [`EntryResult`] goes back. The sender counts a file delivered only on `ok`.
//! - Cancel resets every stream with 0x07 and deletes the batch's partials; pause stops opening
//!   new data streams and keeps partials; partials untouched for 7 days are deleted (T53).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;

use super::{
    Cancel, CancelEntry, Cancelled, Cancels, ERR_CANCELLED, EventSink, FileEvent, PART_WAIT,
    PARTIAL_DIR, Receiver, SendReport, peer_cancelled, place, stopped_by_cancel, transfer_id,
};
use crate::channel::{CH_FILE, read_msg, write_msg, write_prefix_v};
use crate::proto::{
    BatchDone, DataHeader, Entry, EntryReply, EntryResult, FileItem, Manifest, ManifestReply,
    Offer, PackHeader, entry_result::ErrorCode, manifest::Origin, manifest_reply::Refusal,
};
use crate::sanitize;

/// Channel version of file.manifest/1 streams.
pub const VERSION: u8 = 2;
/// Chunk frames carry at most this much; resume offsets are multiples of it.
pub const CHUNK: u64 = 1 << 20;
/// Files below this share pack streams.
pub const PACK_FILE: u64 = 256 << 10;
const PACK_BYTES: u64 = 8 << 20;
const PACK_FILES: usize = 256;
const STREAMS: usize = 8;
const MAX_ENTRIES: usize = 100_000;
const MAX_NAME_LEN: usize = 4096;
/// Partials untouched this long are deleted (T53).
pub const PARTIAL_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Kept free beyond what a batch needs.
const SPACE_MARGIN: u64 = 64 << 20;
/// Stream reset code: the sender couldn't read a file (changed, vanished). Only that stream's
/// entries fail; the batch goes on.
pub const ERR_SOURCE_FAILED: u32 = 0x0a;
const TAG_DATA: u8 = 1;
const TAG_PACK: u8 = 2;
/// v2 partials sit beside v1 ones in `.ferry-partial/`, named by content hash.
const V2_PREFIX: &str = "v2-";

/// Per-sender limits on what one batch may bring (S2, T22). Over them: refused with LIMIT and
/// the stream closed with 0x08.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_files: u64,
    pub max_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_files: MAX_ENTRIES as u64,
            max_bytes: 1 << 40, // 1 TiB
        }
    }
}

/// Free bytes on the volume holding `dir` (None = unknown, don't refuse on it).
pub type FreeSpaceFn = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;
/// Sets the OS download mark on a placed file (quarantine on macOS, Mark of the Web on Windows,
/// user.xdg.origin.url on Linux). Apps install theirs with [`crate::node::Node::set_download_mark`].
pub type MarkFn = Arc<dyn Fn(&Path, &DownloadOrigin) + Send + Sync>;

/// Who a placed file came from, for the download mark.
#[derive(Debug, Clone)]
pub struct DownloadOrigin {
    pub peer_id: String,
    pub origin: Origin,
}

/// Receiver-side policy shared by every batch.
pub(crate) struct Policy {
    pub limits: Mutex<(Limits, HashMap<String, Limits>)>,
    /// Peers whose batches skip the accept callback (per-device "auto-accept" rather than "Ask").
    pub auto_accept: Mutex<HashSet<String>>,
    pub free_space: Mutex<FreeSpaceFn>,
    pub mark: Mutex<Option<MarkFn>>,
    pub batches: Mutex<HashMap<[u8; 16], Arc<Batch>>>,
    /// Content keys that got a private partial, so placing one cleans up the other copies.
    pub privates: Mutex<HashSet<String>>,
    /// Placements in flight (bounds memory held by packed files waiting for disk).
    pub placing: Arc<Semaphore>,
    /// P12: new-phone mode, the old phone whose MIGRATE batches are accepted and imported.
    pub migrate: Mutex<Option<crate::migrate::MigrateTarget>>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            limits: Mutex::default(),
            auto_accept: Mutex::default(),
            free_space: Mutex::new(Arc::new(free_space)),
            mark: Mutex::default(),
            batches: Mutex::default(),
            privates: Mutex::default(),
            placing: Arc::new(Semaphore::new(64)),
            migrate: Mutex::default(),
        }
    }
}

/// Free space via statvfs on Unix; unknown elsewhere for now (Windows lands in P6).
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut p = dir.to_path_buf();
        while !p.exists() {
            p = p.parent()?.to_path_buf();
        }
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: c is a valid NUL-terminated path and st a properly sized out-parameter.
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast)] // the field types differ between platforms
        Some(st.f_bavail as u64 * st.f_frsize as u64)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// A refused batch, as the sender sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused(pub Refusal);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            Refusal::Declined => "declined on the other device",
            Refusal::NoSpace => "not enough free space on the other device",
            Refusal::Limit => "over the other device's limits for this device",
            Refusal::Busy => "the other device is already receiving this batch",
            Refusal::None => "refused",
        })
    }
}

impl std::error::Error for Refused {}

// --- chunk frames ---------------------------------------------------------------------------

async fn write_chunk(s: &mut SendStream, data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len()).context("chunk too large")?;
    s.write_all(&len.to_be_bytes()).await?;
    s.write_all(data).await?;
    s.write_all(blake3::hash(data).as_bytes()).await?;
    Ok(())
}

/// Everything about a received manifest that doesn't need the disk: (batch id, total bytes).
pub(crate) fn check_manifest(m: &Manifest) -> Result<([u8; 16], u64)> {
    let id = transfer_id(&m.batch_id)?;
    ensure!(
        m.entries.len() <= MAX_ENTRIES,
        "manifest has {} entries",
        m.entries.len()
    );
    for (i, e) in m.entries.iter().enumerate() {
        ensure!(e.index as usize == i, "entry {i} has index {}", e.index);
        ensure!(
            e.name.len() <= MAX_NAME_LEN && e.folder.len() <= MAX_NAME_LEN,
            "name too long"
        );
        ensure!(
            e.blake3.is_empty() || e.blake3.len() == 32,
            "bad hash length"
        );
    }
    let total = m.entries.iter().fold(0u64, |a, e| a.saturating_add(e.size));
    Ok((id, total))
}

/// Where a received entry would land, relative to the download folder (fuzzing checks it).
#[cfg(feature = "fuzzing")]
pub(crate) fn relative_dest(e: &Entry) -> std::path::PathBuf {
    let mut p = std::path::PathBuf::new();
    for part in sanitize::folder(&e.folder) {
        p.push(part);
    }
    p.push(sanitize::file_name(&e.name));
    p
}

/// Reads one frame into `buf` (at most `max` bytes) and checks its hash; returns its length.
pub(crate) async fn read_chunk<R: tokio::io::AsyncRead + Unpin>(
    r: &mut R,
    buf: &mut Vec<u8>,
    max: u64,
) -> Result<usize> {
    let len = u64::from(r.read_u32().await.context("read chunk length")?);
    ensure!(
        len <= max.min(CHUNK),
        "chunk of {len} bytes, at most {} allowed",
        max.min(CHUNK)
    );
    let len = len as usize;
    buf.resize(len, 0);
    r.read_exact(buf).await.context("read chunk")?;
    let mut h = [0u8; 32];
    r.read_exact(&mut h).await.context("read chunk hash")?;
    ensure!(blake3::hash(buf).as_bytes() == &h, ChunkMismatch);
    Ok(len)
}

#[derive(Debug)]
struct ChunkMismatch;
impl std::fmt::Display for ChunkMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("chunk BLAKE3 mismatch")
    }
}
impl std::error::Error for ChunkMismatch {}

// --- receiver -------------------------------------------------------------------------------

pub(crate) struct Batch {
    id: [u8; 16],
    peer: String,
    origin: Origin,
    entries: Vec<Entry>,
    slots: Vec<Option<Slot>>,
    cancel: Arc<Cancel>,
    tops: Mutex<HashMap<String, String>>,
    results: mpsc::UnboundedSender<EntryResult>,
    parts_in_use: super::PartsInUse,
}

struct Slot {
    part: PathBuf,
    offset: u64,
    claimed: AtomicBool,
}

impl Drop for Batch {
    fn drop(&mut self) {
        let cancelled = self.cancel.who().is_some();
        let mut parts = self.parts_in_use.lock().unwrap();
        for s in self.slots.iter().flatten() {
            if cancelled {
                let _ = fs::remove_file(&s.part);
            }
            parts.remove(&s.part);
        }
    }
}

struct Registered(Arc<Receiver>, [u8; 16]);
impl Drop for Registered {
    fn drop(&mut self) {
        self.0.policy.batches.lock().unwrap().remove(&self.1);
    }
}

fn result(index: u32, error: ErrorCode, detail: impl Into<String>) -> EntryResult {
    EntryResult {
        index,
        ok: false,
        error: error as i32,
        saved_as: String::new(),
        detail: detail.into(),
    }
}

/// What a failure means for the end screen and for the sender's retry.
fn error_code(e: &anyhow::Error) -> ErrorCode {
    for c in e.chain() {
        if c.downcast_ref::<ChunkMismatch>().is_some() || c.downcast_ref::<HashMismatch>().is_some()
        {
            return ErrorCode::HashMismatch;
        }
        if let Some(io) = c.downcast_ref::<std::io::Error>() {
            if io.kind() == ErrorKind::StorageFull || io.raw_os_error() == Some(28) {
                return ErrorCode::NoSpace;
            }
            return ErrorCode::Io;
        }
    }
    ErrorCode::Io
}

#[derive(Debug)]
struct HashMismatch;
impl std::fmt::Display for HashMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("whole-file BLAKE3 mismatch, partial discarded")
    }
}
impl std::error::Error for HashMismatch {}

impl Receiver {
    fn v2_dir(&self) -> PathBuf {
        self.dest_dir.join(PARTIAL_DIR)
    }

    /// Deletes partial files (both protocols) untouched for [`PARTIAL_MAX_AGE`], except ones a
    /// live transfer holds. Returns how many went.
    pub fn clean_partials(&self, max_age: Duration) -> usize {
        let now = SystemTime::now();
        let busy = self.parts_in_use.lock().unwrap().clone();
        let mut gone = 0;
        {
            let Ok(rd) = fs::read_dir(self.dest_dir.join(PARTIAL_DIR)) else {
                return 0;
            };
            for e in rd.flatten() {
                let p = e.path();
                let Ok(md) = e.metadata() else { continue };
                let old = md
                    .modified()
                    .ok()
                    .and_then(|t| now.duration_since(t).ok())
                    .is_some_and(|age| age > max_age);
                if md.is_file() && old && !busy.contains(&p) && fs::remove_file(&p).is_ok() {
                    gone += 1;
                }
            }
        }
        gone
    }

    /// Handle a file.manifest/1 control stream (prefix already read).
    pub async fn handle_manifest(
        self: Arc<Self>,
        peer: String,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        let m: Manifest = read_msg(&mut recv).await.context("read manifest")?;
        let (id, total) = check_manifest(&m)?;

        // Limits first: no prompt for a batch this device would refuse anyway.
        let limits = {
            let l = self.policy.limits.lock().unwrap();
            l.1.get(&peer).copied().unwrap_or(l.0)
        };
        if m.entries.len() as u64 > limits.max_files || total > limits.max_bytes {
            return self.refuse(&mut send, &recv, Refusal::Limit).await;
        }
        let busy = self.policy.batches.lock().unwrap().contains_key(&id);
        if busy {
            return self.refuse(&mut send, &recv, Refusal::Busy).await;
        }
        let entry = match CancelEntry::new(&self.cancels, id) {
            Ok(e) => e,
            Err(_) => return self.refuse(&mut send, &recv, Refusal::Busy).await,
        };
        (self.events)(FileEvent::Offered {
            transfer_id: id,
            peer: peer.clone(),
            names: m.entries.iter().map(shown).collect(),
            total_bytes: total,
        });

        let auto = self.policy.auto_accept.lock().unwrap().contains(&peer);
        // P12: in new-phone mode for this phone, its MIGRATE batches need no answer, and content
        // already imported (an earlier run, a duplicate) is skipped
        let migrating = (Origin::try_from(m.origin) == Ok(Origin::Migrate))
            .then(|| self.policy.migrate.lock().unwrap().clone())
            .flatten()
            .filter(|t| t.from == peer);
        let in_migration = migrating.is_some();
        let this = self.clone();
        let offer = as_offer(&m);
        let hashes: Vec<String> = m.entries.iter().map(|e| hex::encode(&e.blake3)).collect();
        let accepted = tokio::task::spawn_blocking(move || {
            if let Some(t) = migrating {
                hashes
                    .iter()
                    .map(|h| h.is_empty() || !t.imported.contains(h))
                    .collect()
            } else if auto {
                vec![true; offer.items.len()]
            } else {
                (this.accept)(&offer)
            }
        })
        .await?;
        // a new-phone batch of nothing but duplicates still completes: they're already here
        if !accepted.iter().any(|&a| a) && !m.entries.is_empty() && !in_migration {
            return self.refuse(&mut send, &recv, Refusal::Declined).await;
        }

        let (tx, mut rx) = mpsc::unbounded_channel();
        let this = self.clone();
        let cancel = entry.2.clone();
        let entries = m.entries.clone();
        let peer2 = peer.clone();
        let origin = Origin::try_from(m.origin).unwrap_or(Origin::User);
        let batch = tokio::task::spawn_blocking(move || {
            this.prepare_batch(id, peer2, origin, entries, &accepted, cancel, tx)
        })
        .await??;

        // Free space for what is still to come.
        let need: u64 = (batch.slots.iter().zip(&batch.entries))
            .filter_map(|(s, e)| s.as_ref().map(|s| e.size - s.offset))
            .sum();
        let free = (self.policy.free_space.lock().unwrap().clone())(&self.dest_dir);
        if free.is_some_and(|f| f < need.saturating_add(SPACE_MARGIN)) {
            return self.refuse(&mut send, &recv, Refusal::NoSpace).await;
        }

        self.policy
            .batches
            .lock()
            .unwrap()
            .insert(id, batch.clone());
        let _registered = Registered(self.clone(), id);
        let reply = ManifestReply {
            entries: (batch.slots.iter())
                .map(|s| EntryReply {
                    accepted: s.is_some(),
                    resume_offset: s.as_ref().map_or(0, |s| s.offset),
                })
                .collect(),
            refusal: Refusal::None as i32,
        };
        let replied = write_msg(&mut send, &reply).await;

        let mut pending = batch.slots.iter().flatten().count();
        let (mut ok, mut failed) = (0u32, 0u32);
        let peer_stop = stopped_by_cancel(send.stopped());
        tokio::pin!(peer_stop);
        let r: Result<()> = if let Err(e) = replied {
            Err(e)
        } else {
            loop {
                if pending == 0 {
                    break Ok(());
                }
                tokio::select! {
                    r = rx.recv() => {
                        let Some(r) = r else { break Err(anyhow!("results ended")) };
                        pending -= 1;
                        if r.ok { ok += 1 } else { failed += 1 }
                        if let Err(e) = write_msg(&mut send, &r).await {
                            break Err(e);
                        }
                    }
                    () = batch.cancel.token.cancelled() => break Err(anyhow!("cancelled")),
                    () = &mut peer_stop => break Err(Cancelled { by_peer: true }.into()),
                    // the sender went away: partials stay for a later batch with the same files
                    e = recv.read_u8() => break Err(match e {
                    // a reset with 0x07 is the sender cancelling: keep the error typed
                    Err(io) => anyhow::Error::from(io).context("control stream ended"),
                    Ok(_) => anyhow!("unexpected data on the control stream"),
                }),
                }
            }
        };
        if let Err(e) = &r
            && peer_cancelled(e)
        {
            batch.cancel.trigger(true);
        }
        if let Some(by_peer) = batch.cancel.who() {
            let _ = send.reset(ERR_CANCELLED.into());
            let _ = recv.stop(ERR_CANCELLED.into());
            drop(entry);
            (self.events)(FileEvent::Cancelled {
                transfer_id: id,
                by_peer,
            });
            return Ok(());
        }
        r?;
        write_msg(&mut send, &BatchDone { ok, failed }).await?;
        let _ = send.finish();
        // Let the sender read the last messages before our side of the stream goes away.
        let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
        Ok(())
    }

    async fn refuse(&self, send: &mut SendStream, recv: &RecvStream, why: Refusal) -> Result<()> {
        let _ = recv;
        write_msg(
            send,
            &ManifestReply {
                entries: vec![],
                refusal: why as i32,
            },
        )
        .await?;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
        tracing::info!("refused a batch: {why:?}");
        Ok(())
    }

    /// Picks partials and chunk-aligned resume offsets (truncating anything after the last
    /// whole chunk, which may not be verified). Runs on a blocking thread.
    #[allow(clippy::too_many_arguments)]
    fn prepare_batch(
        &self,
        id: [u8; 16],
        peer: String,
        origin: Origin,
        entries: Vec<Entry>,
        accepted: &[bool],
        cancel: Arc<Cancel>,
        results: mpsc::UnboundedSender<EntryResult>,
    ) -> Result<Arc<Batch>> {
        let dir = self.v2_dir();
        fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let mut slots = Vec::with_capacity(entries.len());
        // one wait for the whole manifest (as in v1): per entry, a big batch could wait for hours
        let deadline = Instant::now() + PART_WAIT;
        let mut mine = HashSet::new();
        for (i, e) in entries.iter().enumerate() {
            if !accepted.get(i).copied().unwrap_or(false) {
                slots.push(None);
                continue;
            }
            let key = if e.blake3.is_empty() {
                format!("{V2_PREFIX}{}-{i}", hex::encode(id)) // streamed: no resume across batches
            } else {
                content_key(e)
            };
            let mut part = dir.join(&key);
            loop {
                let mut parts = self.parts_in_use.lock().unwrap();
                if parts.insert(part.clone()) {
                    break;
                }
                // Held by a batch that may be dying (its sender was killed and reconnected):
                // wait a little, once per manifest, before giving up on resuming it.
                if Instant::now() < deadline && !mine.contains(&part) {
                    drop(parts);
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                // the same content twice (in this batch or a live one): a private partial
                self.policy.privates.lock().unwrap().insert(key.clone());
                part = dir.join(format!("{key}-{}-{i}", hex::encode(&id[..4])));
                let _ = fs::remove_file(&part);
                parts.insert(part.clone());
                break;
            }
            mine.insert(part.clone());
            // Only files that already have a partial are touched here (a batch of 10,000 small
            // files mostly has none).
            let offset = match fs::metadata(&part) {
                Ok(m) => {
                    let held = m.len();
                    let offset = if held <= e.size {
                        held / CHUNK * CHUNK
                    } else {
                        0
                    };
                    let f = fs::OpenOptions::new().write(true).open(&part)?;
                    if held != offset {
                        f.set_len(offset)?;
                    }
                    // the 7-day cleanup measures from the last use
                    let _ = f.set_modified(SystemTime::now());
                    offset
                }
                Err(_) => 0,
            };
            slots.push(Some(Slot {
                part,
                offset,
                claimed: AtomicBool::new(false),
            }));
        }
        Ok(Arc::new(Batch {
            id,
            peer,
            origin,
            entries,
            slots,
            cancel,
            tops: Mutex::default(),
            results,
            parts_in_use: self.parts_in_use.clone(),
        }))
    }

    /// Handle a file.manifest/1 data stream (prefix already read).
    pub async fn handle_manifest_data(self: Arc<Self>, mut recv: RecvStream) -> Result<()> {
        let tag = recv.read_u8().await.context("read data tag")?;
        let (id, jobs): ([u8; 16], Vec<(u32, u64)>) = match tag {
            TAG_DATA => {
                let h: DataHeader = read_msg(&mut recv).await?;
                (transfer_id(&h.transfer_id)?, vec![(h.index, h.offset)])
            }
            TAG_PACK => {
                let h: PackHeader = read_msg(&mut recv).await?;
                ensure!(
                    h.indices.len() <= PACK_FILES,
                    "pack of {} files",
                    h.indices.len()
                );
                (
                    transfer_id(&h.batch_id)?,
                    h.indices.iter().map(|&i| (i, 0)).collect(),
                )
            }
            t => bail!("unknown data tag {t}"),
        };
        let batch = (self.policy.batches.lock().unwrap().get(&id).cloned())
            .context("data for unknown batch")?;
        let mut buf = Vec::new();
        let all: Vec<u32> = jobs.iter().map(|j| j.0).collect();
        for (n, (index, offset)) in jobs.into_iter().enumerate() {
            let i = index as usize;
            let (Some(Some(slot)), Some(e)) = (batch.slots.get(i), batch.entries.get(i)) else {
                bail!("data for unknown or declined entry {index}")
            };
            ensure!(
                offset == slot.offset,
                "entry {index} starts at {offset}, expected {}",
                slot.offset
            );
            ensure!(
                tag == TAG_DATA || e.size < PACK_FILE,
                "entry {index} too large for a pack"
            );
            ensure!(
                !slot.claimed.swap(true, Ordering::SeqCst),
                "second data stream for entry {index}"
            );
            // A packed file is one chunk: keep it in memory and write it with its placement.
            let r = tokio::select! {
                r = async {
                    if tag == TAG_PACK {
                        let n = read_chunk(&mut recv, &mut buf, e.size).await?;
                        ensure!(n as u64 == e.size, "entry {index}: {n} of {} bytes", e.size);
                        Ok(Some(std::mem::take(&mut buf)))
                    } else {
                        self.receive_entry(&batch, index, e, slot, &mut recv, &mut buf).await.map(|()| None)
                    }
                } => r,
                () = batch.cancel.token.cancelled() => Err(anyhow!("cancelled")),
            };
            match r {
                Ok(data) => {
                    // Placement (fsync, hash check, rename) runs beside the next file's bytes.
                    let permit = self.policy.placing.clone().acquire_owned().await?;
                    let (this, b) = (self.clone(), batch.clone());
                    tokio::spawn(async move {
                        let _permit = permit;
                        let (e, slot) = (&b.entries[i], b.slots[i].as_ref().expect("accepted"));
                        let res = this.place_entry(&b, index, e, slot, data).await;
                        let _ = b.results.send(res);
                    });
                }
                Err(err) if peer_cancelled(&err) || batch.cancel.who().is_some() => {
                    if peer_cancelled(&err) {
                        batch.cancel.trigger(true);
                    }
                    let _ = recv.stop(ERR_CANCELLED.into());
                    return Err(err);
                }
                Err(err) => {
                    let code = error_code(&err);
                    if code == ErrorCode::HashMismatch {
                        let _ = fs::remove_file(&slot.part);
                    }
                    (self.events)(FileEvent::Failed {
                        transfer_id: id,
                        index,
                        error: format!("{err:#}"),
                    });
                    let _ = batch.results.send(result(index, code, format!("{err:#}")));
                    // a broken stream can't carry the rest of a pack: those fail too, unclaimed
                    for &rest in &all[n + 1..] {
                        if let Some(Some(s)) = batch.slots.get(rest as usize)
                            && !s.claimed.swap(true, Ordering::SeqCst)
                        {
                            let _ = batch.results.send(result(
                                rest,
                                code,
                                "data stream broke before this file",
                            ));
                        }
                    }
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    /// Verified chunks of one entry, appended to its partial.
    async fn receive_entry(
        &self,
        batch: &Batch,
        index: u32,
        e: &Entry,
        slot: &Slot,
        recv: &mut RecvStream,
        buf: &mut Vec<u8>,
    ) -> Result<()> {
        let mut f = tokio::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&slot.part)
            .await
            .with_context(|| format!("open {}", slot.part.display()))?;
        f.set_len(slot.offset).await?;
        f.seek(std::io::SeekFrom::Start(slot.offset)).await?;
        let mut done = slot.offset;
        let mut progress = super::Progress::new(&self.events, batch.id, index, e.size);
        loop {
            let n = read_chunk(recv, buf, e.size - done).await? as u64;
            f.write_all(buf).await?;
            done += n;
            progress.update(done);
            if done == e.size {
                break;
            }
            ensure!(n > 0, "empty chunk before the end of entry {index}");
        }
        f.flush().await?;
        f.sync_data().await?;
        Ok(())
    }

    /// Whole-file check, then into place, then the download mark.
    async fn place_entry(
        &self,
        batch: &Batch,
        index: u32,
        e: &Entry,
        slot: &Slot,
        data: Option<Vec<u8>>,
    ) -> EntryResult {
        let dir = match super_item_dir(&self.dest_dir, &batch.tops, &e.folder) {
            Ok(d) => d,
            Err(err) => return result(index, ErrorCode::NameRejected, format!("{err:#}")),
        };
        let (part, want) = (slot.part.clone(), e.blake3.clone());
        let name = sanitize::file_name(&e.name);
        let mtime = e.mtime_unix_ms;
        let placed = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
            if let Some(data) = data {
                // a whole small file in memory: check it, then onto disk once
                if !want.is_empty() && blake3::hash(&data).as_bytes()[..] != want[..] {
                    return Err(HashMismatch.into());
                }
                let mut f = fs::File::create(&part)?;
                std::io::Write::write_all(&mut f, &data)?;
                f.sync_data()?;
            } else if !want.is_empty() {
                let mut h = blake3::Hasher::new();
                h.update_reader(fs::File::open(&part)?)?;
                if h.finalize().as_bytes()[..] != want[..] {
                    let _ = fs::remove_file(&part);
                    return Err(HashMismatch.into());
                }
            }
            place(&part, &dir, &name, mtime)
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r);
        match placed {
            Ok(path) => {
                if !e.blake3.is_empty()
                    && self.policy.privates.lock().unwrap().remove(&content_key(e))
                {
                    self.drop_stale_copies(&content_key(e));
                }
                if batch.origin == Origin::Migrate
                    && let Some(t) = self.policy.migrate.lock().unwrap().clone()
                    && t.from == batch.peer
                {
                    let (path, hash) = (path.clone(), hex::encode(&e.blake3));
                    let kind = crate::proto::entry::Kind::try_from(e.kind)
                        .map(crate::migrate::Category::from_kind)
                        .unwrap_or_else(|_| crate::migrate::Category::from_folder(&e.folder));
                    let mtime = e.mtime_unix_ms;
                    tokio::task::spawn_blocking(move || {
                        if (t.import)(&path, kind, mtime) && !hash.is_empty() {
                            let _ = t.imported.add([hash]);
                        }
                    });
                }
                if let Some(mark) = self.policy.mark.lock().unwrap().clone() {
                    mark(
                        &path,
                        &DownloadOrigin {
                            peer_id: batch.peer.clone(),
                            origin: batch.origin,
                        },
                    );
                }
                let saved_as = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                (self.events)(FileEvent::Saved {
                    transfer_id: batch.id,
                    index,
                    path,
                });
                EntryResult {
                    index,
                    ok: true,
                    error: ErrorCode::None as i32,
                    saved_as,
                    detail: String::new(),
                }
            }
            Err(err) => {
                (self.events)(FileEvent::Failed {
                    transfer_id: batch.id,
                    index,
                    error: format!("{err:#}"),
                });
                result(index, error_code(&err), format!("{err:#}"))
            }
        }
    }
}

/// Resume key of an entry with a hash: any later batch with the same file finds it.
fn content_key(e: &Entry) -> String {
    format!("{V2_PREFIX}{}-{}", hex::encode(&e.blake3[..16]), e.size)
}

impl Receiver {
    /// Once a file is placed, other partials of the same content (left by batches that died
    /// while a later one finished it) are no longer worth keeping.
    fn drop_stale_copies(&self, key: &str) {
        let dir = self.v2_dir();
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if e.file_name().to_string_lossy().starts_with(key)
                && !self.parts_in_use.lock().unwrap().contains(&p)
            {
                let _ = fs::remove_file(p);
            }
        }
    }
}

/// The folder an entry goes in, with the same top-folder rule as the v1 receiver: each batch's
/// top folder gets a fresh name, so a second download never mixes into the first.
fn super_item_dir(
    dest: &Path,
    tops: &Mutex<HashMap<String, String>>,
    folder: &str,
) -> Result<PathBuf> {
    let parts = sanitize::folder(folder);
    let Some((top, rest)) = parts.split_first() else {
        return Ok(dest.to_path_buf());
    };
    let mut t = tops.lock().unwrap();
    let mut dir = match t.get(top) {
        Some(made) => dest.join(made),
        None => {
            let made = (0..10_000)
                .map(|n| {
                    if n == 0 {
                        top.clone()
                    } else {
                        sanitize::numbered(top, n)
                    }
                })
                .find(|name| fs::create_dir(dest.join(name)).is_ok())
                .with_context(|| format!("no free folder name for {top}"))?;
            t.insert(top.clone(), made.clone());
            dest.join(made)
        }
    };
    drop(t);
    for p in rest {
        dir.push(p);
    }
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    Ok(dir)
}

fn shown(e: &Entry) -> String {
    let mut parts = sanitize::folder(&e.folder);
    parts.push(sanitize::file_name(&e.name));
    parts.join("/")
}

/// The app's accept callback takes an Offer; a manifest maps onto it one to one.
fn as_offer(m: &Manifest) -> Offer {
    Offer {
        transfer_id: m.batch_id.clone(),
        items: (m.entries.iter())
            .map(|e| FileItem {
                name: e.name.clone(),
                size: e.size,
                mtime_unix_ms: e.mtime_unix_ms,
                folder: e.folder.clone(),
            })
            .collect(),
    }
}

// --- sender ---------------------------------------------------------------------------------

/// One file to send: where it is on disk and the folder and name it gets on the receiver.
#[derive(Debug, Clone)]
pub struct Source {
    pub path: PathBuf,
    pub folder: String,
    pub name: String,
}

/// Expands `files` (paths, optional "folder/name" display names) into sources, walking
/// folders: a folder `DCIM` sends `DCIM/...` with its structure. Hidden entries and symlinks
/// inside folders are skipped.
pub fn sources(files: &[(PathBuf, Option<String>)]) -> Result<Vec<Source>> {
    let mut out = Vec::new();
    for (p, shown_as) in files {
        let md = fs::metadata(p).with_context(|| format!("stat {}", p.display()))?;
        let own = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (folder, name) = match shown_as {
            Some(n) => match n.rsplit_once('/') {
                Some((f, n)) => (f.to_string(), n.to_string()),
                None => (String::new(), n.clone()),
            },
            None => (String::new(), own),
        };
        if md.is_dir() {
            let top = if folder.is_empty() {
                name
            } else {
                format!("{folder}/{name}")
            };
            walk(p, &top, &mut out)?;
        } else {
            out.push(Source {
                path: p.clone(),
                folder,
                name,
            });
        }
        ensure!(out.len() <= MAX_ENTRIES, "more than {MAX_ENTRIES} files");
    }
    Ok(out)
}

fn walk(dir: &Path, folder: &str, out: &mut Vec<Source>) -> Result<()> {
    let mut rd: Vec<_> = fs::read_dir(dir)?.flatten().collect();
    rd.sort_by_key(|e| e.file_name());
    for e in rd {
        let name = e.file_name().to_string_lossy().into_owned();
        let ft = e.file_type()?;
        if name.starts_with('.') || ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            walk(&e.path(), &format!("{folder}/{name}"), out)?;
        } else if ft.is_file() {
            out.push(Source {
                path: e.path(),
                folder: folder.to_string(),
                name,
            });
        }
        ensure!(out.len() <= MAX_ENTRIES, "more than {MAX_ENTRIES} files");
    }
    Ok(())
}

/// Stats and hashes every source (in parallel on blocking threads).
async fn entries(sources: &[Source]) -> Result<Vec<Entry>> {
    let sem = Arc::new(Semaphore::new(4));
    let mut set = JoinSet::new();
    for (i, s) in sources.iter().cloned().enumerate() {
        let sem = sem.clone();
        set.spawn(async move {
            let _p = sem.acquire_owned().await?;
            tokio::task::spawn_blocking(move || -> Result<(usize, Entry)> {
                let f = fs::File::open(&s.path)
                    .with_context(|| format!("open {}", s.path.display()))?;
                let md = f.metadata()?;
                ensure!(md.is_file(), "{}: not a regular file", s.path.display());
                let mut h = blake3::Hasher::new();
                h.update_reader(&f)?;
                let mtime = (md.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
                Ok((
                    i,
                    Entry {
                        index: i as u32,
                        folder: s.folder,
                        name: s.name,
                        size: md.len(),
                        mtime_unix_ms: mtime,
                        blake3: h.finalize().as_bytes().to_vec(),
                        kind: 0,
                    },
                ))
            })
            .await?
        });
    }
    let mut out: Vec<Option<Entry>> = vec![None; sources.len()];
    while let Some(r) = set.join_next().await {
        let (i, e) = r??;
        out[i] = Some(e);
    }
    Ok(out
        .into_iter()
        .map(|e| e.expect("every entry hashed"))
        .collect())
}

/// Pause switch for a live send: while true, no new data stream is opened.
pub type Pause = watch::Receiver<bool>;

/// Sends a batch over file.manifest/1. Same events and cancel switch as the v1 sender.
pub async fn send_batch(
    conn: &Connection,
    files: &[(PathBuf, Option<String>)],
    id: [u8; 16],
    origin: Origin,
    events: EventSink,
    cancels: &Cancels,
    pause: Option<Pause>,
) -> Result<SendReport> {
    let start = Instant::now();
    let srcs = {
        let files = files.to_vec();
        tokio::task::spawn_blocking(move || sources(&files)).await??
    };
    let entry = CancelEntry::new(cancels, id)?;
    let cancel = entry.2.clone();
    let ents = tokio::select! {
        e = entries(&srcs) => e?,
        () = cancel.token.cancelled() => {
            drop(entry);
            (events)(FileEvent::Cancelled { transfer_id: id, by_peer: false });
            return Err(Cancelled { by_peer: false }.into());
        }
    };
    let mut ents = ents;
    if origin == Origin::Migrate {
        // P12: the category is the top folder (`photos/...`); the receiver imports by kind
        for e in &mut ents {
            e.kind = crate::migrate::Category::from_folder(&e.folder).kind() as i32;
        }
    }
    let total = ents.iter().fold(0u64, |a, e| a.saturating_add(e.size));
    (events)(FileEvent::Sending {
        transfer_id: id,
        names: ents.iter().map(shown).collect(),
        total_bytes: total,
    });
    let (mut send, mut recv) = conn.open_bi().await?;
    let mut tasks = JoinSet::new();
    let peer_stop = stopped_by_cancel(send.stopped());
    let ctx = SendCtx {
        conn,
        srcs: &srcs,
        ents: &ents,
        id,
        events: &events,
        cancel: &cancel,
        pause,
    };
    let r = tokio::select! {
        r = ctx.run(origin, total, &mut send, &mut recv, &mut tasks) => r,
        () = cancel.token.cancelled() => Err(anyhow!("cancelled")),
        () = peer_stop => Err(Cancelled { by_peer: true }.into()),
    };
    if let Err(e) = &r
        && peer_cancelled(e)
    {
        cancel.trigger(true);
    }
    if let Some(by_peer) = cancel.who() {
        let _ = send.reset(ERR_CANCELLED.into());
        let _ = recv.stop(ERR_CANCELLED.into());
        while tasks.join_next().await.is_some() {}
        drop(entry);
        (events)(FileEvent::Cancelled {
            transfer_id: id,
            by_peer,
        });
        return Err(Cancelled { by_peer }.into());
    }
    let (files_sent, bytes_sent, failed) = r?;
    Ok(SendReport {
        files_sent,
        bytes_sent,
        elapsed: start.elapsed(),
        failed,
    })
}

struct SendCtx<'a> {
    conn: &'a Connection,
    srcs: &'a [Source],
    ents: &'a [Entry],
    id: [u8; 16],
    events: &'a EventSink,
    cancel: &'a Arc<Cancel>,
    pause: Option<Pause>,
}

enum Job {
    One(u32, u64),
    Pack(Vec<u32>),
}

impl SendCtx<'_> {
    async fn run(
        &self,
        origin: Origin,
        total: u64,
        send: &mut SendStream,
        recv: &mut RecvStream,
        tasks: &mut JoinSet<Result<u64>>,
    ) -> Result<(u32, u64, Vec<(String, String)>)> {
        write_prefix_v(send, CH_FILE, VERSION).await?;
        let m = Manifest {
            batch_id: self.id.to_vec(),
            entries: self.ents.to_vec(),
            total_bytes: total,
            origin: origin as i32,
        };
        write_msg(send, &m).await?;
        let reply: ManifestReply = read_msg(recv).await.context("read manifest reply")?;
        let refusal = Refusal::try_from(reply.refusal).unwrap_or(Refusal::Declined);
        if refusal != Refusal::None {
            return Err(Refused(refusal).into());
        }
        ensure!(
            reply.entries.len() == self.ents.len(),
            "reply has {} entries",
            reply.entries.len()
        );

        // Plan: small whole files in packs (index order), the rest one stream each.
        let mut jobs = Vec::new();
        let mut pack: (Vec<u32>, u64) = (Vec::new(), 0);
        let mut accepted = 0usize;
        for (e, r) in self.ents.iter().zip(&reply.entries) {
            if !r.accepted {
                continue;
            }
            accepted += 1;
            ensure!(
                r.resume_offset <= e.size && r.resume_offset % CHUNK == 0,
                "bad resume offset {} for entry {}",
                r.resume_offset,
                e.index
            );
            if e.size < PACK_FILE && r.resume_offset == 0 {
                if pack.0.len() == PACK_FILES || pack.1 + e.size > PACK_BYTES {
                    jobs.push(Job::Pack(std::mem::take(&mut pack.0)));
                    pack.1 = 0;
                }
                pack.0.push(e.index);
                pack.1 += e.size;
            } else {
                jobs.push(Job::One(e.index, r.resume_offset));
            }
        }
        if !pack.0.is_empty() {
            jobs.push(Job::Pack(pack.0));
        }

        // Results are read by one future for the whole batch (reads aren't cancel-safe);
        // data streams run beside it.
        let read_results = async {
            let mut results: Vec<Option<EntryResult>> = vec![None; self.ents.len()];
            for _ in 0..accepted {
                let r: EntryResult = read_msg(&mut *recv)
                    .await
                    .context("control stream ended with entries unfinished")?;
                let i = r.index as usize;
                ensure!(
                    i < results.len() && results[i].is_none(),
                    "unexpected result for entry {i}"
                );
                if r.ok {
                    (self.events)(FileEvent::Saved {
                        transfer_id: self.id,
                        index: r.index,
                        path: PathBuf::from(&r.saved_as),
                    });
                } else {
                    (self.events)(FileEvent::Failed {
                        transfer_id: self.id,
                        index: r.index,
                        error: describe(&r),
                    });
                }
                results[i] = Some(r);
            }
            let _: BatchDone = read_msg(&mut *recv).await.context("read batch summary")?;
            Ok::<_, anyhow::Error>(results)
        };
        let run_jobs = async {
            let sem = Arc::new(Semaphore::new(STREAMS));
            let mut pause = self.pause.clone();
            let mut bytes = 0u64;
            for job in jobs {
                let permit = loop {
                    if let Some(p) = pause.as_mut() {
                        // paused: open nothing new until continued (or the send ends)
                        while *p.borrow() {
                            if p.changed().await.is_err() {
                                break;
                            }
                        }
                    }
                    let permit = sem.clone().acquire_owned().await?;
                    // paused while waiting for a free stream: wait again rather than start it
                    match &pause {
                        Some(p) if *p.borrow() && p.has_changed().is_ok() => drop(permit),
                        _ => break permit,
                    }
                };
                let (conn, id, events, cancel) = (
                    self.conn.clone(),
                    self.id,
                    self.events.clone(),
                    self.cancel.clone(),
                );
                let files: Vec<(u32, PathBuf, u64)> = match &job {
                    Job::One(i, _) => vec![*i],
                    Job::Pack(ix) => ix.clone(),
                }
                .into_iter()
                .map(|i| {
                    (
                        i,
                        self.srcs[i as usize].path.clone(),
                        self.ents[i as usize].size,
                    )
                })
                .collect();
                tasks.spawn(async move {
                    let _permit = permit;
                    send_job(&conn, id, job, files, &events, &cancel).await
                });
                while let Some(j) = tasks.try_join_next() {
                    bytes += joined(j)?;
                }
            }
            while let Some(j) = tasks.join_next().await {
                bytes += joined(j)?;
            }
            Ok::<_, anyhow::Error>(bytes)
        };
        let (results, bytes) = tokio::try_join!(read_results, run_jobs)?;
        let _ = send.finish();
        let mut ok = 0u32;
        let mut failed = Vec::new();
        for (e, r) in self.ents.iter().zip(&results) {
            match r {
                Some(r) if r.ok => ok += 1,
                Some(r) => failed.push((shown(e), describe(r))),
                None => {} // declined
            }
        }
        Ok((ok, bytes, failed))
    }
}

/// Bytes a data stream sent. A stream that failed (a file changed or vanished) is reported by
/// the receiver as failed entries, so it doesn't fail the batch here.
fn joined(j: std::result::Result<Result<u64>, tokio::task::JoinError>) -> Result<u64> {
    match j? {
        Ok(n) => Ok(n),
        Err(e) if peer_cancelled(&e) => Err(e),
        Err(e) => {
            tracing::debug!("data stream: {e:#}");
            Ok(0)
        }
    }
}

/// An entry's failure in words, for the end screen.
pub fn describe(r: &EntryResult) -> String {
    let what = match ErrorCode::try_from(r.error).unwrap_or(ErrorCode::Io) {
        ErrorCode::NoSpace => "not enough space",
        ErrorCode::Declined => "declined",
        ErrorCode::HashMismatch => "damaged on the way",
        ErrorCode::Io => "couldn't be saved",
        ErrorCode::NameRejected => "name not allowed",
        ErrorCode::Limit => "over the limit",
        ErrorCode::Cancelled => "cancelled",
        ErrorCode::None => "failed",
    };
    if r.detail.is_empty() {
        what.into()
    } else {
        format!("{what} ({})", r.detail)
    }
}

async fn send_job(
    conn: &Connection,
    id: [u8; 16],
    job: Job,
    files: Vec<(u32, PathBuf, u64)>,
    events: &EventSink,
    cancel: &Cancel,
) -> Result<u64> {
    let mut s = conn.open_uni().await?;
    let r = tokio::select! {
        r = write_job(&mut s, id, &job, &files, events) => r,
        () = cancel.token.cancelled() => Err(anyhow!("cancelled")),
    };
    match r {
        Ok(n) => {
            s.finish()?;
            Ok(n)
        }
        Err(e) => {
            let code = if cancel.who().is_some() {
                ERR_CANCELLED
            } else {
                ERR_SOURCE_FAILED
            };
            let _ = s.reset(code.into());
            Err(e)
        }
    }
}

async fn write_job(
    s: &mut SendStream,
    id: [u8; 16],
    job: &Job,
    files: &[(u32, PathBuf, u64)],
    events: &EventSink,
) -> Result<u64> {
    write_prefix_v(s, CH_FILE, VERSION).await?;
    match job {
        Job::One(index, offset) => {
            s.write_all(&[TAG_DATA]).await?;
            write_msg(
                s,
                &DataHeader {
                    transfer_id: id.to_vec(),
                    index: *index,
                    offset: *offset,
                },
            )
            .await?;
            let (_, path, size) = &files[0];
            let mut f = tokio::fs::File::open(path).await?;
            f.seek(std::io::SeekFrom::Start(*offset)).await?;
            let mut buf = vec![0u8; CHUNK.min(size - offset).max(1) as usize];
            let mut done = *offset;
            let mut progress = super::Progress::new(events, id, *index, *size);
            while done < *size {
                let want = (size - done).min(CHUNK) as usize;
                f.read_exact(&mut buf[..want])
                    .await
                    .context("file shrank while sending")?;
                write_chunk(s, &buf[..want]).await?;
                done += want as u64;
                progress.update(done);
            }
            Ok(size - offset)
        }
        Job::Pack(indices) => {
            s.write_all(&[TAG_PACK]).await?;
            write_msg(
                s,
                &PackHeader {
                    batch_id: id.to_vec(),
                    indices: indices.clone(),
                },
            )
            .await?;
            let mut bytes = 0;
            for (_, path, size) in files {
                let p = path.clone();
                let data = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                    let mut v = Vec::new();
                    fs::File::open(&p)?.read_to_end(&mut v)?;
                    Ok(v)
                })
                .await??;
                ensure!(data.len() as u64 == *size, "file changed while sending");
                write_chunk(s, &data).await?;
                bytes += size;
            }
            Ok(bytes)
        }
    }
}

#[cfg(test)]
mod tests;
