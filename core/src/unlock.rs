//! Unlocking a computer's lock screen with the phone (spec 12). The computer's side of the
//! rules, so every app applies the same ones:
//!
//! - The phone enrolls a P-256 public key for this computer (`UnlockEnroll`), made in the Android
//!   Keystore so it signs only right after the phone's own fingerprint, face or screen-lock check.
//!   The person confirms the key on both screens with the same six-digit code ([`code`]).
//! - Each unlock is a fresh 32-byte challenge ([`Gate::start`]); the phone signs [`message`]
//!   (the challenge with both device ids, the account and the time), and the computer accepts
//!   the answer once, within [`ANSWER_WINDOW_MS`], and only over a nearby link ([`Gate::finish`]).
//! - It refuses after [`MAX_FAILURES`] refused or failed tries in a row, or once the session is
//!   older than [`MAX_SESSION_MS`]: the password is needed then. The first sign-in of a session
//!   is never offered, because the app (and so the gate) only exists after it.

use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};

pub const CHALLENGE_LEN: usize = 32;
/// How long an answer is accepted after the challenge.
pub const ANSWER_WINDOW_MS: u64 = 30_000;
/// Refused or failed tries in a row before the password is needed.
pub const MAX_FAILURES: u32 = 3;
/// After this long since signing in to the session, the password is needed.
pub const MAX_SESSION_MS: u64 = 72 * 3600 * 1000;

const CONTEXT: &[u8] = b"ferry unlock v1\0";
/// The SubjectPublicKeyInfo header of an uncompressed P-256 key (what Android's
/// `PublicKey.getEncoded()` gives).
const P256_SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// The bytes the phone signs: a fixed label, then each field with its length.
pub fn message(
    computer_id: &str,
    phone_id: &str,
    account: &str,
    challenge: &[u8],
    time_ms: i64,
) -> Vec<u8> {
    let mut m = CONTEXT.to_vec();
    for part in [
        computer_id.as_bytes(),
        phone_id.as_bytes(),
        account.as_bytes(),
        challenge,
    ] {
        m.extend_from_slice(&(part.len() as u32).to_be_bytes());
        m.extend_from_slice(part);
    }
    m.extend_from_slice(&time_ms.to_be_bytes());
    m
}

/// The uncompressed point of a P-256 SPKI key, or None for any other key.
pub fn p256_point(spki: &[u8]) -> Option<&[u8]> {
    let point = spki.strip_prefix(&P256_SPKI_PREFIX[..])?;
    (point.len() == 65 && point[0] == 0x04).then_some(point)
}

/// The six digits both screens show for a key, so the person can check it's their phone's.
pub fn code(spki: &[u8]) -> String {
    let h = blake3::hash(spki);
    let n = u32::from_be_bytes(h.as_bytes()[..4].try_into().unwrap()) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

/// True when `signature` (DER) is the key `spki`'s over `message`.
pub fn verify(spki: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let Some(point) = p256_point(spki) else {
        return false;
    };
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point)
        .verify(message, signature)
        .is_ok()
}

/// Why an unlock didn't happen; [`Refusal::text`] is what the lock screen or the app says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NotEnrolled,
    NotNearby,
    TooManyTries,
    SessionTooOld,
    Busy,
    NoChallenge,
    Expired,
    Declined(String),
    BadSignature,
}

impl Refusal {
    pub fn text(&self) -> String {
        match self {
            Self::NotEnrolled => "No phone is set up to unlock this computer.".into(),
            Self::NotNearby => "The phone isn't nearby.".into(),
            Self::TooManyTries => "Too many tries. Use your password.".into(),
            Self::SessionTooOld => {
                "It's been 72 hours since you signed in. Use your password.".into()
            }
            Self::Busy => "The phone is already being asked.".into(),
            Self::NoChallenge => "The phone answered a question nobody asked.".into(),
            Self::Expired => "The phone answered too late.".into(),
            Self::Declined(why) if why.is_empty() => "Declined on the phone.".into(),
            Self::Declined(why) => why.chars().take(120).collect(),
            Self::BadSignature => "The phone's answer didn't check out.".into(),
        }
    }
}

struct Pending {
    challenge: [u8; CHALLENGE_LEN],
    account: String,
    time_ms: i64,
    at_ms: u64,
}

