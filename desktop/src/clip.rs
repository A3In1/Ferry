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

    /// The clipboard holds a password manager's copy (Windows marks those).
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

/// Linux has no portable way to list the clipboard's types through arboard; password managers
/// there usually clear their copy themselves.
#[cfg(not(windows))]
fn secret_on_clipboard() -> bool {
    false
}
