//! QR-ticket pairing over ALPN_PAIR, bound to the TLS session via keying-material export,
//! with a 6-digit code both users compare.
//!
//! The scanner dials the key in the ticket, so TLS already authenticates the shower. Each
//! side then proves it knows the ticket secret by MACing *this* session's TLS exporter with
//! it, so a proof can't be replayed on another connection. The 6-digit code (also from the
//! exporter) catches a leaked ticket: an attacker who has it gets a different code.
//!
//! Wire (one bi stream, prefix CH_CONTROL): scanner→shower PairHello · shower→scanner
//! PairHello · both PairConfirm. Only if both confirm does either side store the peer.
//!
//! S1 (T15): the shower burns its ticket only on a valid proof. An invalid one is counted;
//! after [`MAX_TICKET_FAILURES`] the node replaces the ticket and the app shows the new one.
//!
//! Typed code (ALPN_PAIR_CODE, T16): for devices without a camera. The showing device shows
//! 8 random digits; the typing device runs SPAKE2 with them inside the TLS session, then both
//! send PairHello with proof = a key-confirmation MAC bound to the TLS exporter. One guess
//! per connection; [`MAX_CODE_FAILURES`] wrong ones burn the code. No 6-digit check: the user
//! already proved presence by typing the code.

use std::fmt::{self, Write as _};
use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;
#[cfg(test)]
use std::{future::Future, pin::Pin};

use anyhow::{Context, Result, anyhow, bail, ensure};
use iroh::EndpointId;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use tokio::time::timeout;

use crate::channel::{CH_CONTROL, read_msg, read_prefix, write_msg, write_prefix};
use crate::node::{ConfirmFn, PairingPrompt};
use crate::proto::{PairConfirm, PairHello, PakeMsg};

pub const TICKET_TTL: Duration = Duration::from_mins(10);
/// A typed code lives as long as a ticket.
pub const CODE_TTL: Duration = TICKET_TTL;
/// Invalid ticket proofs before the shower replaces its ticket (S1).
pub const MAX_TICKET_FAILURES: u32 = 10;
/// Wrong typed codes before the code is burnt (T16).
pub const MAX_CODE_FAILURES: u32 = 3;
pub const CODE_DIGITS: usize = 8;
const NET_TIMEOUT: Duration = Duration::from_secs(10);
const CONFIRM_TIMEOUT: Duration = Duration::from_mins(2);
/// Connection close code: pairing proof or PAKE failed (or nothing is being shown).
pub use crate::node::ERR_PAIR_PROOF as ERR_PAIR_FAILED;
/// Connection close code: the user declined the pairing.
pub const ERR_PAIR_REJECTED: u32 = 0x10;
/// Close reasons with [`ERR_PAIR_FAILED`], so the other side can say what happened.
pub const REASON_NOT_SHOWN: &[u8] = b"not pairing";
pub const REASON_BAD_PROOF: &[u8] = b"invalid ticket";
pub const REASON_WRONG_CODE: &[u8] = b"wrong code";
pub const REASON_CODE_BURNT: &[u8] = b"code burnt";

const LABEL_SCANNER: &[u8] = b"ferry pair scanner";
const LABEL_SHOWER: &[u8] = b"ferry pair shower";
const LABEL_SAS: &[u8] = b"ferry pair sas";
const LABEL_PAKE: &[u8] = b"ferry pake confirm";
const ROLE_TYPER: &[u8] = b"typer";
const ROLE_SHOWER: &[u8] = b"shower";
const MAX_NAME_CHARS: usize = 64;
const MAX_TICKET_ADDRS: usize = 16;

/// `ferry://pair?v=1&id=<endpoint id>&s=<secret hex>&n=<percent-encoded name>&a=<ip:port,...>`
#[derive(Debug, Clone, PartialEq)]
pub struct Ticket {
    pub id: EndpointId,
    pub secret: [u8; 32],
    pub name: String,
    pub addrs: Vec<SocketAddr>,
}

const TICKET_PREFIX: &str = "ferry://pair?";

impl fmt::Display for Ticket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let addrs: Vec<String> = self.addrs.iter().map(ToString::to_string).collect();
        write!(
            f,
            "{TICKET_PREFIX}v=1&id={}&s={}&n={}&a={}",
            self.id.to_z32(),
            hex::encode(self.secret),
            pct_encode(&self.name),
            addrs.join(",")
        )
    }
}

impl FromStr for Ticket {
    type Err = anyhow::Error;

