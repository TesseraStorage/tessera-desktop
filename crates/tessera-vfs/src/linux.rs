//! Linux FUSE3 mount. `flush` never closes the staging handle.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fuser::{
    FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory,
    ReplyEmpty, ReplyEntry, ReplyOpen, ReplyWrite, Request, TimeOrNow,
};
use libc::{EEXIST, EINVAL, EIO, EISDIR, ENOENT, ENOTEMPTY, ENOTDIR, EROFS};
use parking_lot::Mutex;

use crate::error::VfsError;
use crate::fs::{OpenFlags, Vfs};

const TTL: Duration = Duration::from_secs(1);
const ROOT: u64 = 1;

/// Shown when Drive cannot mount because the Linux drive helper is missing.
/// Keep this free of helper names, paths, and OS error text.
pub const FUSE_NEEDED_MESSAGE: &str = "This computer needs the Linux drive helper before Tessera Drive can appear in Files. Files, Sync, Trash, Account, and Optimize storage still work.";

const FILE_MANAGER_MOUNT_FAILED: &str =
    "Tessera Drive couldn't appear in your file manager. Try again.";

/// True when this computer can open `/dev/fuse` and run a FUSE mount helper.
pub fn linux_fuse_runtime_ready() -> bool {
    fuse_device_ready() && fusermount_helper_present()
}

/// Map a mount failure to a window-safe sentence.
pub fn fuse_mount_user_message(err: &Error) -> &'static str {
    if missing_linux_fuse(err) {
        FUSE_NEEDED_MESSAGE
    } else {
        FILE_MANAGER_MOUNT_FAILED
    }
}

fn fuse_device_ready() -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/fuse")
        .is_ok()
}

fn fusermount_helper_present() -> bool {
    crate::linux_proto::FUSERMOUNT3_CANDIDATES
        .iter()
        .any(|name| helper_runs(name))
}

fn stale_mount(mountpoint: &Path) -> bool {
    if let Ok(meta) = std::fs::metadata(mountpoint) {
        let _ = meta;
    } else if let Some(errno) = std::io::Error::last_os_error().raw_os_error() {
        if crate::linux_proto::looks_disconnected(errno) {
            return true;
        }
    }
    if let Ok(info) = std::fs::read_to_string("/proc/self/mountinfo") {
        if crate::linux_proto::mountinfo_has_fuse_mount(&info, &mountpoint.to_string_lossy())
            && std::fs::read_dir(mountpoint).is_err()
        {
            return true;
        }
    }
    false
}

fn recover_stale_mount(mountpoint: &Path) {
    if !stale_mount(mountpoint) {
        return;
    }
    for helper in crate::linux_proto::FUSERMOUNT3_CANDIDATES {
        let status = Command::new(helper)
            .args(crate::linux_proto::STALE_UNMOUNT_ARGS)
            .arg(mountpoint)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if status.map(|s| s.success()).unwrap_or(false) {
            break;
        }
    }
}

