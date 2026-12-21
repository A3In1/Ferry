//! FSP2 (`screen.fsp2/1`, P9): one mouse and keyboard across computers, with no lag or stuck keys.
//!
//! Carrier: a CH_SCREEN bi stream with channel version 2, plus QUIC datagrams on the same session.
//! The *source* is the computer whose mouse and keyboard are used; the *target* is where the
//! pointer went. Both directions of the stream start with [`MAGIC`], then frames of
//! `u8 type, u32 length (big-endian), payload`; unknown types are skipped.
//!
//! - Motion goes in datagrams (`[CH_SCREEN, 2, 0x30, epoch, seq, dx, dy]`): `dx`/`dy` are the
//!   *total* movement since the crossing, in the target's normalised coordinates (1.0 = its whole
//!   width or height). The newest `seq` wins, so a lost datagram loses nothing.
//! - Everything else is on the ordered stream: CROSS starts a new epoch, buttons carry the
//!   motion they follow (fencing), keys and scrolls, a HEARTBEAT every 200 ms and RELEASE_ALL.
//!   Messages from an old epoch are dropped. After 3 missed heartbeats the target releases every
//!   key and button it holds (T32, T51).
//! - The target sends RETURN when the pointer goes back out through the edge it came in by.
//!
//! The state machines ([`Source`], [`Target`]) are pure and tested here; [`serve_target`] and
//! [`SourceLink`] run them over a session.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::sync::mpsc;

use crate::channel::CH_SCREEN;

/// Both directions of the stream start with these bytes.
pub const MAGIC: &[u8; 4] = b"FSP2";
/// CH_SCREEN channel version for FSP2 (FSP1 stays on version 1).
pub const CHANNEL_VERSION: u8 = 2;
/// Datagram type for motion.
pub const MOTION: u8 = 0x30;
/// Motion datagram size: prefix (2), type, epoch, seq, dx, dy.
pub const MOTION_LEN: usize = 3 + 4 + 4 + 4 + 4;
/// The source sends a heartbeat this often while the pointer is across.
pub const HEARTBEAT: Duration = Duration::from_millis(200);
/// Missed heartbeats before the target releases everything.
pub const MISSED_HEARTBEATS: u32 = 3;
/// The source batches motion this long (newest total wins).
pub const BATCH: Duration = Duration::from_millis(1);
/// Largest frame payload accepted.
pub const MAX_FRAME: usize = 64 * 1024;

const T_INFO: u8 = 0x01;
const T_END: u8 = 0x03;
const T_CROSS: u8 = 0x40;
const T_CROSS_ACK: u8 = 0x41;
const T_BUTTON: u8 = 0x42;
const T_KEY: u8 = 0x43;
const T_SCROLL: u8 = 0x44;
const T_HEARTBEAT: u8 = 0x45;
const T_RELEASE_ALL: u8 = 0x46;
const T_RETURN: u8 = 0x47;
const T_DROP_FILE: u8 = 0x48;

/// An edge of the *target's* screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Left = 0,
    Right = 1,
    Top = 2,
    Bottom = 3,
}

impl Edge {
    fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Left,
            1 => Self::Right,
            2 => Self::Top,
            3 => Self::Bottom,
            _ => return None,
        })
    }

    /// The point on this edge at `fraction` along it (0 = top or left end).
    pub fn point(self, fraction: f32) -> (f32, f32) {
        let f = fraction.clamp(0.0, 1.0);
        match self {
            Self::Left => (0.0, f),
            Self::Right => (1.0, f),
            Self::Top => (f, 0.0),
            Self::Bottom => (f, 1.0),
        }
    }

    /// The facing edge on the other screen (leaving through my right = entering through its left).
    pub fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }
}

/// Mouse buttons on the wire.
pub const BUTTON_LEFT: u8 = 1;
pub const BUTTON_RIGHT: u8 = 2;
pub const BUTTON_MIDDLE: u8 = 3;
pub const BUTTON_BACK: u8 = 4;
pub const BUTTON_FORWARD: u8 = 5;

/// End reasons (as in FSP1).
pub const END_NORMAL: u8 = 0;
pub const END_NOT_ALLOWED: u8 = 3;

/// A stream message.
#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    /// Target → source, first: the target's desktop in pixels (the source scales its moves).
    Info {
        width: u32,
        height: u32,
    },
    /// The pointer enters the target through `edge` at `fraction` along it; a new epoch.
    Cross {
        epoch: u32,
        edge: Edge,
        fraction: f32,
    },
    CrossAck {
        epoch: u32,
    },
    /// Fenced to motion `motion_seq`, whose totals it carries, so it lands where the user clicked.
    /// Buttons: [`BUTTON_LEFT`], [`BUTTON_RIGHT`], [`BUTTON_MIDDLE`], [`BUTTON_BACK`], [`BUTTON_FORWARD`].
    Button {
        epoch: u32,
        motion_seq: u32,
        dx: f32,
        dy: f32,
        button: u8,
        down: bool,
    },
    /// USB HID usage (keyboard page 0x07), modifiers as HID bits (bit0 left ctrl … bit7 right GUI).
    Key {
        epoch: u32,
        hid_usage: u16,
        down: bool,
        modifiers: u8,
    },
    /// Wheel lines (+dy = up), `flags` bit0 continuous (trackpad), bit1 end.
    Scroll {
        epoch: u32,
        dx: f32,
        dy: f32,
        flags: u8,
    },
    Heartbeat {
        epoch: u32,
    },
    ReleaseAll {
        epoch: u32,
    },
    /// Target → source: the pointer went back out through `edge` (the target's) at `fraction`.
    Return {
        epoch: u32,
        edge: Edge,
        fraction: f32,
    },
    /// A file dragged across the edge: the file batch `batch_id` (origin DRAG) opens on arrival.
    DropFile {
        epoch: u32,
        batch_id: [u8; 16],
    },
    /// Either side: the session is over (`END_NOT_ALLOWED`: remote input is off for this device).
    End {
        reason: u8,
        detail: String,
    },
}

