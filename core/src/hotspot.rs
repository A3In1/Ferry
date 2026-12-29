//! Instant hotspot, the computer's side: when to ask a paired Android phone for its hotspot and
//! when to try joining it. Pure and clock-driven, so the Mac, Windows and Linux apps behave the
//! same and the rules are tested once here.
//!
//! Android lets no app switch the hotspot on, so "ask" means a notification on the phone that
//! opens its hotspot setting; the computer then keeps trying to join the network the phone
//! shared (`HotspotDetails`) for a few minutes. Nothing happens unless the phone shared its
//! hotspot with this computer, and the automatic part runs only while the person turned it on
//! on the computer.

/// How long the internet has to be gone before anything happens (network blips, a Wi-Fi
/// roaming between access points, a captive page reloading).
pub const GRACE_MS: u64 = 15_000;
/// How long the computer keeps trying to join after asking.
pub const JOIN_WINDOW_MS: u64 = 180_000;
/// Between join attempts (each one is a scan and a connect).
pub const JOIN_EVERY_MS: u64 = 10_000;
/// Still offline after this long: ask the phone again.
pub const ASK_AGAIN_MS: u64 = 300_000;
/// At most this many automatic asks in one stretch offline, so a phone left in a drawer
/// doesn't buzz all afternoon.
pub const MAX_AUTO_ASKS: u32 = 3;

/// What the app should do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// Send `HotspotRequest { automatic }` to the phone, then try to join.
    AskPhone {
        automatic: bool,
    },
    /// Try to join the phone's hotspot now (it may not be on yet).
    TryJoin,
}

/// What the app tells the watch at every tick (every few seconds) or network change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inputs {
    /// The computer has a network to the internet (any adapter).
    pub online: bool,
    /// The phone that shared its hotspot is connected right now (over Bluetooth, typically).
    pub phone_reachable: bool,
    /// The phone has shared its hotspot's name with this computer.
    pub has_details: bool,
    /// The person turned on "join my phone's hotspot when the internet drops" here.
    pub automatic: bool,
    /// A monotonic clock in milliseconds.
    pub now_ms: u64,
}

#[derive(Debug, Default)]
pub struct Watch {
    offline_since: Option<u64>,
    /// Asked (or the person pressed "Use phone hotspot") at; join attempts run until
    /// `window_until`.
    window_until: Option<u64>,
    last_ask: Option<u64>,
    last_join: Option<u64>,
    auto_asks: u32,
    /// The person left the phone's hotspot by hand: no automatic asks until the computer is
    /// back online some other way.
    held: bool,
    /// The person pressed "Use phone hotspot" and the phone wasn't reachable; ask as soon as it is.
    pending_manual: bool,
}

impl Watch {
    pub fn new() -> Self {
        Self::default()
    }

    /// The person asked for the phone's hotspot (a menu item or a button).
    pub fn use_now(&mut self, now_ms: u64) {
        self.held = false;
        self.pending_manual = true;
        self.window_until = Some(now_ms + JOIN_WINDOW_MS);
        self.last_join = None;
    }

    /// The person left the phone's hotspot by hand.
    pub fn left_by_hand(&mut self) {
        self.held = true;
        self.pending_manual = false;
        self.window_until = None;
    }

    /// True while the computer is trying to join (for the app's status text).
    pub fn trying(&self, now_ms: u64) -> bool {
        self.window_until.is_some_and(|t| now_ms < t)
    }

    pub fn tick(&mut self, i: Inputs) -> Step {
        let now = i.now_ms;
        if i.online {
            // Back online (through the hotspot or anything else): a fresh start next time.
            *self = Self::default();
            return Step::Nothing;
        }
        if !i.has_details {
            self.pending_manual = false;
            self.window_until = None;
            return Step::Nothing;
        }
        let since = *self.offline_since.get_or_insert(now);

        if self.pending_manual && i.phone_reachable {
            self.pending_manual = false;
            self.last_ask = Some(now);
            self.last_join = Some(now);
            self.window_until = Some(now + JOIN_WINDOW_MS);
            return Step::AskPhone { automatic: false };
        }

        if i.automatic && !self.held && now.saturating_sub(since) >= GRACE_MS {
            let due = match self.last_ask {
                None => true,
                Some(t) => now.saturating_sub(t) >= ASK_AGAIN_MS,
            };
            if due && self.auto_asks < MAX_AUTO_ASKS {
                self.auto_asks += 1;
                self.last_ask = Some(now);
                self.last_join = Some(now);
                self.window_until = Some(now + JOIN_WINDOW_MS);
                // The phone may be out of reach (no Bluetooth on this computer, say); the
                // person may still turn the hotspot on, so the join attempts run anyway.
                return if i.phone_reachable {
                    Step::AskPhone { automatic: true }
                } else {
                    Step::TryJoin
                };
            }
        }

        match self.window_until {
            Some(t) if now < t => {
                let due = self
                    .last_join
                    .is_none_or(|j| now.saturating_sub(j) >= JOIN_EVERY_MS);
                if due {
                    self.last_join = Some(now);
                    Step::TryJoin
                } else {
                    Step::Nothing
                }
            }
            Some(_) => {
                self.window_until = None;
                Step::Nothing
            }
            None => Step::Nothing,
        }
    }
}

