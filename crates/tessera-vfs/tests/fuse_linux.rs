#![cfg(target_os = "linux")]

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::sync::Arc;
use std::time::Duration;

use tessera_vfs::{linux_mount, MemStore, Options, Vfs};

fn fuse_available() -> bool {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/fuse")
        .is_ok()
}

// Mount one test at a time. When the two tests mounted in parallel on CI,
// one of them failed with "Transport endpoint is not connected".
static MOUNT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn fuse_flush_does_not_block_write_after_dup_close() {
    let _guard = MOUNT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !fuse_available() {
        eprintln!("skip: no /dev/fuse");
        return;
    }
    let store = Arc::new(MemStore::new());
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
    let mnt = dir.path().join("mnt");
    fs::create_dir_all(&mnt).unwrap();
    let session = match linux_mount(Arc::clone(&vfs), &mnt) {
        Ok(session) => session,
        Err(err) => {
            eprintln!("skip: FUSE mount not permitted: {err}");
            return;
        }
    };

    let path = mnt.join("redirect.txt");
    // Reproduce `echo hi > file`: open, dup, close the first fd (FUSE flush),
    // then write on the remaining fd.
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let fd = file.as_raw_fd();
    let dup = unsafe { libc::dup(fd) };
    assert!(dup >= 0);
    drop(file);
    let mut dup_file = unsafe { std::fs::File::from_raw_fd(dup) };
    dup_file.write_all(b"hi\n").unwrap();
    dup_file.sync_all().unwrap();
    drop(dup_file);

    let mut read = OpenOptions::new().read(true).open(&path).unwrap();
    let mut buf = String::new();
    read.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "hi\n");

    vfs.flush_now("redirect.txt").ok();
    session.unmount();
}

#[test]
fn fuse_setattr_truncate_overwrite() {
    let _guard = MOUNT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !fuse_available() {
        eprintln!("skip: no /dev/fuse");
        return;
    }
    let store = Arc::new(MemStore::new());
    store.put("exist.txt", "original-bytes");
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
    let mnt = dir.path().join("mnt");
    fs::create_dir_all(&mnt).unwrap();
    let session = match linux_mount(Arc::clone(&vfs), &mnt) {
        Ok(session) => session,
        Err(err) => {
            eprintln!("skip: FUSE mount not permitted: {err}");
            return;
        }
    };
    let path = mnt.join("exist.txt");
    fs::write(&path, b"short").unwrap();
    let mut file = OpenOptions::new().read(true).write(true).open(&path).unwrap();
    file.set_len(0).unwrap();
    file.write_all(b"replaced").unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    let mut buf = String::new();
    file.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "replaced");
    session.unmount();
}

use std::os::unix::io::FromRawFd;