fn helper_runs(name: &str) -> bool {
    if name.contains('/') {
        return Path::new(name).is_file();
    }
    Command::new(name)
        .arg("-h")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

fn missing_linux_fuse(err: &Error) -> bool {
    if !linux_fuse_runtime_ready() {
        return true;
    }
    if err.kind() == ErrorKind::NotFound {
        return true;
    }
    let text = err.to_string().to_lowercase();
    text.contains("fusermount")
        || text.contains("/dev/fuse")
        || text.contains("libfuse")
        || (text.contains("fuse") && text.contains("no such file"))
}

struct Inode {
    path: String,
}

struct OpenFile {
    handle: crate::fs::Handle,
}

pub struct FuseDrive {
    vfs: Arc<Vfs>,
    inodes: Mutex<HashMap<u64, Inode>>,
    paths: Mutex<HashMap<String, u64>>,
    next_ino: AtomicU64,
    files: Mutex<HashMap<u64, OpenFile>>,
    next_fh: AtomicU64,
}

impl FuseDrive {
    pub fn new(vfs: Arc<Vfs>) -> Self {
        let mut inodes = HashMap::new();
        inodes.insert(ROOT, Inode { path: String::new() });
        let mut paths = HashMap::new();
        paths.insert(String::new(), ROOT);
        Self {
            vfs,
            inodes: Mutex::new(inodes),
            paths: Mutex::new(paths),
            next_ino: AtomicU64::new(2),
            files: Mutex::new(HashMap::new()),
            next_fh: AtomicU64::new(1),
        }
    }

    fn ino_for(&self, path: &str) -> u64 {
        if path.is_empty() {
            return ROOT;
        }
        let mut paths = self.paths.lock();
        if let Some(ino) = paths.get(path) {
            return *ino;
        }
        let ino = self.next_ino.fetch_add(1, Ordering::SeqCst);
        paths.insert(path.to_string(), ino);
        self.inodes.lock().insert(ino, Inode { path: path.to_string() });
        ino
    }

    fn path_of(&self, ino: u64) -> Option<String> {
        self.inodes.lock().get(&ino).map(|i| i.path.clone())
    }

    fn relocate_inode(&self, old: &str, new: &str) {
        let mut paths = self.paths.lock();
        let mut inodes = self.inodes.lock();
        let moved: Vec<(String, u64)> = paths
            .iter()
            .filter(|(path, _)| *path == old || path.starts_with(&format!("{old}/")))
            .map(|(path, ino)| (path.clone(), *ino))
            .collect();
        for (path, ino) in moved {
            paths.remove(&path);
            let renamed = format!("{new}{}", path.strip_prefix(old).unwrap_or(""));
            paths.insert(renamed.clone(), ino);
            if let Some(node) = inodes.get_mut(&ino) {
                node.path = renamed;
            }
        }
        if !paths.contains_key(new) {
            drop(paths);
            drop(inodes);
            let _ = self.ino_for(new);
        }
    }

    fn attr_for(&self, path: &str) -> Result<FileAttr, i32> {
        let info = self.vfs.stat(path).map_err(errno)?;
        Ok(file_attr(self.ino_for(path), &info))
    }
}

fn errno(err: VfsError) -> i32 {
    match err {
        VfsError::NotFound => ENOENT,
        VfsError::Exists => EEXIST,
        VfsError::NotEmpty => ENOTEMPTY,
        VfsError::IsDir => EISDIR,
        VfsError::NotDir => ENOTDIR,
        VfsError::ReadOnly | VfsError::LowBalance => EROFS,
        VfsError::Invalid => EINVAL,
        _ => EIO,
    }
}

fn ts(t: SystemTime) -> SystemTime {
    t
}

fn file_attr(ino: u64, info: &crate::fs::Info) -> FileAttr {
    let kind = if info.dir {
        FileType::Directory
    } else {
        FileType::RegularFile
    };
    let perm = if info.dir { 0o755 } else { 0o644 };
    let mtime = ts(info.mtime);
    FileAttr {
        ino,
        size: info.size.max(0) as u64,
        blocks: (info.size.max(0) as u64).div_ceil(512),
        atime: mtime,
        mtime,
        ctime: mtime,
        crtime: mtime,
        kind,
        perm,
        nlink: if info.dir { 2 } else { 1 },
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
        rdev: 0,
        blksize: 4096,
        flags: 0,
    }
}

fn flags_from_open(flags: i32) -> OpenFlags {
    let write = flags & libc::O_WRONLY != 0 || flags & libc::O_RDWR != 0;
    OpenFlags {
        read: flags & libc::O_WRONLY == 0,
        write,
        create: flags & libc::O_CREAT != 0,
        truncate: flags & libc::O_TRUNC != 0,
        append: flags & libc::O_APPEND != 0,
    }
}

impl Filesystem for FuseDrive {
    fn lookup(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let Some(parent_path) = self.path_of(parent) else {
            reply.error(ENOENT);
            return;
        };
        let name = name.to_string_lossy();
        let path = if parent_path.is_empty() {
            name.to_string()
        } else {
            format!("{parent_path}/{name}")
        };
        match self.attr_for(&path) {
            Ok(attr) => reply.entry(&TTL, &attr, 0),
            Err(err) => reply.error(err),
        }
    }

    fn getattr(&mut self, _req: &Request<'_>, ino: u64, _fh: Option<u64>, reply: ReplyAttr) {
        let Some(path) = self.path_of(ino) else {
            reply.error(ENOENT);
            return;
        };
        match self.attr_for(&path) {
            Ok(attr) => reply.attr(&TTL, &attr),
            Err(err) => reply.error(err),
        }
    }

    fn setattr(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        fh: Option<u64>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        let Some(path) = self.path_of(ino) else {
            reply.error(ENOENT);
            return;
        };
        if let Some(size) = size {
            if let Some(fh) = fh {
                if let Some(open) = self.files.lock().get_mut(&fh) {
                    if let Err(err) = open.handle.truncate(size) {
                        reply.error(errno(err));
                        return;
                    }
                } else if let Err(err) = self.vfs.setattr_size(&path, size) {
                    reply.error(errno(err));
                    return;
                }
            } else if let Err(err) = self.vfs.setattr_size(&path, size) {
                reply.error(errno(err));
                return;
            }
        }
        if let Some(mtime) = mtime {
            let stamp = match mtime {
                TimeOrNow::SpecificTime(t) => t,
                TimeOrNow::Now => SystemTime::now(),
            };
            let _ = self.vfs.setattr_mtime(&path, stamp);
        }
        match self.attr_for(&path) {
            Ok(attr) => reply.attr(&TTL, &attr),
            Err(err) => reply.error(err),
        }
    }

    fn mkdir(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        reply: ReplyEntry,
    ) {
        let Some(parent_path) = self.path_of(parent) else {
            reply.error(ENOENT);
            return;
        };
        let name = name.to_string_lossy();
        let path = if parent_path.is_empty() {
            name.to_string()
        } else {
            format!("{parent_path}/{name}")
        };
        if let Err(err) = self.vfs.mkdir(&path) {
            reply.error(errno(err));
            return;
        }
        match self.attr_for(&path) {
            Ok(attr) => reply.entry(&TTL, &attr, 0),
            Err(err) => reply.error(err),
        }
    }

    fn unlink(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        self.remove_child(parent, name, reply);
    }

    fn rmdir(&mut self, _req: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        self.remove_child(parent, name, reply);
    }

    fn rename(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        _flags: u32,
        reply: ReplyEmpty,
    ) {
        let Some(parent_path) = self.path_of(parent) else {
            reply.error(ENOENT);
            return;
        };
        let Some(new_parent) = self.path_of(newparent) else {
            reply.error(ENOENT);
            return;
        };
        let old = child_path(&parent_path, &name.to_string_lossy());
        let new = child_path(&new_parent, &newname.to_string_lossy());
        match self.vfs.rename(&old, &new) {
            Ok(()) => {
                self.relocate_inode(&old, &new);
                reply.ok();
            }
            Err(err) => reply.error(errno(err)),
        }
    }

    fn open(&mut self, _req: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        let Some(path) = self.path_of(ino) else {
            reply.error(ENOENT);
            return;
        };
        match self.vfs.open_handle(&path, flags_from_open(flags)) {
            Ok(handle) => {
                let fh = self.next_fh.fetch_add(1, Ordering::SeqCst);
                self.files.lock().insert(fh, OpenFile { handle });
                reply.opened(fh, 0);
            }
            Err(err) => reply.error(errno(err)),
        }
    }

    fn create(
        &mut self,
        _req: &Request<'_>,
        parent: u64,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        let Some(parent_path) = self.path_of(parent) else {
            reply.error(ENOENT);
            return;
        };
        let path = child_path(&parent_path, &name.to_string_lossy());
        let mut open = flags_from_open(flags);
        open.create = true;
        open.write = true;
        match self.vfs.open_handle(&path, open) {
            Ok(handle) => {
                let fh = self.next_fh.fetch_add(1, Ordering::SeqCst);
                self.files.lock().insert(fh, OpenFile { handle });
                match self.attr_for(&path) {
                    Ok(attr) => reply.created(&TTL, &attr, 0, fh, 0),
                    Err(err) => reply.error(err),
                }
            }
            Err(err) => reply.error(errno(err)),
        }
    }

    fn read(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        let mut files = self.files.lock();
        let Some(open) = files.get_mut(&fh) else {
            reply.error(ENOENT);
            return;
        };
        let mut buf = vec![0u8; size as usize];
        match open.handle.read_at(&mut buf, offset.max(0) as u64) {
            Ok(n) => reply.data(&buf[..n]),
            Err(err) => reply.error(errno(err)),
        }
    }

    fn write(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        _write_flags: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyWrite,
    ) {
        let mut files = self.files.lock();
        let Some(open) = files.get_mut(&fh) else {
            reply.error(ENOENT);
            return;
        };
        match open.handle.write_at(data, offset.max(0) as u64) {
            Ok(n) => reply.written(n as u32),
            Err(err) => reply.error(errno(err)),
        }
    }

    fn flush(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        _lock_owner: u64,
        reply: ReplyEmpty,
    ) {
        // Shell redirects close a duplicated fd before the write. Closing the
        // staging handle here would make that write fail. Only sync.
        let mut files = self.files.lock();
        if let Some(open) = files.get_mut(&fh) {
            if let Err(err) = open.handle.sync() {
                reply.error(errno(err));
                return;
            }
        }
        reply.ok();
    }

    fn release(
        &mut self,
        _req: &Request<'_>,
        _ino: u64,
        fh: u64,
        _flags: i32,
        _lock_owner: Option<u64>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        let mut files = self.files.lock();
        if let Some(mut open) = files.remove(&fh) {
            let _ = open.handle.close();
        }
        reply.ok();
    }

    fn readdir(
        &mut self,
        _req: &Request<'_>,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        let Some(path) = self.path_of(ino) else {
            reply.error(ENOENT);
            return;
        };
        let mut entries = vec![
            (ino, FileType::Directory, ".".to_string()),
            (
                if path.is_empty() {
                    ROOT
                } else {
                    self.ino_for(crate::path::parent_path(&path))
                },
                FileType::Directory,
                "..".to_string(),
            ),
        ];
        match self.vfs.readdir(&path) {
            Ok(list) => {
                for info in list {
                    let kind = if info.dir {
                        FileType::Directory
                    } else {
                        FileType::RegularFile
                    };
                    entries.push((self.ino_for(&info.path), kind, info.name));
                }
            }
            Err(err) => {
                reply.error(errno(err));
                return;
            }
        }
        for (i, (ino, kind, name)) in entries.into_iter().enumerate().skip(offset as usize) {
            if reply.add(ino, (i + 1) as i64, kind, name) {
                break;
            }
        }
        reply.ok();
    }
}

