//! Linux: whether the screen is locked, so input from another device isn't posted to the lock
//! screen (Windows has `input_windows::locked`). Asking D-Bus on every mouse move would be too
//! slow, so a thread asks once a second while a remote session is being served, and
//! [`locked`] reads the last answer.
//!
//! Locked is: logind's `LockedHint` for this session (GNOME, KDE and most lockers set it), or
//! the session's screen saver saying it's active (lockers that don't set the hint). When neither
//! can be asked the answer is "not locked", as before.

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use zbus::blocking::{Connection, Proxy};

static LOCKED: AtomicBool = AtomicBool::new(false);
static WATCH: Once = Once::new();

/// The last answer; starts the watch the first time.
pub fn locked() -> bool {
    WATCH.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("ferry-screenlock".into())
            .spawn(watch);
    });
    LOCKED.load(Ordering::Relaxed)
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
        LOCKED.store(now, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(1));
    }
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