/// A hotspot name the computer will join: 1 to 32 bytes, no control characters. A WPA2
/// passphrase is 8 to 63 printable ASCII characters. Never an open network: a computer joins by
/// name, so anyone nearby could put up a network with that name and take its traffic.
pub fn valid_details(ssid: &str, password: &str) -> Result<(), &'static str> {
    if ssid.is_empty() || ssid.len() > 32 || ssid.chars().any(char::is_control) {
        return Err("The hotspot name should be 1 to 32 characters.");
    }
    if password.is_empty() {
        return Err(
            "Ferry shares only a hotspot with a password. Set one in the phone's hotspot settings.",
        );
    }
    if password.len() < 8
        || password.len() > 63
        || !password
            .chars()
            .all(|c| c.is_ascii() && !c.is_ascii_control())
    {
        return Err("The hotspot password should be 8 to 63 letters, digits or symbols.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(now_ms: u64, online: bool, phone: bool) -> Inputs {
        Inputs {
            online,
            phone_reachable: phone,
            has_details: true,
            automatic: true,
            now_ms,
        }
    }

    #[test]
    fn waits_out_blips_then_asks_and_tries_to_join() {
        let mut w = Watch::new();
        assert_eq!(w.tick(at(0, false, true)), Step::Nothing);
        assert_eq!(w.tick(at(10_000, false, true)), Step::Nothing);
        assert_eq!(w.tick(at(12_000, true, true)), Step::Nothing); // came back: start over
        assert_eq!(w.tick(at(13_000, false, true)), Step::Nothing);
        assert_eq!(
            w.tick(at(28_000, false, true)),
            Step::AskPhone { automatic: true }
        );
        assert_eq!(w.tick(at(30_000, false, true)), Step::Nothing);
        assert_eq!(w.tick(at(38_000, false, true)), Step::TryJoin);
        assert!(w.trying(38_000));
        // the window ends, then a second ask after five minutes
        assert_eq!(
            w.tick(at(28_000 + JOIN_WINDOW_MS + 1, false, true)),
            Step::Nothing
        );
        assert!(!w.trying(28_000 + JOIN_WINDOW_MS + 1));
        assert_eq!(
            w.tick(at(28_000 + ASK_AGAIN_MS, false, true)),
            Step::AskPhone { automatic: true }
        );
    }

    #[test]
    fn asks_at_most_three_times_per_stretch_offline() {
        let mut w = Watch::new();
        let mut asks = 0;
        for s in 0..(60 * 60) {
            if let Step::AskPhone { .. } = w.tick(at(s * 1000, false, true)) {
                asks += 1;
            }
        }
        assert_eq!(asks, MAX_AUTO_ASKS);
    }

    #[test]
    fn nothing_without_details_or_the_switch() {
        let mut w = Watch::new();
        for s in 0..100 {
            let mut i = at(s * 1000, false, true);
            i.has_details = false;
            assert_eq!(w.tick(i), Step::Nothing);
        }
        let mut w = Watch::new();
        for s in 0..100 {
            let mut i = at(s * 1000, false, true);
            i.automatic = false;
            assert_eq!(w.tick(i), Step::Nothing);
        }
    }

    #[test]
    fn unreachable_phone_still_tries_to_join() {
        let mut w = Watch::new();
        w.tick(at(0, false, false));
        assert_eq!(w.tick(at(GRACE_MS, false, false)), Step::TryJoin);
    }

    #[test]
    fn by_hand_asks_when_the_phone_is_reachable_and_leaving_holds_automatic() {
        let mut w = Watch::new();
        let mut i = at(0, false, false);
        i.automatic = false;
        w.use_now(0);
        assert_eq!(w.tick(i), Step::TryJoin); // phone out of reach: try anyway
        i.now_ms = 3_000;
        i.phone_reachable = true;
        assert_eq!(w.tick(i), Step::AskPhone { automatic: false });

        let mut w = Watch::new();
        w.tick(at(0, false, true));
        assert_eq!(
            w.tick(at(GRACE_MS, false, true)),
            Step::AskPhone { automatic: true }
        );
        w.left_by_hand();
        for s in 16..1000 {
            assert_eq!(w.tick(at(s * 1000, false, true)), Step::Nothing);
        }
        // back online some other way, then offline again: automatic again
        w.tick(at(1_000_000, true, true));
        w.tick(at(1_001_000, false, true));
        assert_eq!(
            w.tick(at(1_001_000 + GRACE_MS, false, true)),
            Step::AskPhone { automatic: true }
        );
    }

    #[test]
    fn details_are_checked() {
        assert!(valid_details("Pixel", "").is_err()); // open: anyone could pose as it
        assert!(valid_details("Pixel", "longenough").is_ok());
        assert!(valid_details("", "longenough").is_err());
        assert!(valid_details(&"x".repeat(33), "").is_err());
        assert!(valid_details("Pixel", "short").is_err());
        assert!(valid_details("Pixel", "pässwörter").is_err());
        assert!(valid_details("a\nb", "longenough").is_err());
    }
}
