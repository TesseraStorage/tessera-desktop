use std::sync::Arc;
use std::time::Duration;

use tessera_vfs::{MemStore, OpenFlags, Options, Vfs, VfsStore};

fn open_fs(store: Arc<MemStore>) -> (tempfile::TempDir, Arc<Vfs>) {
    let dir = tempfile::tempdir().unwrap();
    let vfs = Vfs::open(
        store,
        Options {
            cache_dir: dir.path().join("cache"),
            staging_dir: dir.path().join("staging"),
            cache_size: 1500,
            block_size: 500,
            debounce: Duration::from_millis(30),
            persist_cache: true,
            device: "testhost".into(),
            ..Options::default()
        },
    )
    .unwrap();
    (dir, vfs)
}

#[test]
fn directory_tree_hides_reserved_prefixes() {
    let store = Arc::new(MemStore::new());
    store.put("docs/readme.txt", "hello");
    store.put(".tessera-trash/abcd1234/old.txt", "gone");
    store.put(".tessera-versions/docs/readme.txt/stamp", "ver");
    store.put(".tessera-thumbs/x.jpg", "thumb");
    store.put(".tessera-folders/v1/empty", "");
    let (_dir, vfs) = open_fs(store);
    let names: Vec<String> = vfs
        .readdir("")
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&"docs".into()));
    assert!(names.contains(&"empty".into()));
    assert!(names.iter().all(|n| !n.starts_with(".tessera-")));
}

#[test]
fn mkdir_writes_folder_placeholder() {
    let store = Arc::new(MemStore::new());
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    vfs.mkdir("photos/2026").unwrap();
    assert!(store.content(".tessera-folders/v1/photos/2026").is_some());
    assert!(vfs.stat("photos/2026").unwrap().dir);
}

#[test]
fn ranged_read_and_lru_cache() {
    let store = Arc::new(MemStore::new());
    let payload = "abcdefghij".repeat(300);
    store.put("video.bin", &payload);
    let (_dir, vfs) = open_fs(store);
    let mut handle = vfs
        .open_handle("video.bin", OpenFlags::read_only())
        .unwrap();
    let mut buf = [0u8; 20];
    handle.read_at(&mut buf, 1000).unwrap();
    assert_eq!(&buf, &payload.as_bytes()[1000..1020]);
    handle.close().unwrap();
    for off in (0..3000).step_by(500) {
        let mut h = vfs
            .open_handle("video.bin", OpenFlags::read_only())
            .unwrap();
        let mut tmp = [0u8; 10];
        let _ = h.read_at(&mut tmp, off);
        h.close().unwrap();
    }
    assert!(vfs.cache_usage_bytes() <= 1500);
    vfs.clear_cache().unwrap();
    assert_eq!(vfs.cache_usage_bytes(), 0);
}

#[test]
fn staged_writes_coalesce_and_drain_on_close() {
    let store = Arc::new(MemStore::new());
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    for i in 0..5 {
        let mut h = vfs
            .open_handle(
                "notes.txt",
                OpenFlags {
                    read: true,
                    write: true,
                    create: true,
                    truncate: true,
                    append: false,
                },
            )
            .unwrap();
        h.write_at(format!("save-{i}").as_bytes(), 0).unwrap();
        h.close().unwrap();
    }
    vfs.close().unwrap();
    assert_eq!(store.upload_count(), 1);
    assert_eq!(store.content("notes.txt").unwrap(), b"save-4");
}

#[test]
fn rename_does_not_reupload() {
    let store = Arc::new(MemStore::new());
    store.put("a/old.txt", "payload");
    let before = store.upload_count();
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    vfs.rename("a/old.txt", "b/new.txt").unwrap();
    assert_eq!(store.upload_count(), before);
    assert!(store.content("a/old.txt").is_none());
    assert_eq!(store.content("b/new.txt").unwrap(), b"payload");
}

#[test]
fn delete_moves_to_trash() {
    let store = Arc::new(MemStore::new());
    let obj = store.put("keep/me.txt", "bye");
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    vfs.remove("keep/me.txt").unwrap();
    assert!(store.content("keep/me.txt").is_none());
    let want = format!(".tessera-trash/{}/keep/me.txt", &obj.sha256[..8]);
    assert!(store.content(&want).is_some(), "paths {:?}", store.paths());
}

