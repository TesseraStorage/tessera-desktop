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
    let names: Vec<String> = vfs.readdir("").unwrap().into_iter().map(|e| e.name).collect();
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
    let mut handle = vfs.open_handle("video.bin", OpenFlags::read_only()).unwrap();
    let mut buf = [0u8; 20];
    handle.read_at(&mut buf, 1000).unwrap();
    assert_eq!(&buf, &payload.as_bytes()[1000..1020]);
    handle.close().unwrap();
    for off in (0..3000).step_by(500) {
        let mut h = vfs.open_handle("video.bin", OpenFlags::read_only()).unwrap();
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
