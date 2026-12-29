//! Unlocking this computer's lock screen with the phone (spec 12), Linux: the socket that
//! `pam_ferry.so` asks, and where the enrolled phone's key is kept. The rules (challenge,
//! signature, nearby link, tries, session age) are `ferry_core::unlock::Gate`.
//!
//! The socket is `$XDG_RUNTIME_DIR/ferry-unlock.sock`, 0600, in a folder only this user can
//! open; it answers only this user's account, and only a caller running as this user or root
//! (the lock screen's helper). One line in (`{"v":1,"user":"…"}`), one line out (`ok` or
//! `no <reason>`).

use serde::{Deserialize, Serialize};

/// The enrolled phone and its public unlock key (SPKI DER), kept in the OS key store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Enrolled {
    pub phone: String,
    pub key: Vec<u8>,
}

/// Milliseconds on one scale that counts the time the computer was asleep (the computer's uptime
/// on Linux, else since the app started): the 72 hours and the answer's 30 seconds go on through
/// a suspend, which `Instant` doesn't on Linux.
pub struct Clock {
    start: std::time::Instant,
    /// [`Clock::ms`] when the app started.
    started_ms: u64,
}

impl Default for Clock {
    fn default() -> Self {
        let start = std::time::Instant::now();
        Self {
            start,
            started_ms: uptime_ms().unwrap_or(0),
        }
    }
}

impl Clock {
    pub fn ms(&self) -> u64 {
        uptime_ms().unwrap_or_else(|| self.start.elapsed().as_millis() as u64)
    }

    /// When the person last signed in to this session, on this clock: `signed_in_ago_ms` before
    /// now, or when the app started (they had just signed in) when the system doesn't say.
    pub fn session_start(&self, signed_in_ago_ms: Option<u64>) -> u64 {
        session_start(self.ms(), signed_in_ago_ms, self.started_ms)
    }
}

pub fn session_start(now_ms: u64, signed_in_ago_ms: Option<u64>, started_ms: u64) -> u64 {
    signed_in_ago_ms.map_or(started_ms, |ago| now_ms.saturating_sub(ago))
}

/// Ferry unlocked the screen this long ago or less: the unlock that follows is Ferry's, not a
/// password sign-in.
pub const OURS_MS: u64 = 60_000;

/// Time since this computer started, sleep included (Linux; None elsewhere).
fn uptime_ms() -> Option<u64> {
    parse_uptime(&std::fs::read_to_string("/proc/uptime").ok()?)
}

/// The first number of /proc/uptime ("12345.67 8901.23"), in milliseconds.
fn parse_uptime(s: &str) -> Option<u64> {
    let seconds: f64 = s.split_whitespace().next()?.parse().ok()?;
    (seconds.is_finite() && seconds >= 0.0).then_some((seconds * 1000.0) as u64)
}

const ENTRY: &str = "unlock-key";

pub fn load(store: &dyn ferry_core::keystore::KeyStore) -> Option<Enrolled> {
    serde_json::from_slice(&store.get(ENTRY).ok().flatten()?).ok()
}

pub fn save(
    store: &dyn ferry_core::keystore::KeyStore,
    e: Option<&Enrolled>,
) -> anyhow::Result<()> {
    match e {
        Some(e) => store.put(ENTRY, &serde_json::to_vec(e)?),
        None => store.delete(ENTRY),
    }
}

#[derive(Deserialize)]
struct Ask {
    v: u32,
    user: String,
}

/// The account a request line asks for, or None for anything malformed.
pub fn parse_request(line: &str) -> Option<String> {
    let a: Ask = serde_json::from_str(line.trim()).ok()?;
    (a.v == 1 && !a.user.is_empty() && a.user.len() <= 256).then_some(a.user)
}

/// The reply line for an outcome.
pub fn reply(r: &Result<(), String>) -> String {
    match r {
        Ok(()) => "ok\n".into(),
        Err(why) => format!("no {}\n", why.replace(['\n', '\r'], " ")),
    }
}

#[cfg(target_os = "linux")]
pub mod socket {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    use super::{parse_request, reply};

    pub type TryFn = Arc<
        dyn Fn(String) -> ferry_core::upgrade::BoxFuture<'static, Result<(), String>> + Send + Sync,
    >;

    pub fn path() -> Option<PathBuf> {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .map(|d| d.join("ferry-unlock.sock"))
    }

    fn my_uid() -> Option<u32> {
        std::fs::metadata("/proc/self").ok().map(|m| m.uid())
    }

    /// Serves the socket until the app quits. `try_unlock(account)` asks the phone.
    pub async fn serve(try_unlock: TryFn) {
        let (Some(path), Some(uid)) = (path(), my_uid()) else {
            tracing::info!("unlock with the phone: no runtime folder, not listening");
            return;
        };
        let user = std::env::var("USER").unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => return tracing::info!("unlock socket: {e}"),
        };
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let caller = stream.peer_cred().map(|c| c.uid()).ok();
            let (try_unlock, user) = (try_unlock.clone(), user.clone());
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut line = String::new();
                let read = tokio::time::timeout(
                    Duration::from_secs(2),
                    BufReader::new(r.take(512)).read_line(&mut line),
                )
                .await;
                let outcome = if caller != Some(uid) && caller != Some(0) {
                    Err("Not asked by this account.".to_string())
                } else if !matches!(read, Ok(Ok(_))) {
                    Err("No question.".to_string())
                } else {
                    match parse_request(&line) {
                        Some(u) if !user.is_empty() && u == user => try_unlock(u).await,
                        _ => Err("Ferry only unlocks its own account.".to_string()),
                    }
                };
                let _ = w.write_all(reply(&outcome).as_bytes()).await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_counts_from_the_start() {
        assert_eq!(parse_uptime("12345.67 8901.23\n"), Some(12_345_670));
        assert_eq!(parse_uptime(""), None);
        assert_eq!(parse_uptime("-1 2"), None);
        let c = Clock::default();
        let (a, b) = (c.ms(), c.ms());
        assert!(b >= a);
        // signed in 5 hours ago, Ferry started later: the 72 hours count from the sign-in
        let h = 3_600_000;
        assert_eq!(session_start(10 * h, Some(5 * h), 8 * h), 5 * h);
        assert_eq!(session_start(10 * h, None, 8 * h), 8 * h);
        assert_eq!(session_start(h, Some(5 * h), 0), 0); // never before the clock's start
    }

    #[test]
    fn requests_and_replies() {
        assert_eq!(
            parse_request("{\"v\":1,\"user\":\"dummy\"}\n"),
            Some("dummy".into())
        );
        assert_eq!(parse_request("{\"v\":2,\"user\":\"dummy\"}"), None);
        assert_eq!(parse_request("{\"v\":1,\"user\":\"\"}"), None);
        assert_eq!(parse_request("dummy"), None);
        assert_eq!(reply(&Ok(())), "ok\n");
        assert_eq!(reply(&Err("a\nb".into())), "no a b\n");
    }
}