impl Msg {
    /// One frame: type, u32 length, payload.
    pub fn encode(&self) -> Vec<u8> {
        let mut p = Vec::with_capacity(24);
        let t = match self {
            Self::Info { width, height } => {
                p.extend(width.to_be_bytes());
                p.extend(height.to_be_bytes());
                T_INFO
            }
            Self::Cross {
                epoch,
                edge,
                fraction,
            } => {
                p.extend(epoch.to_be_bytes());
                p.push(*edge as u8);
                p.extend(fraction.to_be_bytes());
                T_CROSS
            }
            Self::CrossAck { epoch } => {
                p.extend(epoch.to_be_bytes());
                T_CROSS_ACK
            }
            Self::Button {
                epoch,
                motion_seq,
                dx,
                dy,
                button,
                down,
            } => {
                p.extend(epoch.to_be_bytes());
                p.extend(motion_seq.to_be_bytes());
                p.push(*button);
                p.push(*down as u8);
                p.extend(dx.to_be_bytes());
                p.extend(dy.to_be_bytes());
                T_BUTTON
            }
            Self::Key {
                epoch,
                hid_usage,
                down,
                modifiers,
            } => {
                p.extend(epoch.to_be_bytes());
                p.extend(hid_usage.to_be_bytes());
                p.push(*down as u8);
                p.push(*modifiers);
                T_KEY
            }
            Self::Scroll {
                epoch,
                dx,
                dy,
                flags,
            } => {
                p.extend(epoch.to_be_bytes());
                p.extend(dx.to_be_bytes());
                p.extend(dy.to_be_bytes());
                p.push(*flags);
                T_SCROLL
            }
            Self::Heartbeat { epoch } => {
                p.extend(epoch.to_be_bytes());
                T_HEARTBEAT
            }
            Self::ReleaseAll { epoch } => {
                p.extend(epoch.to_be_bytes());
                T_RELEASE_ALL
            }
            Self::Return {
                epoch,
                edge,
                fraction,
            } => {
                p.extend(epoch.to_be_bytes());
                p.push(*edge as u8);
                p.extend(fraction.to_be_bytes());
                T_RETURN
            }
            Self::DropFile { epoch, batch_id } => {
                p.extend(epoch.to_be_bytes());
                p.extend(batch_id);
                T_DROP_FILE
            }
            Self::End { reason, detail } => {
                p.push(*reason);
                p.extend(detail.as_bytes());
                T_END
            }
        };
        let mut out = Vec::with_capacity(5 + p.len());
        out.push(t);
        out.extend((p.len() as u32).to_be_bytes());
        out.extend(p);
        out
    }

    /// Decodes one payload; `None` for unknown types or short payloads (trailing bytes ignored).
    pub fn decode(t: u8, p: &[u8]) -> Option<Self> {
        let mut r = Reader(p);
        Some(match t {
            T_INFO => Self::Info {
                width: r.u32()?,
                height: r.u32()?,
            },
            T_CROSS => Self::Cross {
                epoch: r.u32()?,
                edge: Edge::from_u8(r.u8()?)?,
                fraction: r.f32()?,
            },
            T_CROSS_ACK => Self::CrossAck { epoch: r.u32()? },
            T_BUTTON => {
                let (epoch, motion_seq, button, down) = (r.u32()?, r.u32()?, r.u8()?, r.u8()?);
                Self::Button {
                    epoch,
                    motion_seq,
                    button,
                    down: down != 0,
                    dx: r.f32()?,
                    dy: r.f32()?,
                }
            }
            T_KEY => Self::Key {
                epoch: r.u32()?,
                hid_usage: r.u16()?,
                down: r.u8()? != 0,
                modifiers: r.u8()?,
            },
            T_SCROLL => Self::Scroll {
                epoch: r.u32()?,
                dx: r.f32()?,
                dy: r.f32()?,
                flags: r.u8()?,
            },
            T_HEARTBEAT => Self::Heartbeat { epoch: r.u32()? },
            T_RELEASE_ALL => Self::ReleaseAll { epoch: r.u32()? },
            T_RETURN => Self::Return {
                epoch: r.u32()?,
                edge: Edge::from_u8(r.u8()?)?,
                fraction: r.f32()?,
            },
            T_DROP_FILE => Self::DropFile {
                epoch: r.u32()?,
                batch_id: r.bytes(16)?.try_into().ok()?,
            },
            T_END => Self::End {
                reason: r.u8()?,
                detail: String::from_utf8_lossy(r.0).into_owned(),
            },
            _ => return None,
        })
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn bytes(&mut self, n: usize) -> Option<&[u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.bytes(1)?[0])
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.bytes(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_be_bytes(self.bytes(4)?.try_into().ok()?)).filter(|v| v.is_finite())
    }
}

