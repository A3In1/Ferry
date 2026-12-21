//! P12: new-phone mode (`migrate/1`), moving photos, videos, contacts, calendars and files from
//! an old phone to a new one after setup, iPhone to Android and back.
//!
//! The old phone's app builds the inventory (counts and sizes per category) and the user ticks
//! categories there. The app then exports items to files in small chunks (photos and videos as
//! originals with the capture date as the file's modified time, contacts as one vCard,
//! calendars as one iCalendar file) and sends each chunk with [`crate::node::Node::send_migrate`]:
//! a file.manifest/1 batch with origin MIGRATE, each entry's kind set from its category. The
//! sender keeps a ledger of item ids that arrived, so a run that stops resumes where it was.
//!
//! The new phone turns new-phone mode on for that phone only
//! ([`crate::node::Node::set_migrate_from`]): its batches are accepted without asking, entries
//! whose content it already imported are skipped (duplicates by hash), and each placed file goes
//! to the app's importer (MediaStore, ContactsContract and CalendarContract on Android; PhotoKit,
//! Contacts and EventKit on iPhone). At the end the old phone sends a MigrateReport event: what
//! moved, and what can't, with the official route for each where there is one.

pub mod cards;

use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};

use crate::proto::{MigrateMoved, MigrateReport, MigrateSkipped, entry::Kind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Photos,
    Videos,
    Contacts,
    Calendars,
    Files,
}

impl Category {
    pub const ALL: [Category; 5] = [
        Self::Photos,
        Self::Videos,
        Self::Contacts,
        Self::Calendars,
        Self::Files,
    ];

    /// The name on the wire (MigrateMoved.category) and the top folder in the batch.
    pub fn name(self) -> &'static str {
        match self {
            Self::Photos => "photos",
            Self::Videos => "videos",
            Self::Contacts => "contacts",
            Self::Calendars => "calendars",
            Self::Files => "files",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == s)
    }

    pub fn kind(self) -> Kind {
        match self {
            Self::Photos => Kind::Photo,
            Self::Videos => Kind::Video,
            Self::Contacts => Kind::ContactsVcf,
            Self::Calendars => Kind::CalendarIcs,
            Self::Files => Kind::File,
        }
    }

    pub fn from_kind(k: Kind) -> Self {
        match k {
            Kind::Photo => Self::Photos,
            Kind::Video => Self::Videos,
            Kind::ContactsVcf => Self::Contacts,
            Kind::CalendarIcs => Self::Calendars,
            Kind::File => Self::Files,
        }
    }

    /// The category of a received entry's folder (`photos/2024`, `files/Documents`, ...).
    pub fn from_folder(folder: &str) -> Self {
        Self::from_name(folder.split('/').next().unwrap_or_default()).unwrap_or(Self::Files)
    }
}

/// One thing to move, exported to a file by the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateItem {
    /// Stable id on the old phone (MediaStore id, PHAsset local identifier, "contacts").
    pub id: String,
    pub category: Category,
    /// The exported file; its modified time is the item's date.
    pub path: PathBuf,
    /// The name it should have on the new phone; for files, may include sub-folders.
    pub name: String,
}

impl MigrateItem {
    /// The batch name: `<category>/<name>`, so the receiver knows the category and folders.
    pub fn shown_as(&self) -> String {
        format!(
            "{}/{}",
            self.category.name(),
            self.name.trim_start_matches('/')
        )
    }
}

/// A set of strings kept in a file, one per line, appended as they're added (crash-safe enough:
/// a torn last line only repeats one item).
#[derive(Debug)]
pub struct Ledger {
    path: PathBuf,
    seen: Mutex<HashSet<String>>,
}