    /// Tickets come from a camera, so everything is validated; unknown keys are ignored.
    fn from_str(s: &str) -> Result<Self> {
        let query = s
            .trim()
            .strip_prefix(TICKET_PREFIX)
            .context("not a ferry pairing ticket")?;
        let (mut v, mut id, mut secret, mut name, mut addrs) = (None, None, None, None, None);
        for pair in query.split('&') {
            let (k, val) = pair.split_once('=').context("malformed ticket field")?;
            match k {
                "v" => v = Some(val),
                "id" => id = Some(val),
                "s" => secret = Some(val),
                "n" => name = Some(val),
                "a" => addrs = Some(val),
                _ => {}
            }
        }
        ensure!(v == Some("1"), "unsupported ticket version");
        let id = crate::identity::parse_device_id(id.context("ticket has no id")?)
            .context("bad ticket id")?;
        let mut sec = [0u8; 32];
        hex::decode_to_slice(secret.context("ticket has no secret")?, &mut sec)
            .map_err(|_| anyhow!("bad ticket secret"))?;
        let name = clean_name(&pct_decode(name.unwrap_or(""))?);
        let addrs: Vec<SocketAddr> = match addrs.unwrap_or("") {
            "" => Vec::new(),
            a => a
                .split(',')
                .map(|x| x.parse().map_err(|_| anyhow!("bad ticket address")))
                .collect::<Result<_>>()?,
        };
        ensure!(addrs.len() <= MAX_TICKET_ADDRS, "too many ticket addresses");
        Ok(Ticket {
            id,
            secret: sec,
            name,
            addrs,
        })
    }
}

/// Percent-encode everything but RFC 3986 unreserved characters.
fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn pct_decode(s: &str) -> Result<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = b.get(i + 1..i + 3).context("truncated percent escape")?;
            let hex = std::str::from_utf8(hex)
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            out.push(hex.context("bad percent escape")?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).context("ticket name is not UTF-8")
}

/// Peer-supplied device names: no control or invisible characters (a right-to-left override
/// could make one name read as another in the pairing prompt), bounded length.
pub(crate) fn clean_name(s: &str) -> String {
    let name: String = s
        .chars()
        .filter(|&c| !crate::sanitize::is_invisible(c))
        .take(MAX_NAME_CHARS)
        .collect();
    match name.trim() {
        "" => "Unnamed device".into(),
        n => n.into(),
    }
}

/// What we learn about the other device from a successful pairing.
pub(crate) struct PairedPeer {
    pub name: String,
    pub presence_key: [u8; 32],
}

/// Our side's details sent in PairHello.
pub(crate) struct Me<'a> {
    pub id: EndpointId,
    pub name: &'a str,
    pub presence_key: [u8; 32],
}

fn exporter(conn: &Connection, label: &[u8]) -> Result<[u8; 32]> {
    let mut out = [0u8; 32];
    conn.export_keying_material(&mut out, label, b"")
        .map_err(|e| anyhow!("TLS exporter: {e:?}"))?;
    Ok(out)
}

fn proof(secret: &[u8; 32], conn: &Connection, label: &[u8]) -> Result<blake3::Hash> {
    Ok(blake3::keyed_hash(secret, &exporter(conn, label)?))
}

/// Constant-time (blake3::Hash's `==` is constant-time).
fn proof_ok(got: &[u8], want: &blake3::Hash) -> bool {
    <[u8; 32]>::try_from(got).is_ok_and(|g| blake3::Hash::from_bytes(g) == *want)
}

fn sas_code(conn: &Connection) -> Result<String> {
    let e = exporter(conn, LABEL_SAS)?;
    Ok(format!(
        "{:06}",
        u32::from_le_bytes([e[0], e[1], e[2], e[3]]) % 1_000_000
    ))
}

/// The presence key isn't in here: it goes in [`PairConfirm`], once this side has accepted.
fn hello(me: &Me<'_>, proof: blake3::Hash) -> PairHello {
    PairHello {
        device_name: me.name.into(),
        proof: proof.as_bytes().to_vec(),
        presence_key: Vec::new(),
    }
}

/// What the other side's PairHello tells us: its name, and the presence key an older peer
/// (before 1.0.1) still sends there.
pub(crate) struct HelloInfo {
    pub name: String,
    legacy_key: Option<[u8; 32]>,
}

pub(crate) fn hello_info(h: &PairHello) -> Result<HelloInfo> {
    let legacy_key = match h.presence_key.len() {
        0 => None,
        _ => Some(
            <[u8; 32]>::try_from(h.presence_key.as_slice())
                .map_err(|_| anyhow!("bad presence key"))?,
        ),
    };
    Ok(HelloInfo {
        name: clean_name(&h.device_name),
        legacy_key,
    })
}

/// Our answer: the presence key goes only with a yes, so a device that is turned down (or
/// that the person never confirms) doesn't learn it.
fn our_confirm(me: &Me<'_>, accepted: bool) -> PairConfirm {
    PairConfirm {
        accepted,
        presence_key: if accepted {
            me.presence_key.to_vec()
        } else {
            Vec::new()
        },
    }
}

/// The peer we store, from its hello and its accepting PairConfirm.
pub(crate) fn peer_from(info: HelloInfo, confirm: &PairConfirm) -> Result<PairedPeer> {
    let presence_key = match confirm.presence_key.len() {
        0 => info
            .legacy_key
            .context("the other device sent no presence key")?,
        _ => <[u8; 32]>::try_from(confirm.presence_key.as_slice())
            .map_err(|_| anyhow!("bad presence key"))?,
    };
    Ok(PairedPeer {
        name: info.name,
        presence_key,
    })
}