/// One computer account's unlock state. `now_ms` is a monotonic clock; `wall_ms` the Unix time
/// sent to the phone.
pub struct Gate {
    computer_id: String,
    phone_id: String,
    phone_key: Vec<u8>,
    session_start_ms: u64,
    failures: u32,
    pending: Option<Pending>,
}

/// What to send the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub challenge: Vec<u8>,
    pub account: String,
    pub time_ms: i64,
}

impl Gate {
    /// `phone_key`: the enrolled SPKI key; `session_start_ms`: when the app started in this
    /// session (the person had just signed in).
    pub fn new(
        computer_id: &str,
        phone_id: &str,
        phone_key: Vec<u8>,
        session_start_ms: u64,
    ) -> Self {
        Self {
            computer_id: computer_id.into(),
            phone_id: phone_id.into(),
            phone_key,
            session_start_ms,
            failures: 0,
            pending: None,
        }
    }

    pub fn phone_id(&self) -> &str {
        &self.phone_id
    }

    /// A new try: a fresh challenge, or why not.
    pub fn start(
        &mut self,
        account: &str,
        nearby: bool,
        now_ms: u64,
        wall_ms: i64,
    ) -> Result<Request, Refusal> {
        if p256_point(&self.phone_key).is_none() {
            return Err(Refusal::NotEnrolled);
        }
        if self.failures >= MAX_FAILURES {
            return Err(Refusal::TooManyTries);
        }
        if now_ms.saturating_sub(self.session_start_ms) > MAX_SESSION_MS {
            return Err(Refusal::SessionTooOld);
        }
        if !nearby {
            return Err(Refusal::NotNearby);
        }
        if let Some(p) = &self.pending
            && now_ms.saturating_sub(p.at_ms) < ANSWER_WINDOW_MS
        {
            return Err(Refusal::Busy);
        }
        let mut challenge = [0u8; CHALLENGE_LEN];
        SystemRandom::new()
            .fill(&mut challenge)
            .map_err(|_| Refusal::NoChallenge)?;
        self.pending = Some(Pending {
            challenge,
            account: account.into(),
            time_ms: wall_ms,
            at_ms: now_ms,
        });
        Ok(Request {
            challenge: challenge.to_vec(),
            account: account.into(),
            time_ms: wall_ms,
        })
    }

    /// The phone's answer. `Ok` = unlock. The challenge is used up either way.
    pub fn finish(
        &mut self,
        challenge: &[u8],
        ok: bool,
        signature: &[u8],
        detail: &str,
        nearby: bool,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        let Some(p) = self.pending.take_if(|p| p.challenge[..] == *challenge) else {
            return Err(Refusal::NoChallenge);
        };
        let r = if now_ms.saturating_sub(p.at_ms) > ANSWER_WINDOW_MS {
            Err(Refusal::Expired)
        } else if !ok {
            Err(Refusal::Declined(detail.into()))
        } else if !nearby {
            Err(Refusal::NotNearby)
        } else {
            let m = message(
                &self.computer_id,
                &self.phone_id,
                &p.account,
                &p.challenge,
                p.time_ms,
            );
            if verify(&self.phone_key, &m, signature) {
                Ok(())
            } else {
                Err(Refusal::BadSignature)
            }
        };
        match &r {
            Ok(()) => self.failures = 0,
            // Too late is the person's pace, not a wrong answer.
            Err(Refusal::Expired) => {}
            Err(_) => self.failures += 1,
        }
        r
    }

    /// The person signed in with the password: tries start counting again.
    pub fn password_used(&mut self, now_ms: u64) {
        self.failures = 0;
        self.session_start_ms = now_ms;
    }

    /// The lock screen gave up waiting: the challenge can't be answered any more.
    pub fn cancel(&mut self) {
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

    fn phone() -> (EcdsaKeyPair, Vec<u8>) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let mut spki = P256_SPKI_PREFIX.to_vec();
        spki.extend_from_slice(kp.public_key().as_ref());
        (kp, spki)
    }

    fn sign(kp: &EcdsaKeyPair, req: &Request) -> Vec<u8> {
        let m = message("mac", "phone", &req.account, &req.challenge, req.time_ms);
        kp.sign(&SystemRandom::new(), &m).unwrap().as_ref().to_vec()
    }