/// Splits stream bytes into messages (after the magic).
#[derive(Default)]
pub struct Decoder {
    buf: Vec<u8>,
    magic: bool,
}

impl Decoder {
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// The next known message; `Ok(None)` = need more bytes. Unknown types are skipped.
    pub fn next_msg(&mut self) -> Result<Option<Msg>> {
        loop {
            if !self.magic {
                if self.buf.len() < MAGIC.len() {
                    return Ok(None);
                }
                if &self.buf[..4] != MAGIC {
                    bail!("not an FSP2 stream");
                }
                self.buf.drain(..4);
                self.magic = true;
            }
            if self.buf.len() < 5 {
                return Ok(None);
            }
            let t = self.buf[0];
            let len = u32::from_be_bytes(self.buf[1..5].try_into().unwrap()) as usize;
            if len > MAX_FRAME {
                bail!("FSP2 frame of {len} bytes");
            }
            if self.buf.len() < 5 + len {
                return Ok(None);
            }
            let frame: Vec<u8> = self.buf.drain(..5 + len).collect();
            if let Some(m) = Msg::decode(t, &frame[5..]) {
                return Ok(Some(m));
            }
        }
    }
}

/// A motion datagram's content.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    pub epoch: u32,
    pub seq: u32,
    pub dx: f32,
    pub dy: f32,
}

impl Motion {
    pub fn encode(&self) -> [u8; MOTION_LEN] {
        let mut b = [0u8; MOTION_LEN];
        b[0] = CH_SCREEN;
        b[1] = CHANNEL_VERSION;
        b[2] = MOTION;
        b[3..7].copy_from_slice(&self.epoch.to_be_bytes());
        b[7..11].copy_from_slice(&self.seq.to_be_bytes());
        b[11..15].copy_from_slice(&self.dx.to_be_bytes());
        b[15..19].copy_from_slice(&self.dy.to_be_bytes());
        b
    }

    /// A motion datagram, prefix included; `None` for anything else.
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < MOTION_LEN || b[..3] != [CH_SCREEN, CHANNEL_VERSION, MOTION] {
            return None;
        }
        let m = Self {
            epoch: u32::from_be_bytes(b[3..7].try_into().ok()?),
            seq: u32::from_be_bytes(b[7..11].try_into().ok()?),
            dx: f32::from_be_bytes(b[11..15].try_into().ok()?),
            dy: f32::from_be_bytes(b[15..19].try_into().ok()?),
        };
        (m.dx.is_finite() && m.dy.is_finite()).then_some(m)
    }
}

/// What the target does (an injector carries it out), or a message back to the source.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// The pointer arrived (show it here) at normalised `x`, `y`.
    Enter {
        x: f32,
        y: f32,
    },
    MoveTo {
        x: f32,
        y: f32,
    },
    Button {
        button: u8,
        down: bool,
    },
    Key {
        hid_usage: u16,
        down: bool,
        modifiers: u8,
    },
    Scroll {
        dx: f32,
        dy: f32,
        flags: u8,
    },
    /// The pointer left (back to the source, or the source went quiet).
    Leave,
    Send(Msg),
}

/// The target's side.
#[derive(Debug)]
pub struct Target {
    epoch: u32,
    active: bool,
    edge: Edge,
    origin: (f32, f32),
    seq: u32,
    pos: (f32, f32),
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
    heard: Instant,
}