impl FuseDrive {
    fn remove_child(&mut self, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        let Some(parent_path) = self.path_of(parent) else {
            reply.error(ENOENT);
            return;
        };
        let path = child_path(&parent_path, &name.to_string_lossy());
        match self.vfs.remove(&path) {
            Ok(()) => reply.ok(),
            Err(err) => reply.error(errno(err)),
        }
    }
}

fn child_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

pub struct FuseSession {
    session: fuser::BackgroundSession,
    mountpoint: PathBuf,
}

impl FuseSession {
    pub fn mount(vfs: Arc<Vfs>, mountpoint: &Path) -> std::io::Result<Self> {
        if !linux_fuse_runtime_ready() {
            return Err(Error::new(ErrorKind::NotFound, FUSE_NEEDED_MESSAGE));
        }
        recover_stale_mount(mountpoint);
        std::fs::create_dir_all(mountpoint)?;
        let fs = FuseDrive::new(vfs);
        let session = fuser::spawn_mount2(
            fs,
            mountpoint,
            &[
                MountOption::FSName("tessera".into()),
                MountOption::DefaultPermissions,
            ],
        )?;
        Ok(Self {
            session,
            mountpoint: mountpoint.to_path_buf(),
        })
    }

    pub fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }

    pub fn unmount(self) {
        drop(self.session);
    }
}

