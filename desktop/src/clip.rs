//! Clipboard sync and "Continue on" (P6.4): copying text sends it to the paired devices that are
//! connected; text from them lands on this clipboard.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::logic::ClipEcho;

/// Reads the clipboard every [`POLL`] on its own thread and calls `changed` with new text.
pub const POLL: Duration = Duration::from_millis(800);

pub struct Clip {
    echo: Mutex<ClipEcho>,
}

impl Clip {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            echo: Mutex::default(),
        })
    }

    /// Starts the watcher; `enabled` is read each round so Settings take effect at once.
    pub fn watch(
        self: &Arc<Self>,
        enabled: impl Fn() -> bool + Send + 'static,
        changed: impl Fn(String) + Send + 'static,
    ) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("ferry-clipboard".into())
            .spawn(move || {
                let Ok(mut board) = arboard::Clipboard::new() else {
                    tracing::warn!("no clipboard access; clipboard sync is off");
                    return;
                };
                // what's on the clipboard at launch isn't news
                if let Ok(t) = board.get_text() {
                    me.echo.lock().unwrap().received(&t);
                }
                loop {
                    std::thread::sleep(POLL);
                    if !enabled() {
                        continue;
                    }
                    let Ok(text) = board.get_text() else { continue };
                    if me.echo.lock().unwrap().should_send(&text) && !secret_on_clipboard() {
                        changed(text); // a password manager's copy is never synced on its own
                    }
                }
            })
            .expect("spawn clipboard thread");
    }

    /// Text from a peer: put it on the clipboard without sending it back.
    pub fn set(&self, text: &str) {
        self.set_item(text, false, 0);
    }

    /// P8.3: a sensitive item is kept out of clipboard history (x-kde-passwordManagerHint on Linux;
    /// ExcludeClipboardContentFromMonitorProcessing and no cloud sync on Windows). With
    /// `expire_s`, it is cleared then if it is still on the clipboard.
    pub fn set_item(&self, text: &str, sensitive: bool, expire_s: u32) {
        self.echo.lock().unwrap().received(text);
        let mut b = match arboard::Clipboard::new() {
            Ok(b) => b,
            Err(e) => return tracing::warn!("clipboard: {e}"),
        };
        let set = b.set();
        #[cfg(target_os = "linux")]
        let set = {
            use arboard::SetExtLinux;
            if sensitive {
                set.exclude_from_history()
            } else {
                set
            }
        };
        #[cfg(windows)]
        let set = {
            use arboard::SetExtWindows;
            if sensitive {
                set.exclude_from_history()
                    .exclude_from_cloud()
                    .exclude_from_monitoring()
            } else {
                set
            }
        };
        #[cfg(not(any(target_os = "linux", windows)))]
        let _ = sensitive;
        if let Err(e) = set.text(text.to_string()) {
            return tracing::warn!("clipboard: {e}");
        }
        if expire_s > 0 {
            let text = text.to_string();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(expire_s.into()));
                if let Ok(mut b) = arboard::Clipboard::new()
                    && b.get_text().is_ok_and(|t| t == text)
                {
                    let _ = b.clear();
                }
            });
        }
    }

    /// The clipboard holds a password manager's copy (Windows and Linux password managers mark
    /// those).
    pub fn secret() -> bool {
        secret_on_clipboard()
    }

    /// The current clipboard text, if any.
    pub fn text() -> Option<String> {
        arboard::Clipboard::new().ok()?.get_text().ok()
    }
}

#[cfg(windows)]
fn secret_on_clipboard() -> bool {
    use windows::Win32::System::DataExchange::{
        IsClipboardFormatAvailable, RegisterClipboardFormatW,
    };
    use windows::core::w;
    // SAFETY: plain Win32 calls with a static string; no clipboard is opened.
    unsafe {
        let f = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        f != 0 && IsClipboardFormatAvailable(f).is_ok()
    }
}

/// Password managers on Linux (KeePassXC, KDE's Klipper-aware apps) offer an extra
/// `x-kde-passwordManagerHint` type on a secret they copy. arboard can't list types, so ask the
/// X server (or XWayland) for the clipboard's TARGETS. With no X display this can't tell, and
/// the copy is treated as ordinary text.
#[cfg(target_os = "linux")]
fn secret_on_clipboard() -> bool {
    x11_clipboard_targets().is_some_and(|t| t.iter().any(|n| n == PASSWORD_HINT))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn secret_on_clipboard() -> bool {
    false
}

/// The clipboard type password managers on Linux add to a secret.
#[cfg(target_os = "linux")]
const PASSWORD_HINT: &str = "x-kde-passwordManagerHint";

/// The type names the clipboard's owner offers, or `None` when there is no X display.
#[cfg(target_os = "linux")]
fn x11_clipboard_targets() -> Option<Vec<String>> {
    use std::time::Instant;
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, WindowClass};

    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let atom = |name: &[u8]| -> Option<u32> {
        Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom)
    };
    let (clipboard, targets, prop) = (
        atom(b"CLIPBOARD")?,
        atom(b"TARGETS")?,
        atom(b"FERRY_CLIPBOARD_TARGETS")?,
    );
    let win = conn.generate_id().ok()?;
    conn.create_window(
        0,
        win,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new(),
    )
    .ok()?;
    let _ = conn.convert_selection(win, clipboard, targets, prop, x11rb::CURRENT_TIME);
    let _ = conn.flush();
    // the owner answers at once; a hung one must not hold up clipboard sync
    let deadline = Instant::now() + Duration::from_millis(300);
    let answered = loop {
        match conn.poll_for_event() {
            Ok(Some(Event::SelectionNotify(e))) if e.requestor == win => {
                break e.property != x11rb::NONE;
            }
            Ok(Some(_)) => {}
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => break false,
        }
    };
    let mut names = Vec::new();
    if answered
        && let Ok(Ok(reply)) = conn
            .get_property(true, win, prop, AtomEnum::ATOM, 0, 1024)
            .map(|c| c.reply())
        && let Some(atoms) = reply.value32()
    {
        for a in atoms {
            if let Ok(Ok(n)) = conn.get_atom_name(a).map(|c| c.reply()) {
                names.push(String::from_utf8_lossy(&n.name).into_owned());
            }
        }
    }
    let _ = conn.destroy_window(win);
    let _ = conn.flush();
    Some(names)
}