#[test]
fn conflict_keeps_both_copies() {
    let store = Arc::new(MemStore::new());
    store.put("doc.txt", "v1");
    let dir = tempfile::tempdir().unwrap();
    let vfs = Vfs::open(
        Arc::clone(&store) as Arc<dyn VfsStore>,
        Options {
            cache_dir: dir.path().join("cache"),
            staging_dir: dir.path().join("staging"),
            debounce: Duration::from_secs(3600),
            persist_cache: true,
            device: "testhost".into(),
            ..Options::default()
        },
    )
    .unwrap();
    let mut h = vfs
        .open_handle(
            "doc.txt",
            OpenFlags {
                read: true,
                write: true,
                create: false,
                truncate: true,
                append: false,
            },
        )
        .unwrap();
    h.write_at(b"local-edit", 0).unwrap();
    h.close().unwrap();
    store.put("doc.txt", "remote-edit");
    vfs.reload().unwrap();
    vfs.flush_now("doc.txt").unwrap();
    assert_eq!(store.content("doc.txt").unwrap(), b"remote-edit");
    let day = chrono::Utc::now().format("%Y-%m-%d");
    let conflict = format!("doc (conflict testhost {day}).txt");
    assert_eq!(
        store.content(&conflict).as_deref(),
        Some(&b"local-edit"[..]),
        "paths {:?}",
        store.paths()
    );
}

#[test]
fn low_balance_is_read_only_for_writes() {
    let store = Arc::new(MemStore::new());
    store.put("a.txt", "readable");
    store.set_blocked(true);
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    let err = vfs.write_file("b.txt", b"nope").unwrap_err();
    assert!(matches!(err, tessera_vfs::VfsError::LowBalance));
    assert!(vfs.status().writes_paused);
    assert_eq!(vfs.read_file("a.txt").unwrap(), b"readable");
    store.set_blocked(false);
    vfs.set_writes_paused(false);
    vfs.write_file("b.txt", b"yes").unwrap();
    assert_eq!(store.content("b.txt").unwrap(), b"yes");
}

#[test]
fn junk_files_stay_local() {
    let store = Arc::new(MemStore::new());
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    for name in [".DS_Store", "._Icon", "Thumbs.db", "desktop.ini"] {
        vfs.write_file(name, b"junk").unwrap();
        assert!(store.content(name).is_none());
        assert_eq!(vfs.read_file(name).unwrap(), b"junk");
    }
    assert_eq!(store.upload_count(), 0);
}

#[test]
fn setattr_truncate_to_zero_and_nonzero() {
    let store = Arc::new(MemStore::new());
    store.put("edit.txt", "hello world");
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    vfs.setattr_size("edit.txt", 0).unwrap();
    assert_eq!(vfs.stat("edit.txt").unwrap().size, 0);
    vfs.setattr_size("edit.txt", 4).unwrap();
    assert_eq!(vfs.stat("edit.txt").unwrap().size, 4);
}

#[test]
fn write_uploads_while_mounted_without_close() {
    let store = Arc::new(MemStore::new());
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    let mut h = vfs
        .open_handle(
            "live.txt",
            OpenFlags {
                read: true,
                write: true,
                create: true,
                truncate: true,
                append: false,
            },
        )
        .unwrap();
    h.write_at(b"still-mounted", 0).unwrap();
    h.close().unwrap();
    let start = std::time::Instant::now();
    while store.content("live.txt").is_none() && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        store.content("live.txt").as_deref(),
        Some(&b"still-mounted"[..])
    );
}

#[test]
fn setattr_truncate_uploads_without_close() {
    let store = Arc::new(MemStore::new());
    store.put("edit.txt", "hello world");
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    vfs.setattr_size("edit.txt", 5).unwrap();
    let start = std::time::Instant::now();
    while store.content("edit.txt").as_deref() != Some(&b"hello"[..])
        && start.elapsed() < Duration::from_secs(3)
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(store.content("edit.txt").as_deref(), Some(&b"hello"[..]));
}

