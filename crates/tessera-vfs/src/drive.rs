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
    Folder,
}

pub struct DriveSupervisor {
    store: Mutex<Option<Arc<dyn VfsStore>>>,
    vfs: Mutex<Option<Arc<Vfs>>>,
    mounted: Mutex<Option<Mounted>>,
    root: PathBuf,
    cache_limit: Mutex<u64>,
    needs_approval: Mutex<bool>,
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
        }
    }

    pub fn set_store(&self, store: Arc<dyn VfsStore>) {
        *self.store.lock() = Some(store);
    }

    pub fn mountpoint(&self) -> PathBuf {
        default_mountpoint()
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
            (0, *self.cache_limit.lock(), false)
        };
        let phase = if !mounted {
            DrivePhase::Off
        } else if paused {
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
        if self.mounted.lock().is_some() {
            return Ok(self.status());
        }
        let store = self
            .store
            .lock()
            .clone()
            .ok_or_else(|| VfsError::Message("not signed in".into()))?;
        let mountpoint = self.mountpoint();
        std::fs::create_dir_all(&mountpoint).map_err(|e| VfsError::Message(e.to_string()))?;
        let opts = Options {
            cache_dir: self.root.join("drive-cache"),
            staging_dir: self.root.join("drive-staging"),
            cache_size: *self.cache_limit.lock(),
            persist_cache: true,
            device: device.to_string(),
            ..Options::default()
        };
        let vfs = Vfs::open(store, opts)?;
        *self.needs_approval.lock() = false;
        let mounted = mount_native(Arc::clone(&vfs), &mountpoint, &self.root, &self.needs_approval)?;
        *self.vfs.lock() = Some(vfs);
        *self.mounted.lock() = Some(mounted);
        Ok(self.status())
    }

    pub fn disable(&self) -> Result<DriveStatus> {
        if let Some(vfs) = self.vfs.lock().take() {
            vfs.close()?;
        }
        if let Some(mounted) = self.mounted.lock().take() {
            unmount_native(mounted);
        }
        Ok(self.status())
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
        }
        Ok(())
    }

    pub fn set_low_balance(&self, low: bool) {
        if let Some(vfs) = self.vfs.lock().as_ref() {
            vfs.set_writes_paused(low);
        }
    }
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

fn mount_native(
    vfs: Arc<Vfs>,
    mountpoint: &Path,
    _root: &Path,
    _needs_approval: &Mutex<bool>,
) -> Result<Mounted> {
    #[cfg(target_os = "linux")]
    {
        match crate::linux::FuseSession::mount(Arc::clone(&vfs), mountpoint) {
            Ok(session) => Ok(Mounted::Fuse(session)),
            Err(_) => {
                // Fall back to a normal folder populated from the drive so
                // tests and machines without FUSE still have a place to open.
                populate_folder(&vfs, mountpoint)?;
                Ok(Mounted::Folder)
            }
        }
    }
    #[cfg(windows)]
    {
        match crate::windows::CloudDrive::register(Arc::clone(&vfs), mountpoint) {
            Ok(drive) => return Ok(Mounted::Cloud(drive)),
            Err(_) => {
                populate_folder(&vfs, mountpoint)?;
                return Ok(Mounted::Folder);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let socket = _root.join("drive.sock");
        let host = crate::macos::FileProviderHost::start(Arc::clone(&vfs), &socket)
            .map_err(|e| VfsError::Message(e.to_string()))?;
        if crate::macos::register_domain().is_err() {
            *_needs_approval.lock() = true;
        }
        populate_folder(&vfs, mountpoint)?;
        return Ok(Mounted::Provider(host));
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        populate_folder(&vfs, mountpoint)?;
        Ok(Mounted::Folder)
    }
}

fn unmount_native(mounted: Mounted) {
    match mounted {
        #[cfg(target_os = "linux")]
        Mounted::Fuse(session) => session.unmount(),
        #[cfg(windows)]
        Mounted::Cloud(drive) => drive.disconnect(),
        #[cfg(target_os = "macos")]
        Mounted::Provider(_) => {}
        Mounted::Folder => {}
    }
}

fn populate_folder(vfs: &Vfs, mountpoint: &Path) -> Result<()> {
    fn walk(vfs: &Vfs, mountpoint: &Path, rel: &str) -> Result<()> {
        for entry in vfs.readdir(rel)? {
            let dest = mountpoint.join(&entry.path);
            if entry.dir {
                std::fs::create_dir_all(&dest).map_err(|e| VfsError::Message(e.to_string()))?;
                walk(vfs, mountpoint, &entry.path)?;
            } else if let Ok(data) = vfs.read_file(&entry.path) {
                if let Some(parent) = dest.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::write(&dest, data).map_err(|e| VfsError::Message(e.to_string()))?;
            }
        }
        Ok(())
    }
    std::fs::create_dir_all(mountpoint).map_err(|e| VfsError::Message(e.to_string()))?;
    walk(vfs, mountpoint, "")
}