impl Default for Target {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

impl Target {
    pub fn new(now: Instant) -> Self {
        Self {
            epoch: 0,
            active: false,
            edge: Edge::Left,
            origin: (0.0, 0.0),
            seq: 0,
            pos: (0.0, 0.0),
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            heard: now,
        }
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// Keys held here now (pressed by the source and not yet released).
    pub fn held_keys(&self) -> Vec<u16> {
        self.keys.iter().copied().collect()
    }

    pub fn on_msg(&mut self, m: Msg, now: Instant) -> Vec<Action> {
        match m {
            Msg::Cross {
                epoch,
                edge,
                fraction,
            } if epoch > self.epoch => {
                let mut out = self.release();
                self.epoch = epoch;
                self.active = true;
                self.edge = edge;
                self.origin = edge.point(fraction);
                self.pos = self.origin;
                self.seq = 0;
                self.heard = now;
                out.push(Action::Enter {
                    x: self.pos.0,
                    y: self.pos.1,
                });
                out.push(Action::Send(Msg::CrossAck { epoch }));
                out
            }
            Msg::End { .. } => {
                let mut out = self.release();
                if self.active {
                    self.active = false;
                    out.push(Action::Leave);
                }
                out
            }
            _ if !self.active || m.epoch() != Some(self.epoch) => Vec::new(), // stale or idle
            Msg::Heartbeat { .. } => {
                self.heard = now;
                Vec::new()
            }
            Msg::ReleaseAll { .. } => {
                self.heard = now;
                self.release()
            }
            Msg::Button {
                motion_seq,
                dx,
                dy,
                button,
                down,
                ..
            } => {
                self.heard = now;
                let at = self.place(dx, dy);
                let mut out = Vec::new();
                if motion_seq >= self.seq {
                    // the move it follows may still be in flight: apply it first
                    if let Some(ret) = self.move_to(motion_seq, dx, dy) {
                        return ret;
                    }
                    out.push(Action::MoveTo {
                        x: self.pos.0,
                        y: self.pos.1,
                    });
                    out.push(self.button(button, down));
                } else {
                    // newer moves already landed: click where it was pressed, then come back
                    out.push(Action::MoveTo { x: at.0, y: at.1 });
                    out.push(self.button(button, down));
                    out.push(Action::MoveTo {
                        x: self.pos.0,
                        y: self.pos.1,
                    });
                }
                out
            }
            Msg::Key {
                hid_usage,
                down,
                modifiers,
                ..
            } => {
                self.heard = now;
                if down {
                    self.keys.insert(hid_usage);
                } else {
                    self.keys.remove(&hid_usage);
                }
                vec![Action::Key {
                    hid_usage,
                    down,
                    modifiers,
                }]
            }
            Msg::Scroll { dx, dy, flags, .. } => {
                self.heard = now;
                vec![Action::Scroll { dx, dy, flags }]
            }
            _ => Vec::new(), // CrossAck, Return, Info, DropFile: not for the target
        }
    }

    pub fn on_motion(&mut self, m: Motion, now: Instant) -> Vec<Action> {
        if !self.active || m.epoch != self.epoch || m.seq <= self.seq {
            return Vec::new(); // stale epoch or older than what landed (newest wins)
        }
        self.heard = now;
        if let Some(ret) = self.move_to(m.seq, m.dx, m.dy) {
            return ret;
        }
        vec![Action::MoveTo {
            x: self.pos.0,
            y: self.pos.1,
        }]
    }

    /// After [`MISSED_HEARTBEATS`] heartbeats of silence: release everything and stop.
    pub fn tick(&mut self, now: Instant) -> Vec<Action> {
        if self.active && now.duration_since(self.heard) > HEARTBEAT * MISSED_HEARTBEATS {
            let mut out = self.release();
            self.active = false;
            out.push(Action::Leave);
            return out;
        }
        Vec::new()
    }

    fn place(&self, dx: f32, dy: f32) -> (f32, f32) {
        (
            (self.origin.0 + dx).clamp(0.0, 1.0),
            (self.origin.1 + dy).clamp(0.0, 1.0),
        )
    }

    /// Moves to the totals of `seq`; `Some` when that took the pointer back out of its edge.
    fn move_to(&mut self, seq: u32, dx: f32, dy: f32) -> Option<Vec<Action>> {
        self.seq = seq;
        let raw = (self.origin.0 + dx, self.origin.1 + dy);
        let back = match self.edge {
            Edge::Left => raw.0 < 0.0,
            Edge::Right => raw.0 > 1.0,
            Edge::Top => raw.1 < 0.0,
            Edge::Bottom => raw.1 > 1.0,
        };
        self.pos = self.place(dx, dy);
        if !back {
            return None;
        }
        let fraction = match self.edge {
            Edge::Left | Edge::Right => self.pos.1,
            Edge::Top | Edge::Bottom => self.pos.0,
        };
        let mut out = self.release();
        self.active = false;
        out.push(Action::Leave);
        out.push(Action::Send(Msg::Return {
            epoch: self.epoch,
            edge: self.edge,
            fraction,
        }));
        Some(out)
    }

    fn button(&mut self, button: u8, down: bool) -> Action {
        if down {
            self.buttons.insert(button);
        } else {
            self.buttons.remove(&button);
        }
        Action::Button { button, down }
    }

    /// Up for every held button and key.
    fn release(&mut self) -> Vec<Action> {
        let mut out: Vec<Action> = (self.buttons.iter())
            .map(|&button| Action::Button {
                button,
                down: false,
            })
            .collect();
        out.extend(self.keys.iter().map(|&hid_usage| Action::Key {
            hid_usage,
            down: false,
            modifiers: 0,
        }));
        self.buttons.clear();
        self.keys.clear();
        out
    }
}

impl Msg {
    fn epoch(&self) -> Option<u32> {
        match self {
            Self::Cross { epoch, .. }
            | Self::CrossAck { epoch }
            | Self::Button { epoch, .. }
            | Self::Key { epoch, .. }
            | Self::Scroll { epoch, .. }
            | Self::Heartbeat { epoch }
            | Self::ReleaseAll { epoch }
            | Self::Return { epoch, .. }
            | Self::DropFile { epoch, .. } => Some(*epoch),
            Self::Info { .. } => None,
            Self::End { .. } => None,
        }
    }
}

/// The source's side: turns local input into messages while the pointer is across.
#[derive(Debug, Default)]
pub struct Source {
    epoch: u32,
    active: bool,
    seq: u32,
    sent_seq: u32,
    total: (f32, f32),
    size: (u32, u32),
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
}

impl Source {
    /// The target's desktop size from its INFO (moves are scaled by it).
    pub fn set_target_size(&mut self, width: u32, height: u32) {
        self.size = (width.max(1), height.max(1));
    }

    pub fn active(&self) -> bool {
        self.active
    }

    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// The pointer crosses into the target through its `edge` at `fraction`.
    pub fn cross(&mut self, edge: Edge, fraction: f32) -> Msg {
        self.epoch += 1;
        self.active = true;
        self.seq = 0;
        self.sent_seq = 0;
        self.total = (0.0, 0.0);
        self.keys.clear();
        self.buttons.clear();
        Msg::Cross {
            epoch: self.epoch,
            edge,
            fraction,
        }
    }

    /// Local mouse movement in pixels (at the target's scale: one pixel here, one there).
    pub fn motion(&mut self, dx_px: f32, dy_px: f32) {
        if !self.active || self.size.0 == 0 {
            return;
        }
        self.total.0 += dx_px / self.size.0 as f32;
        self.total.1 += dy_px / self.size.1 as f32;
        self.seq += 1;
    }