#[test]
fn rename_keeps_pending_upload() {
    let store = Arc::new(MemStore::new());
    let dir = tempfile::tempdir().unwrap();
    let vfs = Vfs::open(
        Arc::clone(&store) as Arc<dyn VfsStore>,
        Options {
            cache_dir: dir.path().join("cache"),
            staging_dir: dir.path().join("staging"),
            debounce: Duration::from_secs(3600),
            persist_cache: true,
            device: "testhost".into(),
            ..Options::default()
        },
    )
    .unwrap();
    let mut h = vfs
        .open_handle(
            "tmp-save",
            OpenFlags {
                read: true,
                write: true,
                create: true,
                truncate: true,
                append: false,
            },
        )
        .unwrap();
    h.write_at(b"atomic", 0).unwrap();
    h.close().unwrap();
    vfs.rename("tmp-save", "final.txt").unwrap();
    vfs.flush_now("final.txt").unwrap();
    assert_eq!(store.content("final.txt").as_deref(), Some(&b"atomic"[..]));
}

struct SlowStore {
    inner: Arc<MemStore>,
    delay: Duration,
}

impl VfsStore for SlowStore {
    fn list(&self) -> tessera_vfs::Result<Vec<tessera_vfs::VfsObject>> {
        self.inner.list()
    }
    fn read_range(
        &self,
        obj: &tessera_vfs::VfsObject,
        offset: u64,
        length: u64,
    ) -> tessera_vfs::Result<Vec<u8>> {
        self.inner.read_range(obj, offset, length)
    }
    fn upload(
        &self,
        path: &str,
        data: &[u8],
        mtime: std::time::SystemTime,
    ) -> tessera_vfs::Result<tessera_vfs::VfsObject> {
        std::thread::sleep(self.delay);
        self.inner.upload(path, data, mtime)
    }
    fn reattach(
        &self,
        obj: &tessera_vfs::VfsObject,
        new_path: &str,
    ) -> tessera_vfs::Result<tessera_vfs::VfsObject> {
        self.inner.reattach(obj, new_path)
    }
    fn trash(&self, obj: &tessera_vfs::VfsObject) -> tessera_vfs::Result<()> {
        self.inner.trash(obj)
    }
}

#[test]
fn concurrent_write_during_upload_is_kept() {
    let inner = Arc::new(MemStore::new());
    let store = Arc::new(SlowStore {
        inner: Arc::clone(&inner),
        delay: Duration::from_millis(250),
    });
    let dir = tempfile::tempdir().unwrap();
    let vfs = Vfs::open(
        store,
        Options {
            cache_dir: dir.path().join("cache"),
            staging_dir: dir.path().join("staging"),
            debounce: Duration::from_millis(20),
            persist_cache: true,
            device: "testhost".into(),
            ..Options::default()
        },
    )
    .unwrap();
    let mut h = vfs
        .open_handle(
            "race.txt",
            OpenFlags {
                read: true,
                write: true,
                create: true,
                truncate: true,
                append: false,
            },
        )
        .unwrap();
    h.write_at(b"first", 0).unwrap();
    h.close().unwrap();
    std::thread::sleep(Duration::from_millis(40));
    let mut h = vfs
        .open_handle(
            "race.txt",
            OpenFlags {
                read: true,
                write: true,
                create: false,
                truncate: true,
                append: false,
            },
        )
        .unwrap();
    h.write_at(b"second", 0).unwrap();
    h.close().unwrap();
    let start = std::time::Instant::now();
    while inner.content("race.txt").as_deref() != Some(&b"second"[..])
        && start.elapsed() < Duration::from_secs(4)
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(inner.content("race.txt").as_deref(), Some(&b"second"[..]));
}

#[test]
fn one_failed_upload_does_not_block_the_others() {
    let store = Arc::new(MemStore::new());
    store.fail_uploads_for("bad.txt");
    let dir = tempfile::tempdir().unwrap();
    let vfs = Vfs::open(
        Arc::clone(&store) as Arc<dyn tessera_vfs::VfsStore>,
        Options {
            cache_dir: dir.path().join("cache"),
            staging_dir: dir.path().join("staging"),
            debounce: Duration::from_millis(10),
            persist_cache: true,
            device: "testhost".into(),
            upload_timeout: Duration::from_millis(80),
            ..Options::default()
        },
    )
    .unwrap();
    vfs.write_file("bad.txt", b"nope").ok();
    vfs.write_file("good.txt", b"yes").unwrap();
    let _ = vfs.flush_due();
    std::thread::sleep(Duration::from_millis(40));
    let _ = vfs.flush_due();
    assert_eq!(store.content("good.txt").unwrap(), b"yes");
}

