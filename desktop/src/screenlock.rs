//! Linux: whether the screen is locked, so input from another device isn't posted to the lock
//! screen (Windows has `input_windows::locked`). Asking D-Bus on every mouse move would be too
//! slow, so a thread asks once a second while a remote session is being served, and
//! [`locked`] reads the last answer.
//!
//! Locked is: logind's `LockedHint` for this session (GNOME, KDE and most lockers set it), or
//! the session's screen saver saying it's active (lockers that don't set the hint). When neither
//! can be asked the answer is "not locked", as before.
//!
//! Unlocking with the phone uses it too: an unlock Ferry didn't do is a sign-in with the
//! password, which starts the 72 hours again; and logind says when the session began.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use zbus::blocking::{Connection, Proxy};

static LOCKED: AtomicBool = AtomicBool::new(false);
static WATCH: Once = Once::new();
type Unlocked = Box<dyn Fn() + Send + Sync>;
static ON_UNLOCKED: OnceLock<Unlocked> = OnceLock::new();

/// The last answer; starts the watch the first time.
pub fn locked() -> bool {
    start();
    LOCKED.load(Ordering::Relaxed)
}

/// Starts the once-a-second watch (if it isn't running).
pub fn start() {
    WATCH.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("ferry-screenlock".into())
            .spawn(watch);
    });
}

/// `f` runs (on the watch's thread) each time the screen goes from locked to unlocked. Set once.
pub fn on_unlocked(f: Unlocked) {
    let _ = ON_UNLOCKED.set(f);
    start();
}

fn watch() {
    let system = Connection::system().ok();
    let session = Connection::session().ok();
    loop {
        let now = system.as_ref().and_then(logind_locked).unwrap_or(false)
            || session
                .as_ref()
                .and_then(screensaver_active)
                .unwrap_or(false);
        let was = LOCKED.swap(now, Ordering::Relaxed);
        if was
            && !now
            && let Some(f) = ON_UNLOCKED.get()
        {
            f();
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// How long ago the person signed in to this session (logind's `Timestamp`), if it says.
pub fn signed_in_ago_ms() -> Option<u64> {
    let c = Connection::system().ok()?;
    let usec: u64 = Proxy::new(
        &c,
        "org.freedesktop.login1",
        "/org/freedesktop/login1/session/auto",
        "org.freedesktop.login1.Session",
    )
    .ok()?
    .get_property("Timestamp")
    .ok()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_micros() as u64;
    (usec > 0 && usec <= now).then(|| (now - usec) / 1000)
}

fn logind_locked(c: &Connection) -> Option<bool> {
    Proxy::new(
        c,
        "org.freedesktop.login1",
        "/org/freedesktop/login1/session/auto",
        "org.freedesktop.login1.Session",
    )
    .ok()?
    .get_property::<bool>("LockedHint")
    .ok()
}

fn screensaver_active(c: &Connection) -> Option<bool> {
    Proxy::new(
        c,
        "org.freedesktop.ScreenSaver",
        "/org/freedesktop/ScreenSaver",
        "org.freedesktop.ScreenSaver",
    )
    .ok()?
    .call::<_, _, bool>("GetActive", &())
    .ok()
}