    #[test]
    fn a_signed_answer_unlocks_once() {
        let (kp, spki) = phone();
        let mut g = Gate::new("mac", "phone", spki, 0);
        let req = g.start("dummy", true, 1_000, 1_700_000_000_000).unwrap();
        assert_eq!(req.challenge.len(), CHALLENGE_LEN);
        let sig = sign(&kp, &req);
        assert_eq!(
            g.finish(&req.challenge, true, &sig, "", true, 2_000),
            Ok(())
        );
        // the same answer again: used up
        assert_eq!(
            g.finish(&req.challenge, true, &sig, "", true, 2_100),
            Err(Refusal::NoChallenge)
        );
    }

    #[test]
    fn wrong_keys_contexts_and_late_answers_fail() {
        let (kp, spki) = phone();
        let (other, _) = phone();
        let mut g = Gate::new("mac", "phone", spki.clone(), 0);
        let req = g.start("dummy", true, 0, 5).unwrap();
        assert_eq!(
            g.finish(&req.challenge, true, &sign(&other, &req), "", true, 10),
            Err(Refusal::BadSignature)
        );
        // signed for another account
        let req = g.start("dummy", true, 100, 5).unwrap();
        let mut forged = req.clone();
        forged.account = "root".into();
        assert_eq!(
            g.finish(&req.challenge, true, &sign(&kp, &forged), "", true, 200),
            Err(Refusal::BadSignature)
        );
        // too late doesn't count as a failure
        let mut g = Gate::new("mac", "phone", spki, 0);
        let req = g.start("dummy", true, 0, 5).unwrap();
        let sig = sign(&kp, &req);
        assert_eq!(
            g.finish(&req.challenge, true, &sig, "", true, ANSWER_WINDOW_MS + 1),
            Err(Refusal::Expired)
        );
        assert_eq!(g.failures, 0);
    }

    #[test]
    fn far_away_declined_and_three_strikes() {
        let (kp, spki) = phone();
        let mut g = Gate::new("mac", "phone", spki, 0);
        assert_eq!(g.start("dummy", false, 0, 0), Err(Refusal::NotNearby));
        // the answer arrives over the relay
        let req = g.start("dummy", true, 0, 0).unwrap();
        assert_eq!(
            g.finish(&req.challenge, true, &sign(&kp, &req), "", false, 1),
            Err(Refusal::NotNearby)
        );
        let req = g.start("dummy", true, 10, 0).unwrap();
        assert_eq!(
            g.finish(&req.challenge, false, &[], "", true, 11),
            Err(Refusal::Declined(String::new()))
        );
        let req = g.start("dummy", true, 20, 0).unwrap();
        assert!(
            g.finish(&req.challenge, true, b"junk", "", true, 21)
                .is_err()
        );
        assert_eq!(g.start("dummy", true, 30, 0), Err(Refusal::TooManyTries));
        g.password_used(40);
        assert!(g.start("dummy", true, 50, 0).is_ok());
    }

    #[test]
    fn busy_old_sessions_and_bad_keys() {
        let (_, spki) = phone();
        let mut g = Gate::new("mac", "phone", spki.clone(), 0);
        assert!(g.start("dummy", true, 0, 0).is_ok());
        assert_eq!(g.start("dummy", true, 1_000, 0), Err(Refusal::Busy));
        g.cancel();
        assert!(g.start("dummy", true, 2_000, 0).is_ok());
        let mut g = Gate::new("mac", "phone", spki, 0);
        assert_eq!(
            g.start("dummy", true, MAX_SESSION_MS + 1, 0),
            Err(Refusal::SessionTooOld)
        );
        let mut g = Gate::new("mac", "phone", vec![1, 2, 3], 0);
        assert_eq!(g.start("dummy", true, 0, 0), Err(Refusal::NotEnrolled));
    }

    #[test]
    fn codes_are_six_digits_and_follow_the_key() {
        let (_, a) = phone();
        let (_, b) = phone();
        let c = code(&a);
        assert_eq!(c.len(), 7);
        assert!(c.chars().filter(|c| *c != ' ').all(|c| c.is_ascii_digit()));
        assert_eq!(code(&a), c);
        assert_ne!(code(&a), code(&b)); // 1 in a million to collide
        assert_eq!(
            message("a", "b", "c", &[1, 2], 3),
            message("a", "b", "c", &[1, 2], 3)
        );
        assert_ne!(
            message("ab", "", "c", &[], 3),
            message("a", "b", "c", &[], 3)
        );
    }
}
