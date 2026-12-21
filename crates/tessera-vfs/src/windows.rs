//! Windows Cloud Files sync root. Placeholders hydrate on demand.

#![cfg(windows)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use windows::core::PCWSTR;
use windows::Win32::Storage::CloudFilters::{
    CfConnectSyncRoot, CfCreatePlaceholders, CfDisconnectSyncRoot, CfExecute, CfRegisterSyncRoot,
    CfUnregisterSyncRoot, CF_CALLBACK_INFO, CF_CALLBACK_PARAMETERS, CF_CALLBACK_REGISTRATION,
    CF_CALLBACK_TYPE_FETCH_DATA, CF_CALLBACK_TYPE_NONE, CF_CALLBACK_TYPE_NOTIFY_FILE_CLOSE_COMPLETION,
    CF_CONNECT_FLAG_REQUIRE_PROCESS_INFO, CF_CONNECTION_KEY, CF_CREATE_FLAG_NONE,
    CF_FS_METADATA, CF_HARDLINK_POLICY_NONE, CF_HYDRATION_POLICY, CF_HYDRATION_POLICY_MODIFIER_NONE,
    CF_HYDRATION_POLICY_PARTIAL, CF_INSYNC_POLICY_TRACK_ALL, CF_OPERATION_INFO,
    CF_OPERATION_PARAMETERS, CF_OPERATION_TYPE_TRANSFER_DATA, CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC,
    CF_PLACEHOLDER_CREATE_INFO, CF_POPULATION_POLICY, CF_POPULATION_POLICY_MODIFIER_NONE,
    CF_POPULATION_POLICY_PARTIAL, CF_REGISTER_FLAG_NONE, CF_SYNC_POLICIES, CF_SYNC_REGISTRATION,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};

use crate::fs::{OpenFlags, Vfs};

fn wide(path: &Path) -> Vec<u16> {
    OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn wide_str(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

struct CallbackCtx {
    vfs: Arc<Vfs>,
    mountpoint: PathBuf,
}

pub struct CloudDrive {
    mountpoint: PathBuf,
    key: CF_CONNECTION_KEY,
    ctx: *const CallbackCtx,
    vfs: Arc<Vfs>,
}

unsafe impl Send for CloudDrive {}
unsafe impl Sync for CloudDrive {}

impl CloudDrive {
    pub fn register(vfs: Arc<Vfs>, mountpoint: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(mountpoint).map_err(|e| e.to_string())?;
        let path = wide(mountpoint);
        let name = wide_str("Tessera");
        let version = wide_str("1.0");
        let registration = CF_SYNC_REGISTRATION {
            StructSize: std::mem::size_of::<CF_SYNC_REGISTRATION>() as u32,
            ProviderName: PCWSTR(name.as_ptr()),
            ProviderVersion: PCWSTR(version.as_ptr()),
            ..Default::default()
        };
        let policies = CF_SYNC_POLICIES {
            StructSize: std::mem::size_of::<CF_SYNC_POLICIES>() as u32,
            Hydration: CF_HYDRATION_POLICY {
                Primary: CF_HYDRATION_POLICY_PARTIAL,
                Modifier: CF_HYDRATION_POLICY_MODIFIER_NONE,
            },
            Population: CF_POPULATION_POLICY {
                Primary: CF_POPULATION_POLICY_PARTIAL,
                Modifier: CF_POPULATION_POLICY_MODIFIER_NONE,
            },
            InSync: CF_INSYNC_POLICY_TRACK_ALL,
            HardLink: CF_HARDLINK_POLICY_NONE,
            ..Default::default()
        };
        unsafe {
            CfRegisterSyncRoot(
                PCWSTR(path.as_ptr()),
                &registration,
                &policies,
                CF_REGISTER_FLAG_NONE,
            )
            .map_err(|e| e.to_string())?;
        }
        populate_placeholders(&vfs, mountpoint)?;
        let callbacks = [
            CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_FETCH_DATA,
                Callback: Some(fetch_data),
            },
            CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_NOTIFY_FILE_CLOSE_COMPLETION,
                Callback: Some(file_closed),
            },
            CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_NONE,
                Callback: None,
            },
        ];
        let ctx = Box::into_raw(Box::new(CallbackCtx {
            vfs: Arc::clone(&vfs),
            mountpoint: mountpoint.to_path_buf(),
        }));
        let key = unsafe {
            CfConnectSyncRoot(
                PCWSTR(path.as_ptr()),
                callbacks.as_ptr(),
                Some(ctx as *const _),
                CF_CONNECT_FLAG_REQUIRE_PROCESS_INFO,
            )
            .map_err(|e| e.to_string())?
        };
        Ok(Self {
            mountpoint: mountpoint.to_path_buf(),
            key,
            ctx,
            vfs,
        })
    }

    pub fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }

    pub fn disconnect(self) {
        let path = wide(&self.mountpoint);
        unsafe {
            let _ = CfDisconnectSyncRoot(self.key);
            let _ = CfUnregisterSyncRoot(PCWSTR(path.as_ptr()));
            if !self.ctx.is_null() {
                drop(Box::from_raw(self.ctx as *mut CallbackCtx));
            }
        }
        let _ = self.vfs.status();
    }
}

