//! Do Not Disturb sync with the phone (Phase 6 on Windows and Linux), off until the person turns
//! it on. Linux: GNOME's "show banners" switch, or KDE's notification inhibition. Windows 11:
//! a Focus session, which turns on Do Not Disturb. Other desktops have no switch Ferry can use.

/// Which switch this desktop has, for the window's wording ("" = none).
pub fn mechanism() -> &'static str {
    imp::mechanism()
}

/// This computer's Do Not Disturb now, if it can be read.
pub fn get() -> Option<bool> {
    imp::get()
}

/// Turns this computer's Do Not Disturb on or off.
pub fn set(on: bool) -> Result<(), String> {
    imp::set(on)
}

/// Keeps the two sides from echoing each other: the computer's own changes go to the phone, the
/// ones Ferry made because the phone changed don't.
#[derive(Debug, Default)]
pub struct Follow {
    /// What this computer last showed.
    seen: Option<bool>,
    /// What Ferry last set here because of the phone.
    set_by_phone: Option<bool>,
}

impl Follow {
    /// The phone changed: `Some(on)` = set the computer to that.
    pub fn phone_changed(&mut self, on: bool) -> Option<bool> {
        if self.seen == Some(on) {
            return None;
        }
        self.set_by_phone = Some(on);
        Some(on)
    }

    /// A reading of the computer's state: `Some(on)` = tell the phones.
    pub fn computer_read(&mut self, now: bool) -> Option<bool> {
        if self.seen == Some(now) {
            return None;
        }
        let first = self.seen.is_none();
        self.seen = Some(now);
        if self.set_by_phone.take() == Some(now) || first {
            // our own change, or the state when sync started: not news for the phone
            return None;
        }
        Some(now)
    }
}

/// `gsettings get org.gnome.desktop.notifications show-banners` → Do Not Disturb.
pub fn gnome_dnd(out: &str) -> Option<bool> {
    match out.trim() {
        "true" => Some(false),
        "false" => Some(true),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::process::Command;
    use std::sync::Mutex;

    const SCHEMA: &str = "org.gnome.desktop.notifications";

    fn desktop() -> String {
        std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_ascii_lowercase()
    }

    fn gnome() -> bool {
        let d = desktop();
        (d.contains("gnome") || d.contains("unity") || d.contains("budgie"))
            && Command::new("gsettings")
                .args(["get", SCHEMA, "show-banners"])
                .output()
                .is_ok_and(|o| o.status.success())
    }

    fn kde() -> bool {
        desktop().contains("kde")
    }

    pub fn mechanism() -> &'static str {
        if gnome() {
            "gnome"
        } else if kde() {
            "kde"
        } else {
            ""
        }
    }

    pub fn get() -> Option<bool> {
        if gnome() {
            let o = Command::new("gsettings")
                .args(["get", SCHEMA, "show-banners"])
                .output()
                .ok()?;
            return super::gnome_dnd(&String::from_utf8_lossy(&o.stdout));
        }
        if kde() {
            return kde::inhibited();
        }
        None
    }

    pub fn set(on: bool) -> Result<(), String> {
        if gnome() {
            let ok = Command::new("gsettings")
                .args([
                    "set",
                    SCHEMA,
                    "show-banners",
                    if on { "false" } else { "true" },
                ])
                .status()
                .is_ok_and(|s| s.success());
            return if ok {
                Ok(())
            } else {
                Err("GNOME didn't take the change".into())
            };
        }
        if kde() {
            return kde::set(on);
        }
        Err("This desktop has no Do Not Disturb switch Ferry can use".into())
    }

    /// KDE Plasma: an inhibition lasts while the D-Bus connection that asked for it is open.
    mod kde {
        use super::Mutex;
        use zbus::blocking::{Connection, Proxy};

        static HELD: Mutex<Option<(Connection, u32)>> = Mutex::new(None);

        fn proxy(c: &Connection) -> zbus::Result<Proxy<'_>> {
            Proxy::new(
                c,
                "org.freedesktop.Notifications",
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
            )
        }

        pub fn inhibited() -> Option<bool> {
            let c = Connection::session().ok()?;
            proxy(&c).ok()?.get_property::<bool>("Inhibited").ok()
        }

        pub fn set(on: bool) -> Result<(), String> {
            let mut held = HELD.lock().unwrap();
            if on {
                if held.is_some() {
                    return Ok(());
                }
                let c = Connection::session().map_err(|e| e.to_string())?;
                let hints: std::collections::HashMap<&str, zbus::zvariant::Value<'_>> =
                    Default::default();
                let cookie: u32 = proxy(&c)
                    .map_err(|e| e.to_string())?
                    .call(
                        "Inhibit",
                        &("ferry", "Your phone is on Do Not Disturb", hints),
                    )
                    .map_err(|e| e.to_string())?;
                *held = Some((c, cookie));
            } else if let Some((c, cookie)) = held.take() {
                let _: () = proxy(&c)
                    .map_err(|e| e.to_string())?
                    .call("UnInhibit", &(cookie,))
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
mod imp {
    use windows::UI::Shell::FocusSessionManager;

    fn manager() -> Option<FocusSessionManager> {
        if !FocusSessionManager::IsSupported().unwrap_or(false) {
            return None;
        }
        FocusSessionManager::GetDefault().ok()
    }

    pub fn mechanism() -> &'static str {
        if manager().is_some() { "focus" } else { "" }
    }

    pub fn get() -> Option<bool> {
        manager()?.IsFocusActive().ok()
    }

    pub fn set(on: bool) -> Result<(), String> {
        let m = manager().ok_or("This version of Windows has no Focus sessions")?;
        if on {
            m.TryStartFocusSession()
                .map(|_| ())
                .map_err(|e| e.to_string())
        } else {
            m.DeactivateFocus().map_err(|e| e.to_string())
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    pub fn mechanism() -> &'static str {
        ""
    }
    pub fn get() -> Option<bool> {
        None
    }
    pub fn set(_: bool) -> Result<(), String> {
        Err("not on this system".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnome_reading() {
        assert_eq!(gnome_dnd("true\n"), Some(false));
        assert_eq!(gnome_dnd("false"), Some(true));
        assert_eq!(gnome_dnd("No such schema"), None);
    }

    #[test]
    fn no_echo() {
        let mut f = Follow::default();
        // the first reading is where sync starts, not a change
        assert_eq!(f.computer_read(false), None);
        // phone turns it on: the computer follows; the reading that shows it isn't sent back
        assert_eq!(f.phone_changed(true), Some(true));
        assert_eq!(f.computer_read(true), None);
        // the person turns it off here: the phones hear
        assert_eq!(f.computer_read(false), Some(false));
        assert_eq!(f.computer_read(false), None);
        // the phone reports what the computer already shows: nothing to do
        assert_eq!(f.phone_changed(false), None);
        // turned on here, then the phone echoes it back
        assert_eq!(f.computer_read(true), Some(true));
        assert_eq!(f.phone_changed(true), None);
    }
}