    /// The datagram to send now, if anything moved since the last one (called every [`BATCH`]).
    pub fn take_motion(&mut self) -> Option<Motion> {
        if !self.active || self.seq == self.sent_seq {
            return None;
        }
        self.sent_seq = self.seq;
        Some(Motion {
            epoch: self.epoch,
            seq: self.seq,
            dx: self.total.0,
            dy: self.total.1,
        })
    }

    pub fn button(&mut self, button: u8, down: bool) -> Option<Msg> {
        if !self.active {
            return None;
        }
        if down {
            self.buttons.insert(button);
        } else {
            self.buttons.remove(&button);
        }
        Some(Msg::Button {
            epoch: self.epoch,
            motion_seq: self.seq,
            dx: self.total.0,
            dy: self.total.1,
            button,
            down,
        })
    }

    pub fn key(&mut self, hid_usage: u16, down: bool, modifiers: u8) -> Option<Msg> {
        if !self.active {
            return None;
        }
        if down {
            self.keys.insert(hid_usage);
        } else {
            self.keys.remove(&hid_usage);
        }
        Some(Msg::Key {
            epoch: self.epoch,
            hid_usage,
            down,
            modifiers,
        })
    }

    pub fn scroll(&mut self, dx: f32, dy: f32, flags: u8) -> Option<Msg> {
        self.active.then_some(Msg::Scroll {
            epoch: self.epoch,
            dx,
            dy,
            flags,
        })
    }

    pub fn heartbeat(&self) -> Option<Msg> {
        self.active.then_some(Msg::Heartbeat { epoch: self.epoch })
    }

    /// The kill hotkey, or the pointer coming home: releases everything over there.
    pub fn release_all(&mut self) -> Option<Msg> {
        self.keys.clear();
        self.buttons.clear();
        self.active.then_some(Msg::ReleaseAll { epoch: self.epoch })
    }

    /// The target says the pointer came back: `Some((edge, fraction))` on *our* screen to put it at.
    pub fn on_return(&mut self, m: &Msg) -> Option<(Edge, f32)> {
        match *m {
            Msg::Return {
                epoch,
                edge,
                fraction,
            } if self.active && epoch == self.epoch => {
                self.active = false;
                self.keys.clear();
                self.buttons.clear();
                Some((edge.opposite(), fraction))
            }
            _ => None,
        }
    }

