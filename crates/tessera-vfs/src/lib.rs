//! Virtual filesystem for Tessera Drive.
//!
//! The tree hides reserved `.tessera-*` objects, reads by range through a
//! bounded disk cache, stages writes, and talks to each operating system's
//! native cloud-file surface.

mod cache;
mod catalog;
mod drive;
mod error;
mod fs;
pub mod linux_proto;
pub mod macos_proto;
mod path;
mod store;
pub mod windows_proto;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "linux")]
pub fn linux_mount(
    vfs: std::sync::Arc<Vfs>,
    mountpoint: &std::path::Path,
) -> std::io::Result<linux::FuseSession> {
    linux::FuseSession::mount(vfs, mountpoint)
}
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

pub use cache::DiskCache;
pub use catalog::CatalogStore;
pub use drive::{
    linux_mount_messages, DrivePhase, DriveStatus, DriveSupervisor, DRIVE_MOUNT_USER_MESSAGE,
};
pub use error::{Result, VfsError};
pub use fs::{
    ChangeSet, Handle, Info, OpenFlags, Options, Status, Vfs, DEFAULT_CACHE_SIZE, DEFAULT_DEBOUNCE,
};
pub use path::{
    case_insensitive_drive, conflict_name, disambiguate_case_collisions, is_junk, is_reserved,
};
pub use store::{MemStore, VfsObject, VfsStore};

#[cfg(windows)]
pub use windows::probe_register;
