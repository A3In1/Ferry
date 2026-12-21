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
                    if me.echo.lock().unwrap().should_send(&text) {
                        changed(text);
                    }
                }
            })
            .expect("spawn clipboard thread");
    }

    /// Text from a peer: put it on the clipboard without sending it back.
    pub fn set(&self, text: &str) {
        self.echo.lock().unwrap().received(text);
        match arboard::Clipboard::new() {
            Ok(mut b) => {
                if let Err(e) = b.set_text(text.to_string()) {
                    tracing::warn!("clipboard: {e}");
                }
            }
            Err(e) => tracing::warn!("clipboard: {e}"),
        }
    }

    /// The current clipboard text, if any.
    pub fn text() -> Option<String> {
        arboard::Clipboard::new().ok()?.get_text().ok()
    }
}
