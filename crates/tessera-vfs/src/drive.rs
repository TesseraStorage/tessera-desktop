//! Enable and disable the native drive on this computer.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;

use crate::error::{Result, VfsError};
use crate::fs::{Options, Status, Vfs};
use crate::store::VfsStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrivePhase {
    Off,
    Connecting,
    Connected,
    Paused,
    ReadOnly,
}

#[derive(Debug, Clone)]
pub struct DriveStatus {
    pub phase: DrivePhase,
    pub mountpoint: PathBuf,
    pub cache_used: u64,
    pub cache_limit: u64,
    pub needs_approval: bool,
    pub open_label: String,
}

enum Mounted {
    #[cfg(target_os = "linux")]
    Fuse(crate::linux::FuseSession),
    #[cfg(windows)]
    Cloud(crate::windows::CloudDrive),
    #[cfg(target_os = "macos")]
    Provider(crate::macos::FileProviderHost),
}

pub struct DriveSupervisor {
    store: Mutex<Option<Arc<dyn VfsStore>>>,
    vfs: Mutex<Option<Arc<Vfs>>>,
    mounted: Mutex<Option<Mounted>>,
    root: PathBuf,
    cache_limit: Mutex<u64>,
    needs_approval: Mutex<bool>,
    low_balance: Mutex<bool>,
    lifecycle: Mutex<()>,
}

impl DriveSupervisor {
    pub fn new(root: PathBuf) -> Self {
        Self {
            store: Mutex::new(None),
            vfs: Mutex::new(None),
            mounted: Mutex::new(None),
            root,
            cache_limit: Mutex::new(crate::fs::DEFAULT_CACHE_SIZE),
            needs_approval: Mutex::new(false),
            low_balance: Mutex::new(false),
            lifecycle: Mutex::new(()),
        }
    }

    pub fn set_store(&self, store: Arc<dyn VfsStore>) {
        *self.store.lock() = Some(store);
    }

    pub fn clear_store(&self) {
        *self.store.lock() = None;
    }

    pub fn mountpoint(&self) -> PathBuf {
        default_mountpoint()
    }