/// Scanner (phone) side, on a fresh ALPN_PAIR connection to the ticket's id.
pub(crate) async fn scan(
    conn: &Connection,
    ticket: &Ticket,
    me: &Me<'_>,
    confirm: &ConfirmFn,
) -> Result<PairedPeer> {
    let res = async {
        let (mut send, mut recv) = timeout(NET_TIMEOUT, conn.open_bi())
            .await
            .context("open stream timed out")??;
        write_prefix(&mut send, CH_CONTROL).await?;
        write_msg(
            &mut send,
            &hello(me, proof(&ticket.secret, conn, LABEL_SCANNER)?),
        )
        .await?;
        let reply: PairHello = match timeout(NET_TIMEOUT, read_msg(&mut recv)).await {
            Ok(Ok(r)) => r,
            _ if conn.close_reason().is_some() => {
                bail!(
                    "the other device rejected the ticket (expired, already used, or not current)"
                )
            }
            Ok(Err(e)) => return Err(e),
            Err(_) => bail!("no pairing reply"),
        };
        ensure!(
            proof_ok(&reply.proof, &proof(&ticket.secret, conn, LABEL_SHOWER)?),
            "the other device could not prove it holds the ticket"
        );
        let info = hello_info(&reply)?;
        let theirs = confirm_both(conn, send, recv, &info.name, me, confirm).await?;
        peer_from(info, &theirs)
    }
    .await;
    conn.close(0u32.into(), b"done");
    res
}

/// Shower (Mac) side. `check` is handed a test of a secret against the scanner's proof; it
/// returns the live ticket's secret, burning the ticket, only if the test passes (S1).
pub(crate) async fn show(
    conn: &Connection,
    check: impl FnOnce(&dyn Fn(&[u8; 32]) -> bool) -> Option<[u8; 32]>,
    me: &Me<'_>,
    confirm: &ConfirmFn,
) -> Result<PairedPeer> {
    let res = async {
        let (mut send, mut recv) = timeout(NET_TIMEOUT, conn.accept_bi())
            .await
            .context("no pairing stream")??;
        ensure!(
            timeout(NET_TIMEOUT, read_prefix(&mut recv)).await?? == CH_CONTROL,
            "wrong pairing channel"
        );
        let h: PairHello = timeout(NET_TIMEOUT, read_msg(&mut recv)).await??;
        let test =
            |s: &[u8; 32]| proof(s, conn, LABEL_SCANNER).is_ok_and(|p| proof_ok(&h.proof, &p));
        let Some(secret) = check(&test) else {
            conn.close(ERR_PAIR_FAILED.into(), REASON_BAD_PROOF);
            bail!("pairing attempt with an invalid, expired or used ticket");
        };
        let info = hello_info(&h)?;
        write_msg(&mut send, &hello(me, proof(&secret, conn, LABEL_SHOWER)?)).await?;
        let theirs = confirm_both(conn, send, recv, &info.name, me, confirm).await?;
        peer_from(info, &theirs)
    }
    .await;
    // the scanner closes once it has read everything; give it a moment
    let _ = timeout(NET_TIMEOUT, conn.closed()).await;
    conn.close(0u32.into(), b"done");
    res
}

/// A fresh code of [`CODE_DIGITS`] random digits.
pub(crate) fn new_code() -> String {
    // rejection sampling: uniform over 0..10^8
    loop {
        let x: u32 = rand::random::<u32>() >> 5; // < 2^27 = 134,217,728
        if x < 100_000_000 {
            return format!("{x:08}");
        }
    }
}

/// Accepts what people type: digits with spaces or dashes anywhere.
pub fn normalize_code(typed: &str) -> Result<String> {
    let d: String = typed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    ensure!(
        d.len() == CODE_DIGITS && d.bytes().all(|b| b.is_ascii_digit()),
        "the code is {CODE_DIGITS} digits"
    );
    Ok(d)
}

/// SPAKE2 identities: A = the typing device, B = the showing device (endpoint ids).
fn spake_ids(typer: EndpointId, shower: EndpointId) -> (Identity, Identity) {
    (
        Identity::new(typer.as_bytes()),
        Identity::new(shower.as_bytes()),
    )
}

/// BLAKE3-keyed(SPAKE2 key, TLS exporter "ferry pake confirm" || role).
fn pake_mac(key: &[u8], conn: &Connection, role: &[u8]) -> Result<blake3::Hash> {
    let key: [u8; 32] = key
        .get(..32)
        .and_then(|k| k.try_into().ok())
        .context("short SPAKE2 key")?;
    let mut m = exporter(conn, LABEL_PAKE)?.to_vec();
    m.extend_from_slice(role);
    Ok(blake3::keyed_hash(&key, &m))
}

/// What the showing side's node decides about one guess.
pub(crate) enum Guess {
    /// Right code; the code is now used up.
    Right,
    /// Wrong; this many wrong guesses so far.
    Wrong(u32),
    /// Wrong, and that was the last allowed: the code is burnt.
    Burnt,
    /// The code shown when this connection started is no longer live.
    Gone,
}