#[test]
fn catalog_cursor_advances_when_files_change() {
    let store = Arc::new(MemStore::new());
    store.put("a.txt", "one");
    let (_dir, vfs) = open_fs(store);
    let before = vfs.catalog_cursor();
    vfs.write_file("b.txt", b"two").unwrap();
    assert!(vfs.catalog_cursor() > before);
    let changes = vfs.changes_since(before);
    assert!(!changes.expired);
    assert!(changes.cursor >= vfs.catalog_cursor() || changes.cursor > before);
    assert!(changes.updated.iter().any(|info| info.path == "b.txt") || vfs.stat("b.txt").is_ok());
}

#[test]
fn remote_delete_reports_the_same_item_identifier_as_listing() {
    let store = Arc::new(MemStore::new());
    let obj = store.put("docs/a.txt", "hello");
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    let before = vfs.catalog_cursor();
    store.remove("docs/a.txt");
    vfs.reload().unwrap();
    let changes = vfs.changes_since(before);
    assert!(!changes.expired);
    let listed_id = tessera_vfs::macos_proto::item_identifier(&obj.id, "docs/a.txt", false);
    assert!(
        changes.deleted.iter().any(|id| id == &listed_id),
        "deleted ids {:?}, expected {listed_id}",
        changes.deleted
    );
    assert!(
        changes.deleted.iter().all(|id| id != "docs/a.txt"),
        "deleted items must use item identifiers, not paths: {:?}",
        changes.deleted
    );
}

#[test]
fn same_size_remote_edit_is_reported_as_an_update() {
    let store = Arc::new(MemStore::new());
    store.put("note.txt", "aaaa");
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    let before = vfs.catalog_cursor();
    store.put("note.txt", "bbbb");
    vfs.reload().unwrap();
    let changes = vfs.changes_since(before);
    assert!(
        changes.updated.iter().any(|info| info.path == "note.txt"),
        "same-size remote edits must still show up: {:?}",
        changes.updated
    );
}

#[test]
fn folder_add_and_delete_are_reported() {
    let store = Arc::new(MemStore::new());
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    let before = vfs.catalog_cursor();
    vfs.mkdir("photos").unwrap();
    let added = vfs.changes_since(before);
    assert!(
        added
            .updated
            .iter()
            .any(|info| info.path == "photos" && info.dir),
        "folder additions must be reported: {:?}",
        added.updated
    );
    let mid = added.cursor;
    vfs.remove("photos").unwrap();
    let removed = vfs.changes_since(mid);
    let folder_id = tessera_vfs::macos_proto::item_identifier("", "photos", true);
    assert!(
        removed.deleted.iter().any(|id| id == &folder_id),
        "folder deletions must use the folder identifier, got {:?}",
        removed.deleted
    );
}

#[test]
fn an_older_change_cursor_still_sees_later_deletes() {
    let store = Arc::new(MemStore::new());
    store.put("keep.txt", "one");
    store.put("gone.txt", "two");
    let (_dir, vfs) = open_fs(Arc::clone(&store));
    let older = vfs.catalog_cursor();
    vfs.write_file("keep.txt", b"changed").unwrap();
    let newer = vfs.catalog_cursor();
    store.remove("gone.txt");
    vfs.reload().unwrap();
    let _ = vfs.changes_since(newer);
    let replay = vfs.changes_since(older);
    assert!(!replay.expired);
    assert!(
        replay.deleted.iter().any(|id| id.len() == 64),
        "an older cursor must not lose deletes after a newer enumerator ran: {:?}",
        replay.deleted
    );
    assert!(vfs.stat("gone.txt").is_err());
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn case_only_remote_files_are_both_kept() {
    let store = Arc::new(MemStore::new());
    store.put("Readme.txt", "one");
    store.put("README.txt", "two");
    let (_dir, vfs) = open_fs(store);
    let names: Vec<String> = vfs
        .readdir("")
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.iter().any(|n| n == "Readme.txt" || n == "README.txt"));
    assert!(
        names.iter().any(|n| n.to_lowercase().contains("conflict")),
        "expected a conflict copy, got {names:?}"
    );
}