    /// Folder the file manager should open. On macOS this is the Finder
    /// domain location, not a plain folder created ahead of time.
    pub fn open_path(&self) -> PathBuf {
        #[cfg(target_os = "macos")]
        {
            if let Some(path) = crate::macos::user_visible_path() {
                return path;
            }
            if let Some(home) = std::env::var_os("HOME") {
                let cloud = PathBuf::from(home).join("Library/CloudStorage");
                if let Ok(entries) = std::fs::read_dir(&cloud) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name == "Tessera" || name.starts_with("Tessera-") {
                            return entry.path();
                        }
                    }
                }
            }
        }
        self.mountpoint()
    }

    pub fn open_label() -> &'static str {
        if cfg!(target_os = "macos") {
            "Open in Finder"
        } else if cfg!(windows) {
            "Open in Explorer"
        } else {
            "Open in Files"
        }
    }

    pub fn status(&self) -> DriveStatus {
        let vfs = self.vfs.lock();
        let mounted = self.mounted.lock().is_some();
        let (cache_used, cache_limit, paused) = if let Some(vfs) = vfs.as_ref() {
            let st: Status = vfs.status();
            (st.cache_used, st.cache_limit, st.writes_paused)
        } else {
            (
                cache_dir_usage(&self.root.join("drive-cache")),
                *self.cache_limit.lock(),
                *self.low_balance.lock(),
            )
        };
        let phase = if !mounted {
            DrivePhase::Off
        } else if paused || *self.low_balance.lock() {
            DrivePhase::ReadOnly
        } else {
            DrivePhase::Connected
        };
        DriveStatus {
            phase,
            mountpoint: self.mountpoint(),
            cache_used,
            cache_limit,
            needs_approval: *self.needs_approval.lock(),
            open_label: Self::open_label().to_string(),
        }
    }

    pub fn enable(&self, device: &str) -> Result<DriveStatus> {
        let _guard = self.lifecycle.lock();
        if self.mounted.lock().is_some() {
            return Ok(self.status());
        }
        let store = self
            .store
            .lock()
            .clone()
            .ok_or_else(|| VfsError::Message("Sign in to turn on Tessera Drive.".into()))?;
        let mountpoint = self.mountpoint();
        if !cfg!(target_os = "macos") {
            std::fs::create_dir_all(&mountpoint).map_err(|_| {
                VfsError::Message(
                    "Tessera Drive couldn't start on this computer. Try again.".into(),
                )
            })?;
        }
        let opts = Options {
            cache_dir: self.root.join("drive-cache"),
            staging_dir: self.root.join("drive-staging"),
            cache_size: *self.cache_limit.lock(),
            persist_cache: true,
            device: device.to_string(),
            read_only: false,
            ..Options::default()
        };
        let vfs = Vfs::open(store, opts)?;
        if *self.low_balance.lock() {
            vfs.set_writes_paused(true);
        }
        *self.needs_approval.lock() = false;
        let mounted = match mount_native(
            Arc::clone(&vfs),
            &mountpoint,
            &self.root,
            &self.needs_approval,
        ) {
            Ok(mounted) => mounted,
            Err(err) => {
                let _ = vfs.close();
                return Err(err);
            }
        };
        *self.vfs.lock() = Some(vfs);
        *self.mounted.lock() = Some(mounted);
        Ok(self.status())
    }

    pub fn disable(&self) -> Result<DriveStatus> {
        let _guard = self.lifecycle.lock();
        let vfs = self.vfs.lock().take();
        let close_err = vfs.as_ref().and_then(|vfs| vfs.close().err());
        if let Some(mounted) = self.mounted.lock().take() {
            unmount_native(mounted);
        }
        *self.needs_approval.lock() = false;
        if let Some(err) = close_err {
            return Err(err);
        }
        Ok(self.status())
    }

    /// Reload the mounted Drive tree from the local catalog and, on macOS,
    /// ask Finder to read the folder again.
    pub fn refresh_catalog(&self) {
        if let Some(vfs) = self.vfs.lock().clone() {
            let _ = vfs.reload();
        }
        #[cfg(target_os = "macos")]
        if self.mounted.lock().is_some() {
            crate::macos::signal_enumerator();
        }
    }

    pub fn set_cache_limit(&self, bytes: u64) {
        *self.cache_limit.lock() = bytes.max(1);
        if let Some(vfs) = self.vfs.lock().as_ref() {
            vfs.set_cache_limit(bytes.max(1));
        }
    }

    pub fn clear_cache(&self) -> Result<()> {
        if let Some(vfs) = self.vfs.lock().as_ref() {
            vfs.clear_cache()?;
        } else {
            let dir = self.root.join("drive-cache");
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(|e| VfsError::Message(e.to_string()))?;
            }
            std::fs::create_dir_all(&dir).map_err(|e| VfsError::Message(e.to_string()))?;
        }
        Ok(())
    }

    pub fn wipe_local_dirs(&self) {
        let _ = std::fs::remove_dir_all(self.root.join("drive-cache"));
        let _ = std::fs::remove_dir_all(self.root.join("drive-staging"));
        let _ = std::fs::create_dir_all(self.root.join("drive-cache"));
    }

    pub fn staging_has_unsynced(&self) -> bool {
        dir_has_files(&self.root.join("drive-staging"))
    }

    pub fn wipe_cache_only(&self) {
        let _ = std::fs::remove_dir_all(self.root.join("drive-cache"));
        let _ = std::fs::create_dir_all(self.root.join("drive-cache"));
    }

    /// Keep unsynced Drive files after a failed sign-out flush.
    pub fn preserve_unsynced(&self, account_id: &str) -> PathBuf {
        let staging = self.root.join("drive-staging");
        let dest = self
            .root
            .join("drive-unsynced")
            .join(sanitize_account(account_id));
        let _ = std::fs::create_dir_all(dest.parent().unwrap_or(&self.root));
        if !staging.exists() {
            return dest;
        }
        if !dest.exists() {
            if std::fs::rename(&staging, &dest).is_err() {
                let _ = copy_dir(&staging, &dest);
                let _ = std::fs::remove_dir_all(&staging);
            }
            return dest;
        }
        let _ = merge_dir(&staging, &dest);
        let _ = std::fs::remove_dir_all(&staging);
        dest
    }

    pub fn restore_unsynced(&self, account_id: &str) {
        let saved = self
            .root
            .join("drive-unsynced")
            .join(sanitize_account(account_id));
        if !saved.exists() {
            return;
        }
        let staging = self.root.join("drive-staging");
        let _ = std::fs::create_dir_all(&staging);
        if let Ok(entries) = std::fs::read_dir(&saved) {
            for entry in entries.flatten() {
                let dest = staging.join(entry.file_name());
                let _ = std::fs::rename(entry.path(), dest);
            }
        }
        let _ = std::fs::remove_dir_all(saved);
    }

    pub fn set_low_balance(&self, low: bool) {
        *self.low_balance.lock() = low;
        if let Some(vfs) = self.vfs.lock().as_ref() {
            vfs.set_writes_paused(low);
        }
    }
}