/// Typing side, on a fresh ALPN_PAIR_CODE connection to the showing device.
pub(crate) async fn type_code(conn: &Connection, code: &str, me: &Me<'_>) -> Result<PairedPeer> {
    let res = async {
        let (mut send, mut recv) = timeout(NET_TIMEOUT, conn.open_bi())
            .await
            .context("open stream timed out")??;
        write_prefix(&mut send, CH_CONTROL).await?;
        let (a, b) = spake_ids(me.id, conn.remote_id());
        let (state, out) = Spake2::<Ed25519Group>::start_a(&Password::new(code.as_bytes()), &a, &b);
        write_msg(&mut send, &PakeMsg { spake2: out }).await?;
        let theirs: PakeMsg = match timeout(NET_TIMEOUT, read_msg(&mut recv)).await {
            Ok(Ok(m)) => m,
            _ if conn.close_reason().is_some() => return Err(code_refusal(conn)),
            Ok(Err(e)) => return Err(e),
            Err(_) => bail!("no pairing reply"),
        };
        let key = state
            .finish(&theirs.spake2)
            .map_err(|e| anyhow!("bad pairing message: {e}"))?;
        write_msg(&mut send, &hello(me, pake_mac(&key, conn, ROLE_TYPER)?)).await?;
        let reply: PairHello = match timeout(NET_TIMEOUT, read_msg(&mut recv)).await {
            Ok(Ok(r)) => r,
            _ if conn.close_reason().is_some() => return Err(code_refusal(conn)),
            Ok(Err(e)) => return Err(e),
            Err(_) => bail!("no pairing reply"),
        };
        ensure!(
            proof_ok(&reply.proof, &pake_mac(&key, conn, ROLE_SHOWER)?),
            "the other device could not prove it knows the code"
        );
        let info = hello_info(&reply)?;
        let theirs = exchange_accept(send, recv, me).await?;
        peer_from(info, &theirs)
    }
    .await;
    conn.close(0u32.into(), b"done");
    res
}

/// Why the showing side closed a code connection, in words for the person typing.
fn code_refusal(conn: &Connection) -> anyhow::Error {
    use iroh::endpoint::ConnectionError;
    let reason = match conn.close_reason() {
        Some(ConnectionError::ApplicationClosed(c)) => c.reason.to_vec(),
        _ => Vec::new(),
    };
    match reason.as_slice() {
        REASON_WRONG_CODE => anyhow!(WrongCode),
        REASON_CODE_BURNT => anyhow!(CodeBurnt),
        REASON_NOT_SHOWN => anyhow!(
            "the other device isn't showing a pairing code (it may have expired); show a new one"
        ),
        _ => anyhow!("the other device ended the pairing"),
    }
}

/// The typed code was wrong (the showing device still shows it).
#[derive(Debug)]
pub struct WrongCode;

impl fmt::Display for WrongCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("wrong code: check the code on the other device and type it again")
    }
}

impl std::error::Error for WrongCode {}

/// Three wrong codes were typed, so the showing device dropped its code. If those were not
/// all this person's tries, someone else tried to pair.
#[derive(Debug)]
pub struct CodeBurnt;

impl fmt::Display for CodeBurnt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "three wrong codes were typed, so that code no longer works; if those were not all \
             yours, someone nearby tried to pair. Show a new code on the other device",
        )
    }
}

impl std::error::Error for CodeBurnt {}

/// Showing side. `code` is the code live when the connection arrived; `judge` decides a
/// guess against the code that is live *now* (under the node's lock), so at most
/// [`MAX_CODE_FAILURES`] guesses are ever checked against one code.
pub(crate) async fn show_code(
    conn: &Connection,
    code: String,
    judge: impl FnOnce(bool) -> Guess,
    me: &Me<'_>,
) -> Result<PairedPeer> {
    let res = async {
        let (mut send, mut recv) = timeout(NET_TIMEOUT, conn.accept_bi())
            .await
            .context("no pairing stream")??;
        ensure!(
            timeout(NET_TIMEOUT, read_prefix(&mut recv)).await?? == CH_CONTROL,
            "wrong pairing channel"
        );
        let theirs: PakeMsg = timeout(NET_TIMEOUT, read_msg(&mut recv)).await??;
        let (a, b) = spake_ids(conn.remote_id(), me.id);
        let (state, out) = Spake2::<Ed25519Group>::start_b(&Password::new(code.as_bytes()), &a, &b);
        write_msg(&mut send, &PakeMsg { spake2: out }).await?;
        // A malformed message is a wrong guess too (it can't be anything else).
        let key = state.finish(&theirs.spake2).ok();
        let h: PairHello = timeout(NET_TIMEOUT, read_msg(&mut recv)).await??;
        let right = match &key {
            Some(k) => proof_ok(&h.proof, &pake_mac(k, conn, ROLE_TYPER)?),
            None => false,
        };
        match judge(right) {
            Guess::Right => {}
            Guess::Wrong(n) => {
                conn.close(ERR_PAIR_FAILED.into(), REASON_WRONG_CODE);
                bail!("wrong pairing code typed ({n} of {MAX_CODE_FAILURES})");
            }
            Guess::Burnt => {
                conn.close(ERR_PAIR_FAILED.into(), REASON_CODE_BURNT);
                bail!("{MAX_CODE_FAILURES} wrong pairing codes typed; code burnt");
            }
            Guess::Gone => {
                conn.close(ERR_PAIR_FAILED.into(), REASON_NOT_SHOWN);
                bail!("pairing code no longer shown");
            }
        }
        let key = key.expect("right guess has a key");
        let info = hello_info(&h)?;
        write_msg(&mut send, &hello(me, pake_mac(&key, conn, ROLE_SHOWER)?)).await?;
        let theirs = exchange_accept(send, recv, me).await?;
        peer_from(info, &theirs)
    }
    .await;
    if res.is_ok() {
        let _ = timeout(NET_TIMEOUT, conn.closed()).await;
        conn.close(0u32.into(), b"done");
    }
    res
}