#[allow(dead_code)]
fn _unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{fuse_mount_user_message, FUSE_NEEDED_MESSAGE};
    use std::io::{Error, ErrorKind};

    #[test]
    fn missing_linux_fuse_is_explained_in_plain_language() {
        let err = Error::new(ErrorKind::NotFound, "No such file or directory (os error 2)");
        let message = fuse_mount_user_message(&err);
        assert_eq!(message, FUSE_NEEDED_MESSAGE);
        assert!(message.contains("Linux drive helper"));
        assert!(message.contains("Files"));
        assert!(message.contains("Sync"));
        assert!(message.contains("Trash"));
        assert!(message.contains("Account"));
        assert!(message.contains("Optimize storage"));
        let lower = message.to_lowercase();
        assert!(!lower.contains("os error"));
        assert!(!lower.contains("fuse"));
        assert!(!lower.contains("fusermount"));
        assert!(!lower.contains("libfuse"));
        assert!(!lower.contains("errno"));
        assert!(!message.contains('/'));
    }

    #[test]
    fn other_mount_failures_stay_plain_language() {
        let err = Error::new(ErrorKind::PermissionDenied, "permission denied");
        let message = fuse_mount_user_message(&err);
        assert_eq!(
            message,
            "Tessera Drive couldn't appear in your file manager. Try again."
        );
        assert!(!message.to_lowercase().contains("permission denied"));
    }

    #[test]
    fn helper_candidates_are_fusermount3_only() {
        assert!(crate::linux_proto::FUSERMOUNT3_CANDIDATES
            .iter()
            .all(|name| crate::linux_proto::helper_is_fusermount3(name)));
    }
}
