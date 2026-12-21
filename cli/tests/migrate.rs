//! P12: new-phone mode between two phones (photos, contacts, resume, duplicates, report).

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use ferry_core::migrate::{Category, MigrateItem, ReportBuilder};
use ferry_core::node::Node;

type Imported = Arc<Mutex<Vec<(PathBuf, Category, i64)>>>;

fn export(dir: &Path, name: &str, body: &[u8], date_ms: u64) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    let t = SystemTime::UNIX_EPOCH + Duration::from_millis(date_ms);
    std::fs::File::options()
        .write(true)
        .open(&p)
        .unwrap()
        .set_modified(t)
        .unwrap();
    p
}

fn item(id: &str, c: Category, path: &Path, name: &str) -> MigrateItem {
    MigrateItem {
        id: id.into(),
        category: c,
        path: path.into(),
        name: name.into(),
    }
}

async fn wait_for(imported: &Imported, n: usize) {
    for _ in 0..100 {
        if imported.lock().unwrap().len() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("only {} imported", imported.lock().unwrap().len());
}

#[tokio::test]
async fn photos_and_contacts_move_and_resume() {
    let dir = tempfile::tempdir().unwrap();
    let old = Node::start(common::config(dir.path(), "old"))
        .await
        .unwrap();
    let new = Node::start(common::config(dir.path(), "new"))
        .await
        .unwrap();
    common::pair(&old, &new).await;
    let out = tempfile::tempdir().unwrap();
    let photo_date = 1_600_000_000_000u64;
    let photo = export(out.path(), "IMG_0001.HEIC", b"heic bytes", photo_date);
    let photo2 = export(
        out.path(),
        "IMG_0002.HEIC",
        b"second photo",
        photo_date + 1000,
    );
    let vcf = export(
        out.path(),
        "contacts.vcf",
        b"BEGIN:VCARD\r\nFN:Ana\r\nEND:VCARD\r\n",
        0,
    );

    // the new phone turns new-phone mode on for the old phone
    let imported: Imported = Arc::default();
    let rec = imported.clone();
    new.set_migrate_from(
        Some(&old.device_id()),
        Arc::new(move |p: &Path, c, ms| {
            rec.lock().unwrap().push((p.to_path_buf(), c, ms));
            true
        }),
    )
    .unwrap();

    let items = vec![
        item("asset-1", Category::Photos, &photo, "IMG_0001.HEIC"),
        item("contacts", Category::Contacts, &vcf, "contacts.vcf"),
    ];
    let sent = old.send_migrate(&new.device_id(), &items).await.unwrap();
    assert_eq!(sent.arrived, vec!["asset-1".to_string(), "contacts".into()]);
    assert!(sent.failed.is_empty());
    wait_for(&imported, 2).await;
    {
        let got = imported.lock().unwrap();
        let p = got.iter().find(|(_, c, _)| *c == Category::Photos).unwrap();
        assert_eq!(p.2, photo_date as i64, "the photo keeps its date");
        assert_eq!(std::fs::read(&p.0).unwrap(), b"heic bytes");
        assert!(got.iter().any(|(_, c, _)| *c == Category::Contacts));
    }

    // a stopped run starts again: what arrived is left out, the rest goes
    let more = vec![
        items[0].clone(),
        item("asset-2", Category::Photos, &photo2, "IMG_0002.HEIC"),
    ];
    assert_eq!(
        old.migrate_pending(&new.device_id(), &["asset-1".into(), "asset-2".into()])
            .unwrap(),
        vec!["asset-2".to_string()]
    );
    let sent = old.send_migrate(&new.device_id(), &more).await.unwrap();
    assert_eq!(sent.arrived, vec!["asset-2".to_string()]);
    wait_for(&imported, 3).await;

    // the same picture under another id (a duplicate in the library) isn't imported twice
    let dup = vec![item(
        "asset-9",
        Category::Photos,
        &photo,
        "IMG_0001 copy.HEIC",
    )];
    let sent = old.send_migrate(&new.device_id(), &dup).await.unwrap();
    assert_eq!(sent.arrived, vec!["asset-9".to_string()]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(imported.lock().unwrap().len(), 3);

    // the report goes to the new phone as an event
    let mut r = ReportBuilder::default();
    r.moved(Category::Photos, 2, 22);
    old.send_migrate_report(&new.device_id(), r.finish(true, "ios", "android"))
        .await
        .unwrap();

    // starting over forgets what moved
    old.migrate_reset(&new.device_id()).unwrap();
    assert_eq!(
        old.migrate_pending(&new.device_id(), &["asset-1".into()])
            .unwrap(),
        vec!["asset-1".to_string()]
    );
}

#[tokio::test]
async fn new_phone_mode_is_only_for_the_chosen_phone() {
    let dir = tempfile::tempdir().unwrap();
    let old = Node::start(common::config(dir.path(), "old"))
        .await
        .unwrap();
    let new = Node::start(common::config(dir.path(), "new"))
        .await
        .unwrap();
    let other = Node::start(common::config(dir.path(), "other"))
        .await
        .unwrap();
    common::pair(&old, &new).await;
    common::pair(&other, &new).await;
    let imported: Imported = Arc::default();
    let rec = imported.clone();
    new.set_migrate_from(
        Some(&old.device_id()),
        Arc::new(move |p: &Path, c, ms| {
            rec.lock().unwrap().push((p.to_path_buf(), c, ms));
            true
        }),
    )
    .unwrap();
    let out = tempfile::tempdir().unwrap();
    let p = export(out.path(), "a.jpg", b"a", 1);
    // another phone's MIGRATE batch is treated like any other file (not imported)
    let _ = other
        .send_migrate(
            &new.device_id(),
            &[item("x", Category::Photos, &p, "a.jpg")],
        )
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(imported.lock().unwrap().is_empty());
    // turned off: the old phone's batches aren't imported either
    new.set_migrate_from(None, Arc::new(|_: &Path, _, _| true))
        .unwrap();
    let _ = old
        .send_migrate(
            &new.device_id(),
            &[item("y", Category::Photos, &p, "a.jpg")],
        )
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(imported.lock().unwrap().is_empty());
}