fn populate_placeholders(vfs: &Vfs, mountpoint: &Path) -> Result<(), String> {
    fn walk(vfs: &Vfs, mountpoint: &Path, rel: &str) -> Result<(), String> {
        let entries = vfs.readdir(rel).map_err(|e| e.to_string())?;
        let base = if rel.is_empty() {
            mountpoint.to_path_buf()
        } else {
            mountpoint.join(rel.replace('/', "\\"))
        };
        std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
        let mut names: Vec<Vec<u16>> = Vec::new();
        let mut identities: Vec<Vec<u8>> = Vec::new();
        let mut infos: Vec<CF_PLACEHOLDER_CREATE_INFO> = Vec::new();
        for entry in &entries {
            names.push(wide_str(&entry.name));
            identities.push(entry.path.as_bytes().to_vec());
        }
        for (i, entry) in entries.iter().enumerate() {
            let mut info = CF_PLACEHOLDER_CREATE_INFO::default();
            info.RelativeFileName = PCWSTR(names[i].as_ptr());
            info.FsMetadata = CF_FS_METADATA {
                BasicInfo: windows::Win32::Storage::FileSystem::FILE_BASIC_INFO {
                    FileAttributes: if entry.dir {
                        FILE_ATTRIBUTE_DIRECTORY.0
                    } else {
                        FILE_ATTRIBUTE_NORMAL.0
                    },
                    ..Default::default()
                },
                FileSize: if entry.dir { 0 } else { entry.size.max(0) },
            };
            info.FileIdentity = identities[i].as_ptr() as *const _;
            info.FileIdentityLength = identities[i].len() as u32;
            info.Flags = CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC;
            infos.push(info);
        }
        if !infos.is_empty() {
            let dir_wide = wide(&base);
            unsafe {
                CfCreatePlaceholders(
                    PCWSTR(dir_wide.as_ptr()),
                    &mut infos,
                    CF_CREATE_FLAG_NONE,
                    None,
                )
                .map_err(|e| e.to_string())?;
            }
        }
        for entry in entries {
            if entry.dir {
                walk(vfs, mountpoint, &entry.path)?;
            }
        }
        Ok(())
    }
    walk(vfs, mountpoint, "")
}

fn relative_from_callback(ctx: &CallbackCtx, info: &CF_CALLBACK_INFO) -> String {
    let path = info
        .NormalizedPath
        .to_string()
        .unwrap_or_default()
        .replace('\\', "/");
    let mount = ctx
        .mountpoint
        .to_string_lossy()
        .replace('\\', "/");
    let trimmed = path
        .strip_prefix(&mount)
        .or_else(|| {
            path.to_lowercase()
                .strip_prefix(&mount.to_lowercase())
                .map(|_| &path[mount.len().min(path.len())..])
        })
        .unwrap_or(path.as_str());
    trimmed.trim_start_matches('/').to_string()
}

