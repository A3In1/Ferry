//! Feature negotiation and the capability table (T2, T50).
//!
//! Each side lists the optional behaviours it speaks in `Hello.features`; a behaviour is used
//! only when both lists have it, so `PROTOCOL_VERSION` stays 1 and a peer built before a feature
//! (which sends no list at all) simply never sees it. The capability table that the apps show,
//! and that the docs publish, is generated from the same lists plus each side's platform, so no
//! app offers what the other device can't do.

use std::collections::BTreeSet;

/// Control messages after Hello on channel 0 (LinkInfo updates, settings, upgrades).
pub const CONTROL_V2: &str = "control.v2/1";
/// One long-lived, ordered events stream per direction, prioritised over file data.
pub const EVENTS_ORDERED: &str = "events.ordered/1";
/// Manifest, verified chunks, packs and atomic placement (P2).
pub const FILE_MANIFEST: &str = "file.manifest/1";
/// Direct Wi-Fi upgrade (P5); offered only when the app gave the core its radios.
pub const LINK_UPGRADE: &str = "link.upgrade/1";
/// Instant hotspot: an Android phone shares its hotspot's name with a computer it allows, and
/// the computer asks for it when its internet drops (HotspotDetails, HotspotRequest).
pub const NET_HOTSPOT: &str = "net.hotspot/1";
/// Photos and scans from the phone: recent photos, and a photo or a scan taken for a computer
/// (PhotoListRequest, PhotoList, PhotoGet, CaptureRequest, CaptureResult).
pub const MEDIA_PHOTOS: &str = "media.photos/1";
/// The Phone Link rule (P8.4): PhoneLinkState from a Windows computer.
pub const PHONELINK: &str = "phonelink/1";
/// Cursor and keyboard over datagrams between computers (P9).
pub const SCREEN_FSP2: &str = "screen.fsp2/1";
/// Later phases; listed so the table and tests know their names. Not spoken by this build.
pub const MEDIA_CAMERA: &str = "media.camera/1";
/// Phone audio played on a computer (PCM over channel 0x06).
pub const MEDIA_AUDIO: &str = "media.audio/1";
pub const MIGRATE: &str = "migrate/1";

/// Features this build speaks, advertised in every Hello.
pub const SUPPORTED: &[&str] = &[
    CONTROL_V2,
    EVENTS_ORDERED,
    FILE_MANIFEST,
    LINK_UPGRADE,
    NET_HOTSPOT,
    MEDIA_PHOTOS,
    PHONELINK,
    SCREEN_FSP2,
    MEDIA_CAMERA,
    MEDIA_AUDIO,
    MIGRATE,
];

/// What both sides speak, sorted. Unknown strings are kept: a newer pair agrees on them.
pub fn intersect(ours: &[String], theirs: &[String]) -> Vec<String> {
    let theirs: BTreeSet<&str> = theirs.iter().map(String::as_str).collect();
    let both: BTreeSet<&str> = ours
        .iter()
        .map(String::as_str)
        .filter(|f| theirs.contains(f))
        .collect();
    both.into_iter().map(str::to_string).collect()
}

/// The platform this build runs on, as sent in `Hello.platform`. iOS and iPadOS apps set
/// theirs explicitly (both compile as `ios`).
pub fn this_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macos",
        "ios" => "ios",
        "android" => "android",
        "windows" => "windows",
        _ => "linux",
    }
}

fn is_phone(p: &str) -> bool {
    matches!(p, "android" | "ios" | "ipados")
}

fn is_apple(p: &str) -> bool {
    matches!(p, "macos" | "ios" | "ipados")
}

fn is_computer(p: &str) -> bool {
    matches!(p, "macos" | "windows" | "linux")
}

/// One row of the capability table: a user-facing feature between this device and a peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    /// Stable id the apps key their UI on ("files", "clipboard", ...).
    pub id: &'static str,
    pub label: &'static str,
    /// True when both devices can do it now (wire features agreed, platforms allow it).
    pub available: bool,
    /// Why not, in plain words, when unavailable; empty otherwise.
    pub reason: String,
}

/// One side of a session as the table needs it.
#[derive(Debug, Clone, Default)]
pub struct Side {
    pub platform: String,
    pub features: Vec<String>,
}