fn cache_dir_usage(dir: &Path) -> u64 {
    fn walk(path: &Path) -> u64 {
        let Ok(entries) = std::fs::read_dir(path) else {
            return 0;
        };
        let mut total = 0u64;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total = total.saturating_add(walk(&p));
            } else if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
            }
        }
        total
    }
    walk(dir)
}

fn sanitize_account(account_id: &str) -> String {
    let cleaned: String = account_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    if cleaned.is_empty() {
        "account".into()
    } else {
        cleaned
    }
}

fn dir_has_files(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            return true;
        }
        if path.is_dir() && dir_has_files(&path) {
            return true;
        }
    }
    false
}

fn unique_child(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let mut dest = dir.join(name);
    if !dest.exists() {
        return dest;
    }
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    for n in 1..10_000 {
        dest = dir.join(format!("{stem}-{n}{ext}"));
        if !dest.exists() {
            return dest;
        }
    }
    dir.join(format!("{stem}-kept{ext}"))
}

fn merge_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = unique_child(to, &entry.file_name());
        if entry.path().is_dir() {
            if dest.exists() {
                merge_dir(&entry.path(), &dest)?;
            } else if std::fs::rename(entry.path(), &dest).is_err() {
                copy_dir(&entry.path(), &dest)?;
            }
        } else if std::fs::rename(entry.path(), &dest).is_err() {
            std::fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

fn default_mountpoint() -> PathBuf {
    if cfg!(windows) {
        dirs_home().join("Tessera")
    } else if cfg!(target_os = "macos") {
        dirs_home().join("Library/CloudStorage/Tessera")
    } else {
        dirs_home().join("Tessera")
    }
}

fn dirs_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub const DRIVE_MOUNT_USER_MESSAGE: &str =
    "Tessera Drive couldn't appear in your file manager. Try again.";

pub fn linux_mount_messages(detail: &str) -> (String, String) {
    (
        format!("Tessera Drive could not be mounted: {detail}"),
        DRIVE_MOUNT_USER_MESSAGE.to_string(),
    )
}

#[cfg(target_os = "linux")]
fn linux_mount_failure(err: std::io::Error) -> VfsError {
    let user = crate::linux::fuse_mount_user_message(&err);
    let (log, _) = linux_mount_messages(&err.to_string());
    eprintln!("{log}");
    if user == crate::linux::FUSE_NEEDED_MESSAGE {
        eprintln!("Linux fuse3 drive helper is missing");
    }
    VfsError::Message(user.into())
}

#[cfg(all(test, not(target_os = "linux")))]
fn linux_mount_failure(err: impl std::fmt::Display) -> VfsError {
    let (log, user) = linux_mount_messages(&err.to_string());
    eprintln!("{log}");
    VfsError::Message(user)
}

fn mount_native(
    vfs: Arc<Vfs>,
    mountpoint: &Path,
    _root: &Path,
    _needs_approval: &Mutex<bool>,
) -> Result<Mounted> {
    #[cfg(target_os = "macos")]
    let _ = mountpoint;
    #[cfg(target_os = "linux")]
    {
        crate::linux::FuseSession::mount(Arc::clone(&vfs), mountpoint)
            .map(Mounted::Fuse)
            .map_err(linux_mount_failure)
    }
    #[cfg(windows)]
    {
        crate::windows::CloudDrive::register(Arc::clone(&vfs), mountpoint)
            .map(Mounted::Cloud)
            .map_err(|_| {
                VfsError::Message(
                    "Tessera Drive couldn't appear in your file manager. Try again.".into(),
                )
            })
    }
    #[cfg(target_os = "macos")]
    {
        let socket = app_group_socket(_root);
        let host =
            crate::macos::FileProviderHost::start(Arc::clone(&vfs), &socket).map_err(|_| {
                VfsError::Message(
                    "Tessera Drive couldn't start on this computer. Try again.".into(),
                )
            })?;
        if crate::macos::register_domain().is_err() {
            *_needs_approval.lock() = true;
        }
        crate::macos::signal_enumerator();
        Ok(Mounted::Provider(host))
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = (vfs, mountpoint, _root, _needs_approval);
        Err(VfsError::Message(
            "Tessera Drive isn't available on this computer.".into(),
        ))
    }
}

#[cfg(target_os = "macos")]
fn app_group_socket(fallback_root: &Path) -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        let group = PathBuf::from(home)
            .join("Library/Group Containers/group.storage.tessera.desktop/drive.sock");
        if let Some(parent) = group.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let short = group.with_file_name(crate::macos_proto::SOCKET_FILE_NAME);
        return short;
    }
    fallback_root.join(crate::macos_proto::SOCKET_FILE_NAME)
}

