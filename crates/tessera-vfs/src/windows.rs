//! Windows Cloud Files sync root. Placeholders hydrate on demand.

#![cfg(windows)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::CloudFilters::{
    CfConnectSyncRoot, CfDisconnectSyncRoot, CfExecute, CfRegisterSyncRoot, CfUnregisterSyncRoot,
    CF_CALLBACK_INFO, CF_CALLBACK_PARAMETERS, CF_CALLBACK_REGISTRATION, CF_CALLBACK_TYPE_FETCH_DATA,
    CF_CONNECT_FLAG_REQUIRE_PROCESS_INFO, CF_CONNECTION_KEY, CF_HARDLINK_POLICY_NONE,
    CF_HYDRATION_POLICY, CF_HYDRATION_POLICY_PARTIAL, CF_INSYNC_POLICY_TRACK_ALL,
    CF_OPERATION_INFO, CF_OPERATION_PARAMETERS, CF_OPERATION_TYPE_TRANSFER_DATA,
    CF_POPULATION_POLICY, CF_POPULATION_POLICY_PARTIAL, CF_REGISTER_FLAG_NONE,
    CF_SYNC_POLICIES, CF_SYNC_REGISTRATION, CF_CALLBACK_TYPE_NONE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS,
};

use crate::fs::Vfs;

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

pub struct CloudDrive {
    mountpoint: PathBuf,
    key: CF_CONNECTION_KEY,
    vfs: Arc<Vfs>,
}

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
                Modifier: 0,
            },
            Population: CF_POPULATION_POLICY {
                Primary: CF_POPULATION_POLICY_PARTIAL,
                Modifier: 0,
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
                Type: CF_CALLBACK_TYPE_NONE,
                Callback: None,
            },
        ];
        let key = unsafe {
            CfConnectSyncRoot(
                PCWSTR(path.as_ptr()),
                callbacks.as_ptr(),
                Some(Arc::into_raw(Arc::clone(&vfs)) as *const _),
                CF_CONNECT_FLAG_REQUIRE_PROCESS_INFO,
            )
            .map_err(|e| e.to_string())?
        };
        Ok(Self {
            mountpoint: mountpoint.to_path_buf(),
            key,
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
        }
        let _ = self.vfs.status();
    }
}

fn populate_placeholders(vfs: &Vfs, mountpoint: &Path) -> Result<(), String> {
    fn walk(vfs: &Vfs, mountpoint: &Path, rel: &str) -> Result<(), String> {
        let entries = vfs.readdir(rel).map_err(|e| e.to_string())?;
        for entry in entries {
            let dest = if rel.is_empty() {
                mountpoint.join(&entry.name)
            } else {
                mountpoint.join(rel).join(&entry.name)
            };
            if entry.dir {
                std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
                walk(vfs, mountpoint, &entry.path)?;
            } else if !dest.exists() {
                std::fs::write(&dest, []).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
    walk(vfs, mountpoint, "")
}

unsafe extern "system" fn fetch_data(
    info: *const CF_CALLBACK_INFO,
    params: *const CF_CALLBACK_PARAMETERS,
) {
    if info.is_null() || params.is_null() {
        return;
    }
    let info = &*info;
    let vfs = if info.CallbackContext.is_null() {
        return;
    } else {
        &*(info.CallbackContext as *const Vfs)
    };
    let path = info
        .NormalizedPath
        .to_string()
        .unwrap_or_default()
        .replace('\\', "/");
    let rel = path
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    let data = vfs.read_file(&rel).unwrap_or_default();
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
    op.Anonymous.TransferData.Offset = 0;
    op.Anonymous.TransferData.Length = data.len() as i64;
    let _ = CfExecute(&op_info, &mut op);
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
            Modifier: 0,
        },
        Population: CF_POPULATION_POLICY {
            Primary: CF_POPULATION_POLICY_PARTIAL,
            Modifier: 0,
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
    let _ = HANDLE::default();
    let _ = CloseHandle;
    let _ = CreateFileW;
    let _ = FILE_ATTRIBUTE_NORMAL;
    let _ = FILE_SHARE_READ;
    let _ = FILE_SHARE_WRITE;
    let _ = OPEN_ALWAYS;
    Ok(())
}