struct Row {
    id: &'static str,
    label: &'static str,
    /// Wire features both sides must list (empty = built before negotiation, always there).
    needs: &'static [&'static str],
    /// Whether the platforms of the two sides allow it, in either direction.
    pair_ok: fn(&str, &str) -> bool,
    pair_reason: &'static str,
}

const ROWS: &[Row] = &[
    Row {
        id: "files",
        label: "Files and folders",
        needs: &[],
        pair_ok: |_, _| true,
        pair_reason: "",
    },
    Row {
        id: "clipboard",
        label: "Clipboard",
        needs: &[],
        pair_ok: |_, _| true,
        pair_reason: "",
    },
    Row {
        id: "links",
        label: "Links and Continue on",
        needs: &[],
        pair_ok: |_, _| true,
        pair_reason: "",
    },
    Row {
        id: "phone_notifications",
        label: "Phone notifications, texts and codes",
        needs: &[],
        pair_ok: |a, b| (a == "android" && is_computer(b)) || (b == "android" && is_computer(a)),
        pair_reason: "needs an Android phone with a computer (iPhone arrives in P7)",
    },
    Row {
        id: "calls",
        label: "Calls",
        needs: &[],
        pair_ok: |a, b| (a == "android" && is_computer(b)) || (b == "android" && is_computer(a)),
        pair_reason: "needs an Android phone with a computer (iPhone arrives in P7)",
    },
    Row {
        id: "control_screen",
        label: "Cursor and keyboard",
        needs: &[],
        pair_ok: |a, b| is_computer(a) || is_computer(b),
        pair_reason: "needs a computer on one side",
    },
    Row {
        id: "direct_link",
        label: "Nearby with no shared Wi-Fi",
        needs: &[LINK_UPGRADE],
        // neither Apple device can host; two of them use AWDL natively instead
        pair_ok: |a, b| !(is_apple(a) && is_apple(b)),
        pair_reason: "two Apple devices use AirDrop's own direct link instead",
    },
    Row {
        id: "instant_hotspot",
        label: "Instant hotspot",
        needs: &[NET_HOTSPOT],
        // an iPhone's Personal Hotspot is Apple's own (Instant Hotspot on a Mac)
        pair_ok: |a, b| (a == "android" && is_computer(b)) || (b == "android" && is_computer(a)),
        pair_reason: "needs an Android phone with a computer",
    },
    Row {
        id: "phone_photos",
        label: "Photos and scans from the phone",
        needs: &[MEDIA_PHOTOS],
        // an iPhone has Apple's own Continuity Camera with a Mac
        pair_ok: |a, b| (a == "android" && is_computer(b)) || (b == "android" && is_computer(a)),
        pair_reason: "needs an Android phone with a computer",
    },
    Row {
        id: "camera",
        label: "Phone as camera",
        needs: &[MEDIA_CAMERA],
        pair_ok: |a, b| (is_phone(a) && is_computer(b)) || (is_phone(b) && is_computer(a)),
        pair_reason: "needs a phone with a computer",
    },
    Row {
        id: "phone_audio",
        label: "Phone sound on a computer",
        needs: &[MEDIA_AUDIO],
        // Android shares other apps' sound (AudioPlaybackCapture); iOS lets no app do that
        pair_ok: |a, b| (a == "android" && is_computer(b)) || (b == "android" && is_computer(a)),
        pair_reason: "needs an Android phone with a computer",
    },
    Row {
        id: "new_phone",
        label: "New-phone mode",
        needs: &[MIGRATE],
        pair_ok: |a, b| is_phone(a) && is_phone(b),
        pair_reason: "needs two phones",
    },
];

/// The capability table between `ours` and `theirs`.
pub fn table(ours: &Side, theirs: &Side) -> Vec<Capability> {
    let both = intersect(&ours.features, &theirs.features);
    ROWS.iter()
        .map(|r| {
            let missing: Vec<&str> = r
                .needs
                .iter()
                .copied()
                .filter(|f| !both.iter().any(|b| b == f))
                .collect();
            let pair = (r.pair_ok)(&ours.platform, &theirs.platform);
            let reason = if !pair {
                r.pair_reason.to_string()
            } else if !missing.is_empty() {
                format!("not supported by both apps yet ({})", missing.join(", "))
            } else {
                String::new()
            };
            Capability {
                id: r.id,
                label: r.label,
                available: reason.is_empty(),
                reason,
            }
        })
        .collect()
}