/// Typed-code pairing has no code to compare: both sides just say yes, so neither stores the
/// other unless the other got this far too. Each side has checked the other's key-confirmation
/// MAC before this, so the presence key goes only to the device that knows the code.
async fn exchange_accept(
    mut send: SendStream,
    mut recv: RecvStream,
    me: &Me<'_>,
) -> Result<PairConfirm> {
    write_msg(&mut send, &our_confirm(me, true)).await?;
    send.finish()?;
    let theirs: PairConfirm = timeout(NET_TIMEOUT, read_msg(&mut recv))
        .await
        .context("timed out waiting for the other device")?
        .context("the other device went away")?;
    let _ = timeout(NET_TIMEOUT, send.stopped()).await;
    ensure!(theirs.accepted, "pairing declined on the other device");
    Ok(theirs)
}

/// Both people compare the 6-digit code. Our presence key goes with our yes only.
async fn confirm_both(
    conn: &Connection,
    mut send: SendStream,
    mut recv: RecvStream,
    peer_name: &str,
    me: &Me<'_>,
    confirm: &ConfirmFn,
) -> Result<PairConfirm> {
    let code = sas_code(conn)?;
    let mine = timeout(
        CONFIRM_TIMEOUT,
        confirm(PairingPrompt {
            peer_name: peer_name.into(),
            code,
        }),
    )
    .await
    .unwrap_or(false);
    write_msg(&mut send, &our_confirm(me, mine)).await?;
    send.finish()?;
    let theirs: PairConfirm = timeout(CONFIRM_TIMEOUT + NET_TIMEOUT, read_msg(&mut recv))
        .await
        .context("timed out waiting for the other device")?
        .context("the other device went away")?;
    // make sure our answer was delivered before anyone closes the connection
    let _ = timeout(NET_TIMEOUT, send.stopped()).await;
    ensure!(mine, "pairing declined on this device");
    ensure!(theirs.accepted, "pairing declined on the other device");
    Ok(theirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket() -> Ticket {
        Ticket {
            id: iroh::SecretKey::generate().public(),
            secret: [7; 32],
            name: "Vara's MacBook Pro & co/ü".into(),
            addrs: vec![
                "192.168.1.5:4433".parse().unwrap(),
                "[fe80::1]:4433".parse().unwrap(),
            ],
        }
    }

    #[test]
    fn ticket_roundtrip() {
        let t = ticket();
        let s = t.to_string();
        assert!(s.starts_with("ferry://pair?v=1&id="));
        assert!(!s.contains(' '));
        assert_eq!(s.parse::<Ticket>().unwrap(), t);
        let no_addrs = Ticket { addrs: vec![], ..t };
        assert_eq!(no_addrs.to_string().parse::<Ticket>().unwrap(), no_addrs);
    }

    #[test]
    fn garbage_tickets_rejected() {
        let good = ticket().to_string();
        let bad = [
            "".to_string(),
            "https://example.com".into(),
            good.replace("v=1", "v=2"),
            good.replace("&s=", "&s=zz"),
            good.replace(&hex::encode([7u8; 32]), &hex::encode([7u8; 31])),
            good.replace("&id=", "&id=x"),
            good.replace("&n=", "&n=%G1"),
            good.replace("&n=", "&n=%F"),
            good.replace("&n=", "&n=%FF"), // not UTF-8
            good.replace("192.168.1.5:4433", "192.168.1.5"),
            format!("{good},{}", vec!["1.2.3.4:5"; 16].join(",")),
            good.replace("&n=", "&n"),
        ];
        for b in bad {
            assert!(b.parse::<Ticket>().is_err(), "accepted {b}");
        }
    }

    /// The presence key travels only with a yes, never in the hello; an older peer's hello key
    /// is still read.
    #[test]
    fn presence_key_only_with_a_yes() {
        let me = Me {
            id: iroh::SecretKey::generate().public(),
            name: "Mac",
            presence_key: [9; 32],
        };
        assert!(hello(&me, blake3::hash(b"x")).presence_key.is_empty());
        assert!(our_confirm(&me, false).presence_key.is_empty());
        assert_eq!(our_confirm(&me, true).presence_key, vec![9; 32]);

        let new_hello = PairHello {
            device_name: "Phone".into(),
            ..Default::default()
        };
        let yes = PairConfirm {
            accepted: true,
            presence_key: vec![4; 32],
        };
        let p = peer_from(hello_info(&new_hello).unwrap(), &yes).unwrap();
        assert_eq!((p.name.as_str(), p.presence_key), ("Phone", [4; 32]));
        let bare = PairConfirm {
            accepted: true,
            presence_key: vec![],
        };
        assert!(peer_from(hello_info(&new_hello).unwrap(), &bare).is_err());

        let old_hello = PairHello {
            device_name: "Old phone".into(),
            presence_key: vec![5; 32],
            ..Default::default()
        };
        let p = peer_from(hello_info(&old_hello).unwrap(), &bare).unwrap();
        assert_eq!(p.presence_key, [5; 32]);
        let short = PairHello {
            presence_key: vec![5; 31],
            ..Default::default()
        };
        assert!(hello_info(&short).is_err());
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("a\u{0}b\nc"), "abc");
        // "Vara's Mac" made to read differently with bidi and zero-width characters
        assert_eq!(
            clean_name("\u{202E}caM s'araV\u{202C}\u{200B}\u{2066}x\u{2069}"),
            "caM s'araVx"
        );
        assert_eq!(clean_name("  "), "Unnamed device");
        assert_eq!(clean_name(&"x".repeat(500)).len(), MAX_NAME_CHARS);
    }

    // --- two in-process nodes over loopback ---

    use std::sync::{Arc, Mutex};

    use crate::node::{Node, NodeConfig, Notice};

    struct Dev {
        node: Arc<Node>,
        codes: Arc<Mutex<Vec<String>>>,
        notices: Arc<Mutex<Vec<Notice>>>,
        _dir: tempfile::TempDir,
    }

    fn confirm_fn(answer: bool, codes: Arc<Mutex<Vec<String>>>) -> ConfirmFn {
        Arc::new(move |p: PairingPrompt| {
            codes.lock().unwrap().push(p.code);
            Box::pin(async move { answer })
        })
    }

    async fn dev(name: &str, answer: bool) -> Dev {
        let dir = tempfile::tempdir().unwrap();
        let codes = Arc::new(Mutex::new(Vec::new()));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let n = notices.clone();
        let node = Node::start(NodeConfig {
            data_dir: dir.path().join("data"),
            device_name: name.into(),
            download_dir: dir.path().join("dl"),
            accept: Arc::new(|o| vec![true; o.items.len()]),
            events: Arc::new(|_| {}),
            confirm_pairing: confirm_fn(answer, codes.clone()),
            on_screen: Arc::new(|_, _| {}),
            on_event: Arc::new(|_, _| {}),
            device: Default::default(),
            key_store: Some(Arc::new(crate::keystore::MemoryKeyStore::default())),
            notices: Arc::new(move |x| n.lock().unwrap().push(x)),
        })
        .await
        .unwrap();
        Dev {
            node,
            codes,
            notices,
            _dir: dir,
        }
    }

    /// Tickets leave out loopback; tests dial it explicitly.
    fn local_ticket(d: &Dev) -> Ticket {
        let mut t: Ticket = d.node.new_pairing_ticket().unwrap().parse().unwrap();
        t.addrs = vec![SocketAddr::from(([127, 0, 0, 1], d.node.port()))];
        t
    }

    async fn wait_peers(n: &Node, want: usize) -> usize {
        for _ in 0..50 {
            if n.peers().len() == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        n.peers().len()
    }

    #[tokio::test]
    async fn pair_accept_then_ticket_is_spent() {
        let (mac, phone) = (dev("Mac", true).await, dev("Phone", true).await);
        let t = local_ticket(&mac).to_string();
        let codes = Arc::new(Mutex::new(Vec::new()));
        let peer = phone
            .node
            .pair_with_ticket(&t, confirm_fn(true, codes.clone()))
            .await
            .unwrap();
        assert_eq!(peer.id, mac.node.device_id());
        assert_eq!(peer.name, "Mac");
        assert_eq!(wait_peers(&mac.node, 1).await, 1);
        assert_eq!(mac.node.peers()[0].id, phone.node.device_id());
        assert_eq!(mac.node.peers()[0].name, "Phone");
        let (a, b) = (
            codes.lock().unwrap().clone(),
            mac.codes.lock().unwrap().clone(),
        );
        assert_eq!(a.len(), 1);
        assert_eq!(a, b, "both sides must show the same code");
        assert!(a[0].len() == 6 && a[0].bytes().all(|c| c.is_ascii_digit()));
        // the presence keys swapped in the PairConfirms work: each recognises the other's tags
        assert_eq!(
            phone.node.match_presence(&mac.node.presence_txt()),
            Some(mac.node.device_id())
        );
        assert_eq!(
            mac.node.match_presence(&phone.node.presence_txt()),
            Some(phone.node.device_id())
        );

        // single use
        let err = phone
            .node
            .pair_with_ticket(&t, confirm_fn(true, codes))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("rejected"), "{err:#}");
    }

    #[tokio::test]
    async fn declined_on_either_side_stores_nothing() {
        for (mac_says, phone_says) in [(false, true), (true, false)] {
            let (mac, phone) = (dev("Mac", mac_says).await, dev("Phone", true).await);
            let t = local_ticket(&mac).to_string();
            let codes = Arc::new(Mutex::new(Vec::new()));
            let err = phone
                .node
                .pair_with_ticket(&t, confirm_fn(phone_says, codes))
                .await
                .unwrap_err();
            assert!(format!("{err:#}").contains("declined"), "{err:#}");
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(phone.node.peers().is_empty());
            assert!(mac.node.peers().is_empty());
        }
    }

    /// S1: a wrong proof is refused but leaves the real ticket working.
    #[tokio::test]
    async fn wrong_secret_does_not_burn_the_ticket() {
        let (mac, phone) = (dev("Mac", true).await, dev("Phone", true).await);
        let good = local_ticket(&mac);
        let bad = Ticket {
            secret: [0; 32],
            ..good.clone()
        };
        let codes = Arc::new(Mutex::new(Vec::new()));
        let err = phone
            .node
            .pair_with_ticket(&bad.to_string(), confirm_fn(true, codes.clone()))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("rejected"), "{err:#}");
        assert!(
            codes.lock().unwrap().is_empty() && mac.codes.lock().unwrap().is_empty(),
            "no code shown"
        );
        phone
            .node
            .pair_with_ticket(&good.to_string(), confirm_fn(true, codes))
            .await
            .unwrap();
        assert_eq!(wait_peers(&mac.node, 1).await, 1);
    }

    /// S1 attack test: ten invalid proofs make the shower replace its ticket, so the old
    /// secret stops working and the app is told to show the new one.
    #[tokio::test]
    async fn ten_bad_proofs_replace_the_ticket() {
        let (mac, phone) = (dev("Mac", true).await, dev("Phone", true).await);
        let good = local_ticket(&mac);
        let codes = Arc::new(Mutex::new(Vec::new()));
        for i in 0..MAX_TICKET_FAILURES {
            let bad = Ticket {
                secret: [i as u8 + 1; 32],
                ..good.clone()
            };
            assert!(
                phone
                    .node
                    .pair_with_ticket(&bad.to_string(), confirm_fn(true, codes.clone()))
                    .await
                    .is_err()
            );
        }
        let fresh = match mac.notices.lock().unwrap().as_slice() {
            [Notice::TicketReplaced { ticket }] => ticket.clone(),
            other => panic!("notices: {other:?}"),
        };
        assert!(
            phone
                .node
                .pair_with_ticket(&good.to_string(), confirm_fn(true, codes.clone()))
                .await
                .is_err(),
            "the old ticket is dead"
        );
        let mut t: Ticket = fresh.parse().unwrap();
        assert_ne!(t.secret, good.secret);
        t.addrs = good.addrs.clone();
        phone
            .node
            .pair_with_ticket(&t.to_string(), confirm_fn(true, codes))
            .await
            .unwrap();
        assert!(mac.node.peers().is_empty() || wait_peers(&mac.node, 1).await == 1);
    }

    // --- typed code (ferry/pair/2) ---

    fn here(d: &Dev) -> Vec<SocketAddr> {
        vec![SocketAddr::from(([127, 0, 0, 1], d.node.port()))]
    }

    async fn type_code(typer: &Dev, shower: &Dev, code: &str) -> Result<crate::trust::TrustedPeer> {
        typer
            .node
            .pair_with_code(&shower.node.device_id(), here(shower), code)
            .await
    }

    fn wrong(code: &str) -> String {
        let mut c: Vec<u8> = code.bytes().collect();
        c[0] = if c[0] == b'9' { b'0' } else { c[0] + 1 };
        String::from_utf8(c).unwrap()
    }

    #[tokio::test]
    async fn typed_code_pairs_both_ways() {
        let (mac, phone) = (dev("Mac", false).await, dev("Phone", false).await);
        let code = mac.node.start_pairing_code();
        assert_eq!(code.len(), CODE_DIGITS);
        // typed with a space in the middle, the way people read it out
        let typed = format!("{} {}", &code[..4], &code[4..]);
        let peer = type_code(&phone, &mac, &typed).await.unwrap();
        assert_eq!(peer.name, "Mac");
        assert_eq!(peer.id, mac.node.device_id());
        assert_eq!(wait_peers(&mac.node, 1).await, 1);
        assert_eq!(mac.node.peers()[0].name, "Phone");
        // no 6-digit comparison for typed codes (both confirm callbacks say no here)
        assert!(mac.codes.lock().unwrap().is_empty() && phone.codes.lock().unwrap().is_empty());
        // single use
        assert!(!mac.node.pairing_code_live());
        assert!(type_code(&phone, &mac, &code).await.is_err());
        // the presence keys were exchanged: each recognises the other's adverts
        let txt = mac.node.presence_txt();
        assert_eq!(phone.node.match_presence(&txt), Some(mac.node.device_id()));
    }

    /// T16 attack test: a wrong guess per connection; the third burns the code and both sides
    /// say someone tried.
    #[tokio::test]
    async fn three_wrong_codes_burn_the_code() {
        let (mac, phone) = (dev("Mac", true).await, dev("Phone", true).await);
        let code = mac.node.start_pairing_code();
        let err = type_code(&phone, &mac, &wrong(&code)).await.unwrap_err();
        assert!(err.is::<WrongCode>(), "{err:#}");
        assert_eq!(
            mac.notices.lock().unwrap().as_slice(),
            &[Notice::WrongCode { attempts: 1 }]
        );
        assert!(
            mac.node.pairing_code_live(),
            "one wrong code leaves it live"
        );
        let err = type_code(&phone, &mac, &wrong(&wrong(&code)))
            .await
            .unwrap_err();
        assert!(err.is::<WrongCode>(), "{err:#}");
        let err = type_code(&phone, &mac, "00000000").await.unwrap_err();
        let err = if code == "00000000" {
            type_code(&phone, &mac, "11111111").await.unwrap_err()
        } else {
            err
        };
        assert!(err.is::<CodeBurnt>(), "{err:#}");
        assert!(format!("{err:#}").contains("someone"), "warns: {err:#}");
        assert_eq!(mac.notices.lock().unwrap().last(), Some(&Notice::CodeBurnt));
        assert!(!mac.node.pairing_code_live());
        // the right code no longer works
        let err = type_code(&phone, &mac, &code).await.unwrap_err();
        assert!(format!("{err:#}").contains("isn't showing"), "{err:#}");
        assert!(mac.node.peers().is_empty() && phone.node.peers().is_empty());
    }

    /// Many guesses at once still get at most three checks against one code (and at most
    /// two pairing connections per address are served at a time).
    #[tokio::test]
    async fn parallel_guesses_are_capped() {
        let mac = dev("Mac", true).await;
        let code = mac.node.start_pairing_code();
        let mut phones = Vec::new();
        for i in 0..6 {
            phones.push(dev(&format!("Phone {i}"), true).await);
        }
        let mut tries = Vec::new();
        let mut g = code.clone();
        for _ in &phones {
            g = wrong(&g);
            tries.push(g.clone());
        }
        let guesses: Vec<_> = (phones.iter().zip(&tries))
            .map(|(p, g)| type_code(p, &mac, g))
            .collect();
        let results = futures_lite_join(guesses).await;
        assert!(results.iter().all(Result::is_err));
        let n = mac.notices.lock().unwrap().len();
        assert!(
            (1..=MAX_CODE_FAILURES as usize).contains(&n),
            "{n} guesses judged"
        );
        assert_eq!(mac.node.pairing_code_live(), n < MAX_CODE_FAILURES as usize);
    }

    async fn futures_lite_join<F: Future>(fs: Vec<F>) -> Vec<F::Output> {
        let mut out = Vec::new();
        let handles: Vec<_> = fs.into_iter().map(Box::pin).collect();
        // all run concurrently on the current task
        let mut pending: Vec<Option<Pin<Box<F>>>> = handles.into_iter().map(Some).collect();
        let mut results: Vec<Option<F::Output>> = (0..pending.len()).map(|_| None).collect();
        std::future::poll_fn(|cx| {
            let mut left = false;
            for (i, f) in pending.iter_mut().enumerate() {
                if let Some(fut) = f {
                    match fut.as_mut().poll(cx) {
                        std::task::Poll::Ready(v) => {
                            results[i] = Some(v);
                            *f = None;
                        }
                        std::task::Poll::Pending => left = true,
                    }
                }
            }
            if left {
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(())
            }
        })
        .await;
        out.extend(results.into_iter().map(Option::unwrap));
        out
    }

    #[tokio::test]
    async fn no_code_shown_refuses_at_once() {
        let (mac, phone) = (dev("Mac", true).await, dev("Phone", true).await);
        let err = type_code(&phone, &mac, "12345678").await.unwrap_err();
        assert!(format!("{err:#}").contains("isn't showing"), "{err:#}");
        assert!(mac.notices.lock().unwrap().is_empty(), "nothing counted");
        assert!(type_code(&phone, &mac, "1234").await.is_err(), "8 digits");
    }

    #[test]
    fn codes_are_eight_uniform_digits() {
        let mut first = [0u32; 10];
        for _ in 0..2000 {
            let c = new_code();
            assert_eq!(c.len(), 8);
            first[(c.as_bytes()[0] - b'0') as usize] += 1;
        }
        assert!(first.iter().all(|&n| n > 120), "{first:?}");
        assert_eq!(normalize_code(" 1234-5678 ").unwrap(), "12345678");
        assert!(normalize_code("1234567").is_err());
        assert!(normalize_code("1234567a").is_err());
    }
}