    /// Leaves without a RETURN (hotkey, the link dropped): the pointer is ours again.
    pub fn stop(&mut self) {
        self.active = false;
    }
}

/// Carries out the target's actions on this computer (CGEventPost, SendInput, XTest, libei…).
pub trait Injector: Send + Sync {
    /// This computer's desktop in pixels.
    fn size(&self) -> (u32, u32);
    fn act(&self, a: &Action);
}

/// Target side of a session: answers the source on `screen` until it ends. With `allowed`
/// false (S7: remote input is off for this device by default) it says so and ends.
pub async fn serve_target(
    mut screen: crate::node::Screen,
    injector: Arc<dyn Injector>,
    allowed: bool,
) -> Result<()> {
    let send = &mut screen.send;
    send.write_all(MAGIC).await?;
    if !allowed {
        let end = Msg::End {
            reason: END_NOT_ALLOWED,
            detail: "remote input is off for this device".into(),
        };
        send.write_all(&end.encode()).await?;
        let _ = send.finish();
        return Ok(());
    }
    let (w, h) = injector.size();
    send.write_all(
        &Msg::Info {
            width: w,
            height: h,
        }
        .encode(),
    )
    .await?;
    let mut motion = screen
        .motion
        .take()
        .context("FSP2 session without datagrams")?;
    let mut target = Target::new(Instant::now());
    let mut dec = Decoder::default();
    let mut buf = vec![0u8; 4096];
    let mut tick = tokio::time::interval(HEARTBEAT / 2);
    let result = loop {
        let actions = tokio::select! {
            r = screen.recv.read(&mut buf) => match r {
                Ok(Some(n)) => {
                    dec.push(&buf[..n]);
                    let mut out = Vec::new();
                    loop {
                        match dec.next_msg() {
                            Ok(Some(m)) => out.extend(target.on_msg(m, Instant::now())),
                            Ok(None) => break,
                            Err(e) => return finish(&mut target, &*injector, Err(e)),
                        }
                    }
                    out
                }
                Ok(None) => break Ok(()),
                Err(e) => break Err(e.into()),
            },
            m = motion.recv() => match m {
                Some(m) => target.on_motion(m, Instant::now()),
                None => break Ok(()),
            },
            _ = tick.tick() => target.tick(Instant::now()),
        };
        for a in actions {
            match a {
                Action::Send(m) => {
                    if let Err(e) = send.write_all(&m.encode()).await {
                        return finish(&mut target, &*injector, Err(e.into()));
                    }
                }
                a => injector.act(&a),
            }
        }
    };
    finish(&mut target, &*injector, result)
}

/// The stream ended: nothing stays held.
fn finish(target: &mut Target, injector: &dyn Injector, r: Result<()>) -> Result<()> {
    for a in target.on_msg(
        Msg::End {
            reason: END_NORMAL,
            detail: String::new(),
        },
        Instant::now(),
    ) {
        injector.act(&a);
    }
    r
}

/// What a source hears from the target.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceEvent {
    /// The pointer came back: put it at `fraction` along our `edge`.
    Returned {
        edge: Edge,
        fraction: f32,
    },
    CrossAcked {
        epoch: u32,
    },
    /// The target ended the session (`END_NOT_ALLOWED`: remote input is off there).
    Ended {
        reason: u8,
        detail: String,
    },
}

/// The source's live session: call [`cross`](Self::cross), then feed it input. Motion goes out
/// in datagrams every [`BATCH`], heartbeats every [`HEARTBEAT`].
pub struct SourceLink {
    state: Arc<std::sync::Mutex<Source>>,
    out: mpsc::UnboundedSender<Vec<u8>>,
    /// The target's desktop size from INFO.
    pub target_size: (u32, u32),
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl SourceLink {
    /// Opens an FSP2 session to `peer` and waits for its INFO. Events go to `events`.
    pub async fn connect(
        node: &Arc<crate::node::Node>,
        peer: &str,
        events: mpsc::UnboundedSender<SourceEvent>,
    ) -> Result<Self> {
        let (mut send, mut recv, conn, live) = node.open_control(peer).await?;
        send.write_all(MAGIC).await?;
        let mut dec = Decoder::default();
        let mut buf = vec![0u8; 4096];
        let size = loop {
            match dec.next_msg()? {
                Some(Msg::Info { width, height }) => break (width, height),
                Some(Msg::End { detail, .. }) => bail!("{detail}"),
                Some(_) => continue,
                None => {}
            }
            let n = tokio::time::timeout(Duration::from_secs(10), recv.read(&mut buf))
                .await
                .context("no answer from the other computer")??
                .context("the other computer closed the session")?;
            dec.push(&buf[..n]);
        };
        let mut src = Source::default();
        src.set_target_size(size.0, size.1);
        let state = Arc::new(std::sync::Mutex::new(src));
        let (out, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let mut tasks = Vec::new();
        // stream writer
        tasks.push(tokio::spawn(async move {
            let _live = live;
            while let Some(b) = out_rx.recv().await {
                if send.write_all(&b).await.is_err() {
                    break;
                }
            }
            let _ = send.finish();
        }));
        // reader: returns, acks, end
        let st = state.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                while let Ok(Some(m)) = dec.next_msg() {
                    let ev = match m {
                        Msg::Return { .. } => st
                            .lock()
                            .unwrap()
                            .on_return(&m)
                            .map(|(edge, fraction)| SourceEvent::Returned { edge, fraction }),
                        Msg::CrossAck { epoch } => Some(SourceEvent::CrossAcked { epoch }),
                        Msg::End { reason, detail } => {
                            st.lock().unwrap().stop();
                            Some(SourceEvent::Ended { reason, detail })
                        }
                        _ => None,
                    };
                    if let Some(ev) = ev {
                        let _ = events.send(ev);
                    }
                }
                match recv.read(&mut buf).await {
                    Ok(Some(n)) => dec.push(&buf[..n]),
                    _ => {
                        st.lock().unwrap().stop();
                        let _ = events.send(SourceEvent::Ended {
                            reason: END_NORMAL,
                            detail: String::new(),
                        });
                        break;
                    }
                }
            }
        }));
        // motion every BATCH, heartbeat every HEARTBEAT
        let (st, hb_out) = (state.clone(), out.clone());
        tasks.push(tokio::spawn(async move {
            let mut batch = tokio::time::interval(BATCH);
            batch.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last_hb = Instant::now();
            loop {
                batch.tick().await;
                let (m, hb) = {
                    let mut s = st.lock().unwrap();
                    let hb = (last_hb.elapsed() >= HEARTBEAT)
                        .then(|| s.heartbeat())
                        .flatten();
                    (s.take_motion(), hb)
                };
                if let Some(m) = m
                    && let Err(e) = conn.send_datagram(bytes::Bytes::copy_from_slice(&m.encode()))
                {
                    tracing::debug!("motion datagram: {e}");
                    if conn.close_reason().is_some() {
                        break;
                    }
                }
                if let Some(hb) = hb {
                    last_hb = Instant::now();
                    if hb_out.send(hb.encode()).is_err() {
                        break;
                    }
                }
            }
        }));
        Ok(Self {
            state,
            out,
            target_size: size,
            tasks,
        })
    }

    fn send(&self, m: Option<Msg>) {
        if let Some(m) = m {
            let _ = self.out.send(m.encode());
        }
    }

    pub fn active(&self) -> bool {
        self.state.lock().unwrap().active()
    }

    pub fn cross(&self, edge: Edge, fraction: f32) {
        let m = self.state.lock().unwrap().cross(edge, fraction);
        self.send(Some(m));
    }

    pub fn motion(&self, dx_px: f32, dy_px: f32) {
        self.state.lock().unwrap().motion(dx_px, dy_px);
    }

    pub fn button(&self, button: u8, down: bool) {
        let m = self.state.lock().unwrap().button(button, down);
        self.send(m);
    }

    pub fn key(&self, hid_usage: u16, down: bool, modifiers: u8) {
        let m = self.state.lock().unwrap().key(hid_usage, down, modifiers);
        self.send(m);
    }

    pub fn scroll(&self, dx: f32, dy: f32, flags: u8) {
        let m = self.state.lock().unwrap().scroll(dx, dy, flags);
        self.send(m);
    }

    /// The kill hotkey: releases everything over there and takes the pointer back.
    pub fn take_back(&self) {
        let m = {
            let mut s = self.state.lock().unwrap();
            let m = s.release_all();
            s.stop();
            m
        };
        self.send(m);
    }

    /// Ends the session (everything is released over there).
    pub fn close(self) {
        self.take_back();
        let _ = self.out.send(
            Msg::End {
                reason: END_NORMAL,
                detail: String::new(),
            }
            .encode(),
        );
    }
}