const PLATFORMS: &[(&str, &str)] = &[
    ("android", "Android"),
    ("ios", "iPhone and iPad"),
    ("macos", "macOS"),
    ("windows", "Windows"),
    ("linux", "Linux"),
];

/// The published table: for every pair of platforms, which features this build offers when both
/// sides run it. Markdown, one section per feature (`ferry capabilities` prints it).
pub fn published_markdown() -> String {
    let side = |p: &str| Side {
        platform: p.into(),
        features: SUPPORTED.iter().map(|s| s.to_string()).collect(),
    };
    let mut out = String::from(
        "# Ferry capability table\n\nGenerated by `ferry capabilities` from this build's features \
         and the platform rules in core/src/capabilities.rs; regenerate it after changing either. \
         It says what the protocol allows between two Ferry apps of this build: ✅ = available, \
         – = not for this pair of platforms, ⏳ = a later phase. Apps exist today for Android and \
         macOS; Windows and Linux arrive in P6, iPhone and iPad in P7.\n",
    );
    for (i, r) in ROWS.iter().enumerate() {
        out += &format!("\n## {}\n\n| |", r.label);
        for (_, name) in PLATFORMS {
            out += &format!(" {name} |");
        }
        out += "\n|---|";
        out += &"---|".repeat(PLATFORMS.len());
        out += "\n";
        for (a, an) in PLATFORMS {
            out += &format!("| **{an}** |");
            for (b, _) in PLATFORMS {
                let row = &table(&side(a), &side(b))[i];
                let cell = if row.available {
                    "✅"
                } else if (r.pair_ok)(a, b) {
                    "⏳"
                } else {
                    "–"
                };
                out += &format!(" {cell} |");
            }
            out += "\n";
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn intersection_both_ways() {
        let a = s(&[CONTROL_V2, EVENTS_ORDERED, "future.thing/1"]);
        let b = s(&[EVENTS_ORDERED, "future.thing/1", FILE_MANIFEST]);
        assert_eq!(intersect(&a, &b), s(&[EVENTS_ORDERED, "future.thing/1"]));
        assert_eq!(intersect(&b, &a), intersect(&a, &b));
        // a peer built before negotiation sends no list: nothing optional is used
        assert!(intersect(&a, &[]).is_empty());
        assert!(intersect(&[], &a).is_empty());
    }

    #[test]
    fn table_follows_features_and_platforms() {
        let mac = Side {
            platform: "macos".into(),
            features: s(SUPPORTED),
        };
        let phone = Side {
            platform: "android".into(),
            features: s(SUPPORTED),
        };
        let row = |t: &[Capability], id: &str| t.iter().find(|c| c.id == id).unwrap().clone();
        let t = table(&mac, &phone);
        assert!(row(&t, "files").available);
        assert!(row(&t, "calls").available);
        assert!(row(&t, "direct_link").available);
        assert!(!row(&t, "new_phone").available);
        // symmetric
        assert_eq!(table(&phone, &mac), t);

        // an app without radios doesn't list link.upgrade/1: both must list it
        let mut older = phone.clone();
        older.features.retain(|f| f != LINK_UPGRADE);
        let r = row(&table(&mac, &older), "direct_link");
        assert!(!r.available && r.reason.contains(LINK_UPGRADE));
        // two Apple devices: never, whatever they list
        let iphone = Side {
            platform: "ios".into(),
            features: s(SUPPORTED),
        };
        assert!(!row(&table(&mac, &iphone), "direct_link").available);

        let pc = Side {
            platform: "linux".into(),
            features: vec![],
        };
        assert!(!row(&table(&mac, &pc), "calls").available);
        assert!(row(&table(&mac, &pc), "files").available);
    }

    /// docs/capabilities.md is the published copy; it must match this build.
    #[test]
    fn published_table_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/capabilities.md");
        let md = published_markdown();
        if std::env::var_os("FERRY_UPDATE_VECTORS").is_some() {
            std::fs::write(&path, &md).unwrap();
        }
        assert!(
            std::fs::read_to_string(&path).unwrap() == md,
            "docs/capabilities.md is stale: run `ferry capabilities > docs/capabilities.md`"
        );
    }

    #[test]
    fn published_table_has_every_pair() {
        let md = published_markdown();
        assert_eq!(md.matches("\n## ").count(), ROWS.len());
        assert!(
            md.contains("| **Android** | ✅ | ✅ | ✅ | ✅ | ✅ |"),
            "{md}"
        );
    }
}