impl Ledger {
    pub fn open(path: &Path) -> Result<Self> {
        let seen = match std::fs::read_to_string(path) {
            Ok(s) => s.lines().map(str::to_string).collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashSet::new(),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        Ok(Self {
            path: path.to_path_buf(),
            seen: Mutex::new(seen),
        })
    }

    pub fn contains(&self, key: &str) -> bool {
        self.seen.lock().unwrap().contains(key)
    }

    pub fn add(&self, keys: impl IntoIterator<Item = String>) -> Result<()> {
        let mut seen = self.seen.lock().unwrap();
        let new: Vec<String> = keys
            .into_iter()
            .filter(|k| !k.contains('\n') && seen.insert(k.clone()))
            .collect();
        if new.is_empty() {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        for k in new {
            writeln!(f, "{k}")?;
        }
        f.sync_data()?;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Forgets everything (a new run from the start).
    pub fn clear(&self) -> Result<()> {
        self.seen.lock().unwrap().clear();
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

/// The sender's ledger for one new phone: ids of items that arrived.
pub fn sent_ledger(dir: &Path, peer: &str) -> Result<Ledger> {
    let short: String = peer
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .collect();
    Ledger::open(&dir.join(format!("sent-{short}.txt")))
}

/// The receiver's ledger: BLAKE3 hashes of content already imported (duplicates are skipped).
pub fn imported_ledger(dir: &Path) -> Result<Ledger> {
    Ledger::open(&dir.join("imported.txt"))
}

/// What the new phone's app does with a placed file (import it into Photos, Contacts, ...).
/// Returns false if the import failed; the file stays where it was placed.
pub type ImportFn = Arc<dyn Fn(&Path, Category, i64) -> bool + Send + Sync>;

/// New-phone mode on the receiving phone.
#[derive(Clone)]
pub struct MigrateTarget {
    pub from: String,
    pub import: ImportFn,
    pub imported: Arc<Ledger>,
}

/// The things only the official tools (or nothing) can move, for the report.
pub fn standard_skips(from_platform: &str, to_platform: &str) -> Vec<MigrateSkipped> {
    let apple = |p: &str| p == "ios" || p == "ipados";
    let route = match (apple(from_platform), apple(to_platform)) {
        (true, false) => {
            "During the Android phone's setup: Transfer to Android on the iPhone (iOS 26.3 or later, Android 17), or Google's cable route"
        }
        (false, true) => "During the iPhone's setup: Move to iOS on the Android phone",
        _ => "During the new phone's setup, with its own transfer tool",
    };
    let s = |what: &str, reason: &str, route: &str| MigrateSkipped {
        what: what.into(),
        count: 0,
        reason: reason.into(),
        route: route.into(),
    };
    vec![
        s(
            "Messages",
            "Only the phone's own setup tools can move them",
            route,
        ),
        s(
            "Call history",
            "Only the phone's own setup tools can move it",
            route,
        ),
        s(
            "App data",
            "Apps keep their data to themselves",
            "Sign in to each app, or use its own backup",
        ),
        s(
            "Paid apps",
            "Purchases belong to each store",
            "Get them again from the other store; some developers move purchases",
        ),
        s(
            "Health data",
            "Health data stays with the phone's own health app",
            "",
        ),
    ]
}

/// Builds the report as the run goes.
#[derive(Debug, Default)]
pub struct ReportBuilder {
    moved: BTreeMap<Category, (u64, u64)>,
    skipped: Vec<MigrateSkipped>,
}

impl ReportBuilder {
    pub fn moved(&mut self, c: Category, count: u64, bytes: u64) {
        let m = self.moved.entry(c).or_default();
        m.0 += count;
        m.1 += bytes;
    }

    /// Items the old phone couldn't export (iCloud-only photos not downloaded, unreadable files).
    pub fn skipped(&mut self, what: &str, count: u64, reason: &str, route: &str) {
        if let Some(s) = self
            .skipped
            .iter_mut()
            .find(|s| s.what == what && s.reason == reason)
        {
            s.count += count;
            return;
        }
        self.skipped.push(MigrateSkipped {
            what: what.into(),
            count,
            reason: reason.into(),
            route: route.into(),
        });
    }

    pub fn finish(mut self, finished: bool, from: &str, to: &str) -> MigrateReport {
        self.skipped.extend(standard_skips(from, to));
        MigrateReport {
            moved: self
                .moved
                .into_iter()
                .map(|(c, (count, bytes))| MigrateMoved {
                    category: c.name().into(),
                    count,
                    bytes,
                })
                .collect(),
            skipped: self.skipped,
            finished,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_map_both_ways() {
        for c in Category::ALL {
            assert_eq!(Category::from_name(c.name()), Some(c));
            assert_eq!(Category::from_kind(c.kind()), c);
        }
        assert_eq!(Category::from_folder("photos/2024/May"), Category::Photos);
        assert_eq!(Category::from_folder("whatever"), Category::Files);
        let item = MigrateItem {
            id: "1".into(),
            category: Category::Files,
            path: "/tmp/x".into(),
            name: "/Documents/a.pdf".into(),
        };
        assert_eq!(item.shown_as(), "files/Documents/a.pdf");
    }

    #[test]
    fn ledger_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let l = sent_ledger(dir.path(), "abc-123").unwrap();
        assert!(l.is_empty());
        l.add(["a".to_string(), "b".into(), "a".into(), "bad\nid".into()])
            .unwrap();
        assert_eq!(l.len(), 2);
        let again = sent_ledger(dir.path(), "abc-123").unwrap();
        assert!(again.contains("a") && again.contains("b") && !again.contains("bad\nid"));
        again.clear().unwrap();
        assert!(sent_ledger(dir.path(), "abc-123").unwrap().is_empty());
    }

    #[test]
    fn report_has_what_moved_and_the_official_routes() {
        let mut r = ReportBuilder::default();
        r.moved(Category::Photos, 2, 10);
        r.moved(Category::Photos, 1, 5);
        r.moved(Category::Contacts, 1, 3);
        r.skipped("iCloud-only photos", 3, "Not downloaded to the iPhone", "");
        r.skipped("iCloud-only photos", 2, "Not downloaded to the iPhone", "");
        let rep = r.finish(true, "ios", "android");
        assert_eq!(rep.moved[0].category, "photos");
        assert_eq!((rep.moved[0].count, rep.moved[0].bytes), (3, 15));
        assert_eq!(rep.moved[1].category, "contacts");
        assert_eq!(rep.skipped[0].count, 5);
        let msgs = rep.skipped.iter().find(|s| s.what == "Messages").unwrap();
        assert!(msgs.route.contains("Transfer to Android"));
        let back = standard_skips("android", "ios");
        assert!(back[0].route.contains("Move to iOS"));
    }
}