impl Drop for SourceLink {
    fn drop(&mut self) {
        // the writer finishes the stream once `out` is gone; stop the timers now
        for t in self.tasks.iter().skip(1) {
            t.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(ms: &[Msg]) -> Vec<u8> {
        let mut b = MAGIC.to_vec();
        for m in ms {
            b.extend(m.encode());
        }
        b
    }

    #[test]
    fn messages_round_trip_in_pieces() {
        let ms = vec![
            Msg::Info {
                width: 2560,
                height: 1440,
            },
            Msg::Cross {
                epoch: 3,
                edge: Edge::Left,
                fraction: 0.25,
            },
            Msg::CrossAck { epoch: 3 },
            Msg::Button {
                epoch: 3,
                motion_seq: 9,
                dx: 0.5,
                dy: -0.1,
                button: 1,
                down: true,
            },
            Msg::Key {
                epoch: 3,
                hid_usage: 0x04,
                down: true,
                modifiers: 0x02,
            },
            Msg::Scroll {
                epoch: 3,
                dx: 0.0,
                dy: -2.5,
                flags: 1,
            },
            Msg::Heartbeat { epoch: 3 },
            Msg::ReleaseAll { epoch: 3 },
            Msg::Return {
                epoch: 3,
                edge: Edge::Left,
                fraction: 0.6,
            },
            Msg::DropFile {
                epoch: 3,
                batch_id: [7; 16],
            },
            Msg::End {
                reason: END_NOT_ALLOWED,
                detail: "off".into(),
            },
        ];
        let mut bytes = frames(&ms);
        // an unknown type in the middle is skipped
        bytes.extend([0x7f, 0, 0, 0, 2, 1, 2]);
        bytes.extend(Msg::Heartbeat { epoch: 4 }.encode());
        let mut d = Decoder::default();
        let mut got = Vec::new();
        for chunk in bytes.chunks(3) {
            d.push(chunk);
            while let Some(m) = d.next_msg().unwrap() {
                got.push(m);
            }
        }
        let mut want = ms;
        want.push(Msg::Heartbeat { epoch: 4 });
        assert_eq!(got, want);
    }

    #[test]
    fn rejects_bad_streams() {
        let mut d = Decoder::default();
        d.push(b"FSP1\x01\0\0\0\0");
        assert!(d.next_msg().is_err());
        let mut d = Decoder::default();
        d.push(MAGIC);
        d.push(&[T_HEARTBEAT, 0xff, 0xff, 0xff, 0xff]);
        assert!(d.next_msg().is_err(), "oversized frame");
    }

    #[test]
    fn motion_datagrams() {
        let m = Motion {
            epoch: 2,
            seq: 77,
            dx: 0.125,
            dy: -0.5,
        };
        let b = m.encode();
        assert_eq!(b.len(), MOTION_LEN);
        assert_eq!(&b[..3], &[CH_SCREEN, CHANNEL_VERSION, MOTION]);
        assert_eq!(Motion::decode(&b), Some(m));
        assert_eq!(Motion::decode(&b[..10]), None);
        let mut nan = b;
        nan[11..15].copy_from_slice(&f32::NAN.to_be_bytes());
        assert_eq!(Motion::decode(&nan), None);
    }

    fn moves(actions: &[Action]) -> Vec<(f32, f32)> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::MoveTo { x, y } => Some((*x, *y)),
                _ => None,
            })
            .collect()
    }

    /// A source and target wired back to back (no network).
    fn pair() -> (Source, Target, Instant) {
        let mut s = Source::default();
        s.set_target_size(1000, 500);
        (s, Target::default(), Instant::now())
    }

    #[test]
    fn crossing_and_newest_motion_wins() {
        let (mut s, mut t, now) = pair();
        let a = t.on_msg(s.cross(Edge::Left, 0.5), now);
        assert_eq!(
            a,
            vec![
                Action::Enter { x: 0.0, y: 0.5 },
                Action::Send(Msg::CrossAck { epoch: 1 })
            ]
        );
        s.motion(100.0, 0.0);
        let m1 = s.take_motion().unwrap();
        s.motion(100.0, 50.0);
        let m2 = s.take_motion().unwrap();
        assert_eq!(s.take_motion(), None, "nothing new");
        // m2 arrives first; the late m1 is ignored, and losing m1 lost nothing
        assert_eq!(moves(&t.on_motion(m2, now)), vec![(0.2, 0.6)]);
        assert!(t.on_motion(m1, now).is_empty());
        // stays inside the other three edges
        s.motion(5000.0, 5000.0);
        assert_eq!(
            moves(&t.on_motion(s.take_motion().unwrap(), now)),
            vec![(1.0, 1.0)]
        );
    }

    #[test]
    fn stale_epochs_are_dropped() {
        let (mut s, mut t, now) = pair();
        t.on_msg(s.cross(Edge::Left, 0.5), now);
        s.motion(10.0, 0.0);
        let old_motion = s.take_motion().unwrap();
        let old_key = s.key(0x04, true, 0).unwrap();
        t.on_msg(s.cross(Edge::Top, 0.1), now); // epoch 2
        assert!(t.on_motion(old_motion, now).is_empty());
        assert!(t.on_msg(old_key, now).is_empty());
        assert!(t.held_keys().is_empty());
        // an old CROSS doesn't restart anything
        let replay = Msg::Cross {
            epoch: 1,
            edge: Edge::Left,
            fraction: 0.0,
        };
        assert!(t.on_msg(replay, now).is_empty());
    }

    #[test]
    fn buttons_are_fenced_to_their_move() {
        let (mut s, mut t, now) = pair();
        t.on_msg(s.cross(Edge::Left, 0.5), now);
        s.motion(300.0, 0.0);
        let _lost = s.take_motion(); // never arrives
        let down = s.button(1, true).unwrap();
        // the click lands where the pointer was, though the motion datagram was lost
        assert_eq!(
            t.on_msg(down, now),
            vec![
                Action::MoveTo { x: 0.3, y: 0.5 },
                Action::Button {
                    button: 1,
                    down: true
                }
            ]
        );
        // a click whose move was overtaken by newer motion: click there, then come back
        s.motion(100.0, 0.0);
        let up = s.button(1, false).unwrap();
        s.motion(100.0, 0.0);
        t.on_motion(s.take_motion().unwrap(), now);
        assert_eq!(
            t.on_msg(up, now),
            vec![
                Action::MoveTo { x: 0.4, y: 0.5 },
                Action::Button {
                    button: 1,
                    down: false
                },
                Action::MoveTo { x: 0.5, y: 0.5 },
            ]
        );
    }

    #[test]
    fn silence_releases_every_key() {
        let (mut s, mut t, now) = pair();
        t.on_msg(s.cross(Edge::Left, 0.5), now);
        t.on_msg(s.key(0xE1, true, 0x02).unwrap(), now); // left shift
        t.on_msg(s.key(0x04, true, 0x02).unwrap(), now); // a
        t.on_msg(s.button(1, true).unwrap(), now);
        assert_eq!(t.held_keys(), vec![0x04, 0xE1]);
        // heartbeats keep it alive
        let later = now + HEARTBEAT * 2;
        t.on_msg(s.heartbeat().unwrap(), later);
        assert!(t.tick(later + HEARTBEAT * 2).is_empty());
        // then 3 missed: everything up, pointer gone
        let a = t.tick(later + HEARTBEAT * 3 + Duration::from_millis(1));
        assert_eq!(
            a,
            vec![
                Action::Button {
                    button: 1,
                    down: false
                },
                Action::Key {
                    hid_usage: 0x04,
                    down: false,
                    modifiers: 0
                },
                Action::Key {
                    hid_usage: 0xE1,
                    down: false,
                    modifiers: 0
                },
                Action::Leave,
            ]
        );
        assert!(!t.active() && t.held_keys().is_empty());
        assert!(t.tick(later + HEARTBEAT * 10).is_empty(), "only once");
    }

    #[test]
    fn release_all_and_end() {
        let (mut s, mut t, now) = pair();
        t.on_msg(s.cross(Edge::Right, 0.5), now);
        t.on_msg(s.key(0x2C, true, 0).unwrap(), now);
        let a = t.on_msg(s.release_all().unwrap(), now);
        assert_eq!(
            a,
            vec![Action::Key {
                hid_usage: 0x2C,
                down: false,
                modifiers: 0
            }]
        );
        assert!(t.active(), "RELEASE_ALL keeps the pointer there");
        t.on_msg(s.key(0x2C, true, 0).unwrap(), now);
        let end = Msg::End {
            reason: END_NORMAL,
            detail: String::new(),
        };
        assert_eq!(
            t.on_msg(end, now),
            vec![
                Action::Key {
                    hid_usage: 0x2C,
                    down: false,
                    modifiers: 0
                },
                Action::Leave
            ]
        );
    }

    #[test]
    fn going_back_returns_the_pointer() {
        let (mut s, mut t, now) = pair();
        // our right edge → the target's left edge
        t.on_msg(s.cross(Edge::Right.opposite(), 0.5), now);
        t.on_msg(s.key(0x04, true, 0).unwrap(), now);
        s.motion(50.0, 125.0);
        t.on_motion(s.take_motion().unwrap(), now);
        s.motion(-80.0, 0.0); // back past x = 0
        let a = t.on_motion(s.take_motion().unwrap(), now);
        assert_eq!(
            a,
            vec![
                Action::Key {
                    hid_usage: 0x04,
                    down: false,
                    modifiers: 0
                },
                Action::Leave,
                Action::Send(Msg::Return {
                    epoch: 1,
                    edge: Edge::Left,
                    fraction: 0.75
                }),
            ]
        );
        let Action::Send(ret) = &a[2] else { panic!() };
        assert_eq!(s.on_return(ret), Some((Edge::Right, 0.75)));
        assert!(!s.active() && s.take_motion().is_none());
        assert!(s.key(0x04, false, 0).is_none(), "the source is home");
    }

    #[test]
    fn idle_source_sends_nothing() {
        let mut s = Source::default();
        s.set_target_size(100, 100);
        s.motion(5.0, 5.0);
        assert!(s.take_motion().is_none());
        assert!(s.button(1, true).is_none());
        assert!(s.heartbeat().is_none());
        assert!(s.release_all().is_none());
    }
}