unsafe extern "system" fn fetch_data(
    info: *const CF_CALLBACK_INFO,
    params: *const CF_CALLBACK_PARAMETERS,
) {
    if info.is_null() || params.is_null() {
        return;
    }
    let info = &*info;
    let params = &*params;
    let ctx = if info.CallbackContext.is_null() {
        return;
    } else {
        &*(info.CallbackContext as *const CallbackCtx)
    };
    let rel = relative_from_callback(ctx, info);
    let offset = params.Anonymous.FetchData.RequiredFileOffset.max(0) as u64;
    let length = params.Anonymous.FetchData.RequiredLength.max(0) as u64;
    let mut handle = match ctx.vfs.open_handle(&rel, OpenFlags::read_only()) {
        Ok(handle) => handle,
        Err(_) => return,
    };
    let mut data = vec![0u8; length.max(1) as usize];
    let n = handle.read_at(&mut data, offset).unwrap_or(0);
    data.truncate(n);
    let op_info = CF_OPERATION_INFO {
        StructSize: std::mem::size_of::<CF_OPERATION_INFO>() as u32,
        Type: CF_OPERATION_TYPE_TRANSFER_DATA,
        ConnectionKey: info.ConnectionKey,
        TransferKey: info.TransferKey,
        ..Default::default()
    };
    let mut op = CF_OPERATION_PARAMETERS::default();
    op.ParamSize = std::mem::size_of::<CF_OPERATION_PARAMETERS>() as u32;
    op.Anonymous.TransferData.Buffer = data.as_ptr() as *const _;
    op.Anonymous.TransferData.Offset = offset as i64;
    op.Anonymous.TransferData.Length = data.len() as i64;
    let _ = CfExecute(&op_info, &mut op);
}

unsafe extern "system" fn file_closed(
    info: *const CF_CALLBACK_INFO,
    _params: *const CF_CALLBACK_PARAMETERS,
) {
    if info.is_null() {
        return;
    }
    let info = &*info;
    let ctx = if info.CallbackContext.is_null() {
        return;
    } else {
        &*(info.CallbackContext as *const CallbackCtx)
    };
    let rel = relative_from_callback(ctx, info);
    if rel.is_empty() {
        return;
    }
    let local = ctx.mountpoint.join(rel.replace('/', "\\"));
    if local.is_dir() {
        return;
    }
    if let Ok(data) = std::fs::read(&local) {
        let _ = ctx.vfs.write_file(&rel, &data);
    }
}

/// Compile-and-register probe used by tests. Failure is reported as a string
/// so CI can skip when the Cloud Filter driver is unavailable.
pub fn probe_register(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = wide(dir);
    let name = wide_str("Tessera");
    let version = wide_str("1.0");
    let registration = CF_SYNC_REGISTRATION {
        StructSize: std::mem::size_of::<CF_SYNC_REGISTRATION>() as u32,
        ProviderName: PCWSTR(name.as_ptr()),
        ProviderVersion: PCWSTR(version.as_ptr()),
        ..Default::default()
    };
    let policies = CF_SYNC_POLICIES {
        StructSize: std::mem::size_of::<CF_SYNC_POLICIES>() as u32,
        Hydration: CF_HYDRATION_POLICY {
            Primary: CF_HYDRATION_POLICY_PARTIAL,
            Modifier: CF_HYDRATION_POLICY_MODIFIER_NONE,
        },
        Population: CF_POPULATION_POLICY {
            Primary: CF_POPULATION_POLICY_PARTIAL,
            Modifier: CF_POPULATION_POLICY_MODIFIER_NONE,
        },
        InSync: CF_INSYNC_POLICY_TRACK_ALL,
        HardLink: CF_HARDLINK_POLICY_NONE,
        ..Default::default()
    };
    unsafe {
        CfRegisterSyncRoot(
            PCWSTR(path.as_ptr()),
            &registration,
            &policies,
            CF_REGISTER_FLAG_NONE,
        )
        .map_err(|e| e.to_string())?;
        let _ = CfUnregisterSyncRoot(PCWSTR(path.as_ptr()));
    }
    Ok(())
}
