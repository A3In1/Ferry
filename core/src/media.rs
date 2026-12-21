//! The media frame format (P10 remote-phone video, P11 camera): a header, then one encoded access
//! unit per frame. Records: `u8 kind`, then
//! - kind 0, header: `u8 codec` (1 H.264, 2 HEVC), `u16 width`, `u16 height`, `u8 fps`,
//!   `u16 rotation` (degrees). Sent first and again when any of it changes (rotation).
//! - kind 1, frame: `u32 length`, `u64 presentation time (µs)`, `u8 flags` (bit0 keyframe,
//!   bit1 codec config: SPS/PPS), then `length` bytes of Annex-B data.
//!
//! Big-endian. The stream starts with the 4 bytes `FMF1`.

use anyhow::{Result, bail};

pub const MAGIC: &[u8; 4] = b"FMF1";
/// Largest access unit accepted (a 4K keyframe fits easily).
pub const MAX_FRAME: usize = 8 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264 = 1,
    Hevc = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub codec: Codec,
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub rotation: u16,
}

pub const FLAG_KEY: u8 = 1;
pub const FLAG_CONFIG: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub pts_us: u64,
    pub flags: u8,
    pub data: Vec<u8>,
}

impl Frame {
    pub fn is_key(&self) -> bool {
        self.flags & FLAG_KEY != 0
    }
    pub fn is_config(&self) -> bool {
        self.flags & FLAG_CONFIG != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    Header(Header),
    Frame(Frame),
}

impl Record {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Header(h) => {
                let mut b = vec![0, h.codec as u8];
                b.extend(h.width.to_be_bytes());
                b.extend(h.height.to_be_bytes());
                b.push(h.fps);
                b.extend(h.rotation.to_be_bytes());
                b
            }
            Self::Frame(f) => {
                let mut b = Vec::with_capacity(14 + f.data.len());
                b.push(1);
                b.extend((f.data.len() as u32).to_be_bytes());
                b.extend(f.pts_us.to_be_bytes());
                b.push(f.flags);
                b.extend(&f.data);
                b
            }
        }
    }
}

/// Splits a byte stream into records.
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
            if &self.buf[..4] != MAGIC {
                bail!("not a media stream");
            }
            self.buf.drain(..4);
            self.magic = true;
        }
        let Some(&kind) = self.buf.first() else {
            return Ok(None);
        };
        match kind {
            0 => {
                if self.buf.len() < 9 {
                    return Ok(None);
                }
                let b: Vec<u8> = self.buf.drain(..9).collect();
                let codec = match b[1] {
                    1 => Codec::H264,
                    2 => Codec::Hevc,
                    c => bail!("unknown codec {c}"),
                };
                Ok(Some(Record::Header(Header {
                    codec,
                    width: u16::from_be_bytes([b[2], b[3]]),
                    height: u16::from_be_bytes([b[4], b[5]]),
                    fps: b[6],
                    rotation: u16::from_be_bytes([b[7], b[8]]),
                })))
            }
            1 => {
                if self.buf.len() < 14 {
                    return Ok(None);
                }
                let len = u32::from_be_bytes(self.buf[1..5].try_into().unwrap()) as usize;
                if len > MAX_FRAME {
                    bail!("media frame of {len} bytes");
                }
                if self.buf.len() < 14 + len {
                    return Ok(None);
                }
                let pts_us = u64::from_be_bytes(self.buf[5..13].try_into().unwrap());
                let flags = self.buf[13];
                let data = self.buf[14..14 + len].to_vec();
                self.buf.drain(..14 + len);
                Ok(Some(Record::Frame(Frame {
                    pts_us,
                    flags,
                    data,
                })))
            }
            k => bail!("unknown media record {k}"),
        }
    }
}

/// When more than this much video is queued, drop frames until the next keyframe (spec: 200 ms).
pub const MAX_QUEUED_US: u64 = 200_000;

/// The sender's queue: keeps latency bounded by skipping to the next keyframe when it backs up.
#[derive(Debug, Default)]
pub struct LatencyGate {
    skipping: bool,
}

impl LatencyGate {
    /// Whether to send `frame`, given how much is already queued (µs of video). `true` in the
    /// second value = ask the encoder for a keyframe now.
    pub fn admit(&mut self, frame: &Frame, queued_us: u64) -> (bool, bool) {
        if frame.is_config() {
            return (true, false);
        }
        if queued_us > MAX_QUEUED_US && !self.skipping {
            self.skipping = true;
            return (false, true);
        }
        if self.skipping {
            if frame.is_key() {
                self.skipping = false;
                return (true, false);
            }
            return (false, false);
        }
        (true, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_in_pieces() {
        let recs = vec![
            Record::Header(Header {
                codec: Codec::H264,
                width: 1080,
                height: 2400,
                fps: 60,
                rotation: 90,
            }),
            Record::Frame(Frame {
                pts_us: 0,
                flags: FLAG_CONFIG,
                data: vec![0, 0, 0, 1, 0x67, 1, 2],
            }),
            Record::Frame(Frame {
                pts_us: 16_666,
                flags: FLAG_KEY,
                data: vec![9; 3000],
            }),
        ];
        let mut bytes = MAGIC.to_vec();
        for r in &recs {
            bytes.extend(r.encode());
        }
        let mut rd = Reader::default();
        let mut got = Vec::new();
        for c in bytes.chunks(7) {
            rd.push(c);
            while let Some(r) = rd.next_record().unwrap() {
                got.push(r);
            }
        }
        assert_eq!(got, recs);
    }

    #[test]
    fn rejects_bad_streams() {
        let mut r = Reader::default();
        r.push(b"FSP2");
        assert!(r.next_record().is_err());
        let mut r = Reader::default();
        r.push(MAGIC);
        r.push(&[1, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(r.next_record().is_err(), "oversized frame");
        let mut r = Reader::default();
        r.push(MAGIC);
        r.push(&[0, 9, 0, 1, 0, 1, 30, 0, 0]);
        assert!(r.next_record().is_err(), "unknown codec");
    }

    #[test]
    fn backlog_skips_to_the_next_keyframe() {
        let f = |key: bool| Frame {
            pts_us: 0,
            flags: if key { FLAG_KEY } else { 0 },
            data: vec![],
        };
        let mut g = LatencyGate::default();
        assert_eq!(g.admit(&f(false), 50_000), (true, false));
        assert_eq!(
            g.admit(&f(false), 250_000),
            (false, true),
            "drop and ask for a keyframe"
        );
        assert_eq!(
            g.admit(&f(false), 10_000),
            (false, false),
            "still waiting for it"
        );
        assert_eq!(
            g.admit(
                &Frame {
                    flags: FLAG_CONFIG,
                    ..f(false)
                },
                10_000
            ),
            (true, false),
            "codec config always goes"
        );
        assert_eq!(g.admit(&f(true), 10_000), (true, false));
        assert_eq!(g.admit(&f(false), 10_000), (true, false));
    }
}