fn unmount_native(mounted: Mounted) {
    match mounted {
        #[cfg(target_os = "linux")]
        Mounted::Fuse(session) => session.unmount(),
        #[cfg(windows)]
        Mounted::Cloud(drive) => drive.disconnect(),
        #[cfg(target_os = "macos")]
        Mounted::Provider(_) => {
            if let Err(err) = crate::macos::unregister_domain() {
                eprintln!("File Provider domain could not be removed: {err}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_mount_error_is_logged_and_ui_stays_plain() {
        let raw = "fusermount3: mount failed: Permission denied";
        let (log, user) = linux_mount_messages(raw);
        assert!(log.contains(raw), "log should keep the real mount error");
        assert_eq!(user, DRIVE_MOUNT_USER_MESSAGE);
        let lower = user.to_ascii_lowercase();
        assert!(!lower.contains("fuse"));
        assert!(!lower.contains("cfapi"));
        assert!(!lower.contains("fileprovider"));
        assert!(!user.contains("Permission denied"));
        assert!(!user.contains(raw));
    }

    #[test]
    fn linux_mount_failure_returns_plain_user_message() {
        #[cfg(target_os = "linux")]
        let err = linux_mount_failure(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "permission denied",
        ));
        #[cfg(not(target_os = "linux"))]
        let err = linux_mount_failure("permission denied");
        match err {
            VfsError::Message(text) => {
                #[cfg(target_os = "linux")]
                if !crate::linux::linux_fuse_runtime_ready() {
                    assert_eq!(text, crate::linux::FUSE_NEEDED_MESSAGE);
                } else {
                    assert_eq!(text, DRIVE_MOUNT_USER_MESSAGE);
                }
                #[cfg(not(target_os = "linux"))]
                assert_eq!(text, DRIVE_MOUNT_USER_MESSAGE);
                assert!(!text.to_ascii_lowercase().contains("fuse"));
            }
            other => panic!("unexpected error {other:?}"),
        }
    }

    #[test]
    fn unsynced_drive_files_are_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let drive = DriveSupervisor::new(dir.path().to_path_buf());
        let staging = dir.path().join("drive-staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("keep.bin"), b"unsynced").unwrap();
        let kept = drive.preserve_unsynced("acct-1");
        assert!(kept.join("keep.bin").is_file());
        assert!(!staging.join("keep.bin").exists());
        drive.restore_unsynced("acct-1");
        assert_eq!(
            std::fs::read(dir.path().join("drive-staging").join("keep.bin")).unwrap(),
            b"unsynced"
        );
    }

    #[test]
    fn a_second_preserve_keeps_files_from_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let drive = DriveSupervisor::new(dir.path().to_path_buf());
        let staging = dir.path().join("drive-staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("first.bin"), b"one").unwrap();
        drive.preserve_unsynced("acct-1");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("second.bin"), b"two").unwrap();
        let kept = drive.preserve_unsynced("acct-1");
        let first = kept.join("first.bin");
        let nested_first = std::fs::read_dir(&kept).unwrap().flatten().any(|entry| {
            entry.path().join("first.bin").is_file() || entry.file_name() == "first.bin"
        });
        assert!(
            first.is_file() || nested_first,
            "the first preserved file must still be on disk"
        );
        assert!(
            kept.join("second.bin").is_file()
                || std::fs::read_dir(&kept).unwrap().flatten().any(|entry| {
                    entry.path().join("second.bin").is_file() || entry.file_name() == "second.bin"
                })
        );
        assert_eq!(
            std::fs::read(kept.join("first.bin")).ok().as_deref(),
            Some(&b"one"[..])
        );
    }

    #[test]
    fn leftover_staging_is_detected_when_drive_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let drive = DriveSupervisor::new(dir.path().to_path_buf());
        assert!(!drive.staging_has_unsynced());
        let staging = dir.path().join("drive-staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("keep.bin"), b"unsynced").unwrap();
        assert!(drive.staging_has_unsynced());
    }
}
