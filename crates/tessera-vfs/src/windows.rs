//! Windows Cloud Files sync root. Placeholders hydrate on demand.

#![cfg(windows)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, STATUS_SUCCESS, STATUS_UNSUCCESSFUL};
use windows::Win32::Storage::CloudFilters::{
    CfConnectSyncRoot, CfConvertToPlaceholder, CfCreatePlaceholders, CfDehydratePlaceholder,
    CfDisconnectSyncRoot, CfExecute, CfGetPlaceholderInfo, CfRegisterSyncRoot,
    CfUnregisterSyncRoot, CfUpdatePlaceholder, CF_CALLBACK_CLOSE_COMPLETION_FLAG_DELETED,
    CF_CALLBACK_INFO, CF_CALLBACK_PARAMETERS, CF_CALLBACK_REGISTRATION,
    CF_CALLBACK_TYPE_FETCH_DATA, CF_CALLBACK_TYPE_FETCH_PLACEHOLDERS, CF_CALLBACK_TYPE_NONE,
    CF_CALLBACK_TYPE_NOTIFY_DELETE, CF_CALLBACK_TYPE_NOTIFY_FILE_CLOSE_COMPLETION,
    CF_CALLBACK_TYPE_NOTIFY_RENAME, CF_CONNECTION_KEY, CF_CONNECT_FLAG_REQUIRE_PROCESS_INFO,
    CF_CONVERT_FLAG_MARK_IN_SYNC, CF_CREATE_FLAG_NONE, CF_DEHYDRATE_FLAG_NONE, CF_FS_METADATA,
    CF_HARDLINK_POLICY_NONE, CF_HYDRATION_POLICY, CF_HYDRATION_POLICY_MODIFIER_NONE,
    CF_HYDRATION_POLICY_PARTIAL, CF_INSYNC_POLICY_TRACK_ALL, CF_IN_SYNC_STATE_IN_SYNC,
    CF_OPERATION_ACK_DELETE_FLAG_NONE, CF_OPERATION_ACK_RENAME_FLAG_NONE, CF_OPERATION_INFO,
    CF_OPERATION_PARAMETERS, CF_OPERATION_TRANSFER_DATA_FLAG_NONE,
    CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_DISABLE_ON_DEMAND_POPULATION,
    CF_OPERATION_TYPE_ACK_DELETE, CF_OPERATION_TYPE_ACK_RENAME, CF_OPERATION_TYPE_TRANSFER_DATA,
    CF_OPERATION_TYPE_TRANSFER_PLACEHOLDERS, CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC,
    CF_PLACEHOLDER_CREATE_INFO, CF_PLACEHOLDER_INFO_STANDARD, CF_PLACEHOLDER_STANDARD_INFO,
    CF_POPULATION_POLICY, CF_POPULATION_POLICY_MODIFIER_NONE, CF_POPULATION_POLICY_PARTIAL,
    CF_REGISTER_FLAG_NONE, CF_REGISTER_FLAG_UPDATE, CF_SYNC_POLICIES, CF_SYNC_REGISTRATION,
    CF_UPDATE_FLAG_DEHYDRATE, CF_UPDATE_FLAG_MARK_IN_SYNC,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, OPEN_EXISTING,
};

use crate::fs::{OpenFlags, Vfs};
use crate::windows_proto::{
    case_collision_names, close_needs_byte_compare, close_should_upload, fetch_data_reply,
    folder_delete_is_safe, identity_is_stale, local_write_still_settling, missing_placeholders,
    placeholder_identity, reconcile_local_entry_with_identity, relative_from_callback_path,
    rename_action, PlaceholderSpec, RemoteReconcile, RenameAction,
};

fn wide(path: &Path) -> Vec<u16> {
    let text = path.to_string_lossy();
    let owned = if text.len() >= 260 && !text.starts_with(r"\\?\") {
        format!(r"\\?\{}", text.replace('/', "\\"))
    } else {
        text.into_owned()
    };
    OsStr::new(&owned)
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
    stop: Arc<AtomicBool>,
    refresh: Option<JoinHandle<()>>,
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
            if CfRegisterSyncRoot(
                PCWSTR(path.as_ptr()),
                &registration,
                &policies,
                CF_REGISTER_FLAG_UPDATE,
            )
            .is_err()
            {
                let _ = CfUnregisterSyncRoot(PCWSTR(path.as_ptr()));
                CfRegisterSyncRoot(
                    PCWSTR(path.as_ptr()),
                    &registration,
                    &policies,
                    CF_REGISTER_FLAG_NONE,
                )
                .map_err(|e| e.to_string())?;
            }
        }
        populate_placeholders(&vfs, mountpoint)?;
        let callbacks = [
            CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_FETCH_DATA,
                Callback: Some(fetch_data),
            },
            CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_FETCH_PLACEHOLDERS,
                Callback: Some(fetch_placeholders),
            },
            CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_NOTIFY_FILE_CLOSE_COMPLETION,
                Callback: Some(file_closed),
            },
            CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_NOTIFY_DELETE,
                Callback: Some(notify_delete),
            },
            CF_CALLBACK_REGISTRATION {
                Type: CF_CALLBACK_TYPE_NOTIFY_RENAME,
                Callback: Some(notify_rename),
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
        let stop = Arc::new(AtomicBool::new(false));
        let refresh = spawn_placeholder_refresh(
            Arc::clone(&vfs),
            mountpoint.to_path_buf(),
            Arc::clone(&stop),
        );
        Ok(Self {
            mountpoint: mountpoint.to_path_buf(),
            key,
            ctx,
            vfs,
            stop,
            refresh: Some(refresh),
        })
    }

    pub fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }

    pub fn disconnect(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.refresh.take() {
            let _ = thread.join();
        }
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

fn spawn_placeholder_refresh(
    vfs: Arc<Vfs>,
    mountpoint: PathBuf,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_secs(2));
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let _ = vfs.reload();
            let _ = populate_placeholders(&vfs, &mountpoint);
        }
    })
}

fn populate_placeholders(vfs: &Arc<Vfs>, mountpoint: &Path) -> Result<(), String> {
    fn walk(vfs: &Arc<Vfs>, mountpoint: &Path, rel: &str) -> Result<(), String> {
        let entries = vfs.readdir(rel).map_err(|e| e.to_string())?;
        let base = if rel.is_empty() {
            mountpoint.to_path_buf()
        } else {
            mountpoint.join(rel.replace('/', "\\"))
        };
        std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
        let existing = existing_names(&base);
        let remote: Vec<PlaceholderSpec> = entries
            .iter()
            .map(|entry| PlaceholderSpec {
                name: entry.name.clone(),
                path: entry.path.clone(),
                dir: entry.dir,
                size: entry.size,
                object_id: entry.object_id.clone(),
                sha256: entry.sha256.clone(),
            })
            .collect();
        let collisions = case_collision_names(&existing);
        for (kept, other) in collisions {
            eprintln!("Drive found two names that differ only by letter case: {kept} and {other}");
        }
        reconcile_directory(vfs, &base, rel, &remote, &existing)?;
        let existing = existing_names(&base);
        let missing = missing_placeholders(&remote, &existing);
        create_placeholders(&base, &missing)?;
        for entry in entries {
            if entry.dir {
                walk(vfs, mountpoint, &entry.path)?;
            }
        }
        Ok(())
    }
    walk(vfs, mountpoint, "")
}

fn reconcile_directory(
    vfs: &Arc<Vfs>,
    base: &Path,
    rel: &str,
    remote: &[PlaceholderSpec],
    existing: &[String],
) -> Result<(), String> {
    let remote_names: Vec<String> = remote.iter().map(|entry| entry.name.clone()).collect();
    for name in existing {
        let local = base.join(name);
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let (in_sync, _) = placeholder_dirty_state(&local);
        let is_placeholder = in_sync.is_some();
        let local_size = std::fs::metadata(&local).ok().map(|m| m.len() as i64);
        let remote_entry = remote
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name));
        let remote_size = remote_entry.map(|entry| entry.size);
        let local_identity = placeholder_file_identity(&local);
        let mut action = reconcile_local_entry_with_identity(
            name,
            &remote_names,
            is_placeholder,
            in_sync,
            local_size,
            remote_size,
            local_identity.as_deref(),
            remote_entry.map(|entry| entry.object_id.as_str()),
            None,
            remote_entry.map(|entry| entry.sha256.as_str()),
        );
        if action == RemoteReconcile::Leave
            && is_placeholder
            && remote_entry.is_some_and(|spec| identity_is_stale(local_identity.as_deref(), spec))
        {
            action = RemoteReconcile::Update;
        }
        match action {
            RemoteReconcile::DeleteClean => {
                if local.is_dir() && !folder_tree_is_clean(&local) {
                    eprintln!("Drive kept a local folder after it was removed from the account");
                } else {
                    let _ = dehydrate_path(&local);
                    if local.is_dir() {
                        let _ = std::fs::remove_dir_all(&local);
                    } else {
                        let _ = std::fs::remove_file(&local);
                    }
                }
            }
            RemoteReconcile::KeepDirtyConflict => {
                eprintln!(
                    "Drive kept a local copy of {child_rel} after it was removed from the account"
                );
            }
            RemoteReconcile::Update => {
                if let Some(spec) = remote_entry {
                    let _ = update_placeholder(&local, spec);
                }
            }
            RemoteReconcile::Leave | RemoteReconcile::Create => {}
        }
        if !is_placeholder {
            if crate::path::is_junk(name) {
                continue;
            }
            if local.is_dir() {
                if vfs.stat(&child_rel).is_err() {
                    let _ = vfs.mkdir(&child_rel);
                }
            } else if local_file_ready_to_upload(&local) {
                if let Ok(data) = std::fs::read(&local) {
                    if vfs.write_file(&child_rel, &data).is_ok() {
                        let _ = convert_to_placeholder(&local, &child_rel);
                    }
                }
            }
        }
    }
    Ok(())
}

fn existing_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

fn create_placeholders(base: &Path, entries: &[PlaceholderSpec]) -> Result<(), String> {
    if entries.is_empty() {
        return Ok(());
    }
    let mut names: Vec<Vec<u16>> = Vec::new();
    let mut identities: Vec<Vec<u8>> = Vec::new();
    let mut infos: Vec<CF_PLACEHOLDER_CREATE_INFO> = Vec::new();
    for entry in entries {
        names.push(wide_str(&entry.name));
        identities.push(placeholder_identity(entry).into_bytes());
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
    let dir_wide = wide(base);
    unsafe {
        CfCreatePlaceholders(
            PCWSTR(dir_wide.as_ptr()),
            &mut infos,
            CF_CREATE_FLAG_NONE,
            None,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn relative_from_callback(ctx: &CallbackCtx, info: &CF_CALLBACK_INFO) -> String {
    let path = unsafe { info.NormalizedPath.to_string() }.unwrap_or_default();
    let volume = unsafe { info.VolumeDosName.to_string() }.unwrap_or_default();
    relative_from_callback_path(&path, &volume, &ctx.mountpoint.to_string_lossy())
}

fn complete_fetch_data(
    info: &CF_CALLBACK_INFO,
    reply: crate::windows_proto::FetchDataReply,
    data: &[u8],
) {
    let op_info = CF_OPERATION_INFO {
        StructSize: std::mem::size_of::<CF_OPERATION_INFO>() as u32,
        Type: CF_OPERATION_TYPE_TRANSFER_DATA,
        ConnectionKey: info.ConnectionKey,
        TransferKey: info.TransferKey,
        RequestKey: info.RequestKey,
        ..Default::default()
    };
    let mut op = CF_OPERATION_PARAMETERS::default();
    op.ParamSize = std::mem::size_of::<CF_OPERATION_PARAMETERS>() as u32;
    op.Anonymous.TransferData.Flags = CF_OPERATION_TRANSFER_DATA_FLAG_NONE;
    op.Anonymous.TransferData.CompletionStatus = if reply.success {
        STATUS_SUCCESS
    } else {
        STATUS_UNSUCCESSFUL
    };
    op.Anonymous.TransferData.Buffer = if data.is_empty() {
        std::ptr::null()
    } else {
        data.as_ptr() as *const _
    };
    op.Anonymous.TransferData.Offset = reply.offset;
    op.Anonymous.TransferData.Length = reply.length;
    unsafe {
        let _ = CfExecute(&op_info, &mut op);
    }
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
    let offset = params.Anonymous.FetchData.RequiredFileOffset.max(0);
    if info.CallbackContext.is_null() {
        complete_fetch_data(info, fetch_data_reply(false, false, offset, 0), &[]);
        return;
    }
    let ctx = &*(info.CallbackContext as *const CallbackCtx);
    let rel = relative_from_callback(ctx, info);
    let length = params.Anonymous.FetchData.RequiredLength.max(0) as u64;
    let mut handle = match ctx.vfs.open_handle(&rel, OpenFlags::read_only()) {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("Drive fetch failed for {rel}: {err}");
            complete_fetch_data(info, fetch_data_reply(false, false, offset, 0), &[]);
            return;
        }
    };
    let mut data = vec![0u8; length.max(1) as usize];
    match handle.read_at(&mut data, offset as u64) {
        Ok(n) => {
            data.truncate(n);
            complete_fetch_data(info, fetch_data_reply(true, true, offset, n), &data);
        }
        Err(err) => {
            eprintln!("Drive read failed for {rel}: {err}");
            complete_fetch_data(info, fetch_data_reply(true, false, offset, 0), &[]);
        }
    }
}

unsafe extern "system" fn fetch_placeholders(
    info: *const CF_CALLBACK_INFO,
    _params: *const CF_CALLBACK_PARAMETERS,
) {
    if info.is_null() {
        return;
    }
    let info = &*info;
    if info.CallbackContext.is_null() {
        transfer_placeholders(info, &[], false);
        return;
    }
    let ctx = &*(info.CallbackContext as *const CallbackCtx);
    let rel = relative_from_callback(ctx, info);
    match ctx.vfs.readdir(&rel) {
        Ok(entries) => {
            let specs: Vec<PlaceholderSpec> = entries
                .into_iter()
                .map(|entry| PlaceholderSpec {
                    name: entry.name,
                    path: entry.path,
                    dir: entry.dir,
                    size: entry.size,
                    object_id: entry.object_id,
                    sha256: entry.sha256,
                })
                .collect();
            transfer_placeholders(info, &specs, true);
        }
        Err(err) => {
            eprintln!("Drive placeholder listing failed for {rel}: {err}");
            transfer_placeholders(info, &[], false);
        }
    }
}

fn transfer_placeholders(info: &CF_CALLBACK_INFO, entries: &[PlaceholderSpec], success: bool) {
    let mut names: Vec<Vec<u16>> = Vec::new();
    let mut identities: Vec<Vec<u8>> = Vec::new();
    let mut infos: Vec<CF_PLACEHOLDER_CREATE_INFO> = Vec::new();
    for entry in entries {
        names.push(wide_str(&entry.name));
        identities.push(placeholder_identity(entry).into_bytes());
    }
    for (i, entry) in entries.iter().enumerate() {
        let mut placeholder = CF_PLACEHOLDER_CREATE_INFO::default();
        placeholder.RelativeFileName = PCWSTR(names[i].as_ptr());
        placeholder.FsMetadata = CF_FS_METADATA {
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
        placeholder.FileIdentity = identities[i].as_ptr() as *const _;
        placeholder.FileIdentityLength = identities[i].len() as u32;
        placeholder.Flags = CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC;
        infos.push(placeholder);
    }
    let op_info = CF_OPERATION_INFO {
        StructSize: std::mem::size_of::<CF_OPERATION_INFO>() as u32,
        Type: CF_OPERATION_TYPE_TRANSFER_PLACEHOLDERS,
        ConnectionKey: info.ConnectionKey,
        TransferKey: info.TransferKey,
        RequestKey: info.RequestKey,
        ..Default::default()
    };
    let mut op = CF_OPERATION_PARAMETERS::default();
    op.ParamSize = std::mem::size_of::<CF_OPERATION_PARAMETERS>() as u32;
    op.Anonymous.TransferPlaceholders.Flags =
        CF_OPERATION_TRANSFER_PLACEHOLDERS_FLAG_DISABLE_ON_DEMAND_POPULATION;
    op.Anonymous.TransferPlaceholders.CompletionStatus = if success {
        STATUS_SUCCESS
    } else {
        STATUS_UNSUCCESSFUL
    };
    op.Anonymous.TransferPlaceholders.PlaceholderTotalCount = infos.len() as i64;
    op.Anonymous.TransferPlaceholders.PlaceholderArray = if infos.is_empty() {
        std::ptr::null_mut()
    } else {
        infos.as_mut_ptr()
    };
    op.Anonymous.TransferPlaceholders.PlaceholderCount = infos.len() as u32;
    unsafe {
        let _ = CfExecute(&op_info, &mut op);
    }
}

fn placeholder_dirty_state(path: &Path) -> (Option<bool>, Option<i64>) {
    let wide_path = wide(path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            FILE_READ_ATTRIBUTES.0 | FILE_READ_DATA.0 | FILE_WRITE_DATA.0 | FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };
    let Ok(handle) = handle else {
        return (None, None);
    };
    let mut info = CF_PLACEHOLDER_STANDARD_INFO::default();
    let result = unsafe {
        CfGetPlaceholderInfo(
            handle,
            CF_PLACEHOLDER_INFO_STANDARD,
            &mut info as *mut _ as *mut _,
            std::mem::size_of::<CF_PLACEHOLDER_STANDARD_INFO>() as u32,
            None,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if result.is_err() {
        return (None, None);
    }
    (
        Some(info.InSyncState == CF_IN_SYNC_STATE_IN_SYNC),
        Some(info.ModifiedDataSize),
    )
}

unsafe extern "system" fn file_closed(
    info: *const CF_CALLBACK_INFO,
    params: *const CF_CALLBACK_PARAMETERS,
) {
    if info.is_null() {
        return;
    }
    let info = &*info;
    if info.CallbackContext.is_null() {
        return;
    }
    let ctx = &*(info.CallbackContext as *const CallbackCtx);
    let rel = relative_from_callback(ctx, info);
    if rel.is_empty() {
        return;
    }
    let local = ctx.mountpoint.join(rel.replace('/', "\\"));
    let deleted = if params.is_null() {
        false
    } else {
        (*params).Anonymous.CloseCompletion.Flags.0 & CF_CALLBACK_CLOSE_COMPLETION_FLAG_DELETED.0
            != 0
    };
    let is_dir = local.is_dir();
    if is_dir && !deleted {
        if ctx.vfs.stat(&rel).is_err() {
            if let Err(err) = ctx.vfs.mkdir(&rel) {
                eprintln!("Drive could not save folder {rel}: {err}");
            }
        }
        return;
    }
    let (in_sync, modified) = placeholder_dirty_state(&local);
    let local_meta = std::fs::metadata(&local).ok();
    let remote = ctx.vfs.stat(&rel).ok();
    let local_size = local_meta.as_ref().map(|m| m.len() as i64);
    let remote_size = remote.as_ref().map(|info| info.size);
    let mut local_matches = match (local_size, remote_size) {
        (Some(local_len), Some(remote_len)) if local_len != remote_len => Some(false),
        (Some(_), Some(_)) if in_sync == Some(true) && modified.unwrap_or(0) == 0 => Some(true),
        _ => None,
    };
    if close_needs_byte_compare(
        in_sync.is_some(),
        in_sync,
        modified,
        local_size,
        remote_size,
    ) {
        let local_bytes = std::fs::read(&local).ok();
        let store_bytes = ctx.vfs.read_file(&rel).ok();
        local_matches = match (&local_bytes, &store_bytes) {
            (Some(local), Some(store)) => Some(local == store),
            _ => local_matches,
        };
    }
    if !close_should_upload(is_dir, deleted, in_sync, modified, local_matches) {
        return;
    }
    match std::fs::read(&local) {
        Ok(data) => {
            if let Err(err) = ctx.vfs.write_file(&rel, &data) {
                eprintln!("Drive could not save {rel} after close: {err}");
            } else if in_sync.is_none() {
                let _ = convert_to_placeholder(&local, &rel);
            }
        }
        Err(err) => eprintln!("Drive could not read {rel} after close: {err}"),
    }
}

fn convert_to_placeholder(path: &Path, identity: &str) -> Result<(), String> {
    with_file_handle(path, |handle| unsafe {
        let bytes = identity.as_bytes();
        CfConvertToPlaceholder(
            handle,
            Some(bytes.as_ptr() as *const _),
            bytes.len() as u32,
            CF_CONVERT_FLAG_MARK_IN_SYNC,
            None,
            None,
        )
        .map_err(|e| e.to_string())
    })
}

fn update_placeholder(path: &Path, spec: &PlaceholderSpec) -> Result<(), String> {
    with_exclusive_file_handle(path, |handle| unsafe {
        let meta = CF_FS_METADATA {
            BasicInfo: windows::Win32::Storage::FileSystem::FILE_BASIC_INFO {
                FileAttributes: if spec.dir {
                    FILE_ATTRIBUTE_DIRECTORY.0
                } else {
                    FILE_ATTRIBUTE_NORMAL.0
                },
                ..Default::default()
            },
            FileSize: if spec.dir { 0 } else { spec.size.max(0) },
        };
        let identity = placeholder_identity(spec);
        let bytes = identity.as_bytes();
        let flags = if spec.dir {
            CF_UPDATE_FLAG_MARK_IN_SYNC
        } else {
            CF_UPDATE_FLAG_MARK_IN_SYNC | CF_UPDATE_FLAG_DEHYDRATE
        };
        CfUpdatePlaceholder(
            handle,
            Some(&meta),
            Some(bytes.as_ptr() as *const _),
            bytes.len() as u32,
            None,
            flags,
            None,
            None,
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
}

fn placeholder_file_identity(path: &Path) -> Option<String> {
    let wide_path = wide(path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            FILE_READ_ATTRIBUTES.0 | FILE_READ_DATA.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .ok()?;
    let header = std::mem::size_of::<CF_PLACEHOLDER_STANDARD_INFO>();
    let mut buf = vec![0u8; header + 4096];
    let result = unsafe {
        CfGetPlaceholderInfo(
            handle,
            CF_PLACEHOLDER_INFO_STANDARD,
            buf.as_mut_ptr() as *mut _,
            buf.len() as u32,
            None,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if result.is_err() {
        return None;
    }
    let info = unsafe { &*(buf.as_ptr() as *const CF_PLACEHOLDER_STANDARD_INFO) };
    if info.FileIdentityLength == 0 {
        return None;
    }
    let offset = std::mem::offset_of!(CF_PLACEHOLDER_STANDARD_INFO, FileIdentity);
    let len = info.FileIdentityLength as usize;
    if offset + len > buf.len() {
        return None;
    }
    String::from_utf8(buf[offset..offset + len].to_vec()).ok()
}

fn folder_tree_is_clean(path: &Path) -> bool {
    let mut dirty = Vec::new();
    fn walk(path: &Path, dirty: &mut Vec<bool>) {
        let Ok(entries) = std::fs::read_dir(path) else {
            dirty.push(true);
            return;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            if child.is_dir() {
                walk(&child, dirty);
                continue;
            }
            let (in_sync, _) = placeholder_dirty_state(&child);
            let unsynced = in_sync != Some(true);
            dirty.push(unsynced);
        }
    }
    walk(path, &mut dirty);
    folder_delete_is_safe(&dirty)
}

fn local_file_ready_to_upload(path: &Path) -> bool {
    let age_ms = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|mtime| mtime.elapsed().ok())
        .map(|age| age.as_millis() as u64)
        .unwrap_or(u64::MAX);
    let locked = file_is_exclusively_locked(path);
    !local_write_still_settling(age_ms, locked)
}

fn file_is_exclusively_locked(path: &Path) -> bool {
    let wide_path = wide(path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            FILE_READ_DATA.0,
            windows::Win32::Storage::FileSystem::FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };
    match handle {
        Ok(handle) => {
            unsafe {
                let _ = CloseHandle(handle);
            }
            false
        }
        Err(_) => true,
    }
}

fn with_exclusive_file_handle(
    path: &Path,
    op: impl FnOnce(windows::Win32::Foundation::HANDLE) -> Result<(), String>,
) -> Result<(), String> {
    let wide_path = wide(path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            FILE_READ_ATTRIBUTES.0 | FILE_READ_DATA.0 | FILE_WRITE_DATA.0 | FILE_WRITE_ATTRIBUTES.0,
            windows::Win32::Storage::FileSystem::FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|e| e.to_string())?;
    let result = op(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

fn dehydrate_path(path: &Path) -> Result<(), String> {
    with_file_handle(path, |handle| unsafe {
        CfDehydratePlaceholder(handle, 0, -1, CF_DEHYDRATE_FLAG_NONE, None)
            .map_err(|e| e.to_string())
    })
}

fn with_file_handle(
    path: &Path,
    op: impl FnOnce(windows::Win32::Foundation::HANDLE) -> Result<(), String>,
) -> Result<(), String> {
    let wide_path = wide(path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide_path.as_ptr()),
            FILE_READ_ATTRIBUTES.0 | FILE_READ_DATA.0 | FILE_WRITE_DATA.0 | FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|e| e.to_string())?;
    let result = op(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

fn ack_delete(info: &CF_CALLBACK_INFO, success: bool) {
    let op_info = CF_OPERATION_INFO {
        StructSize: std::mem::size_of::<CF_OPERATION_INFO>() as u32,
        Type: CF_OPERATION_TYPE_ACK_DELETE,
        ConnectionKey: info.ConnectionKey,
        TransferKey: info.TransferKey,
        RequestKey: info.RequestKey,
        ..Default::default()
    };
    let mut op = CF_OPERATION_PARAMETERS::default();
    op.ParamSize = std::mem::size_of::<CF_OPERATION_PARAMETERS>() as u32;
    op.Anonymous.AckDelete.Flags = CF_OPERATION_ACK_DELETE_FLAG_NONE;
    op.Anonymous.AckDelete.CompletionStatus = if success {
        STATUS_SUCCESS
    } else {
        STATUS_UNSUCCESSFUL
    };
    unsafe {
        let _ = CfExecute(&op_info, &mut op);
    }
}

fn ack_rename(info: &CF_CALLBACK_INFO, success: bool) {
    let op_info = CF_OPERATION_INFO {
        StructSize: std::mem::size_of::<CF_OPERATION_INFO>() as u32,
        Type: CF_OPERATION_TYPE_ACK_RENAME,
        ConnectionKey: info.ConnectionKey,
        TransferKey: info.TransferKey,
        RequestKey: info.RequestKey,
        ..Default::default()
    };
    let mut op = CF_OPERATION_PARAMETERS::default();
    op.ParamSize = std::mem::size_of::<CF_OPERATION_PARAMETERS>() as u32;
    op.Anonymous.AckRename.Flags = CF_OPERATION_ACK_RENAME_FLAG_NONE;
    op.Anonymous.AckRename.CompletionStatus = if success {
        STATUS_SUCCESS
    } else {
        STATUS_UNSUCCESSFUL
    };
    unsafe {
        let _ = CfExecute(&op_info, &mut op);
    }
}

unsafe extern "system" fn notify_delete(
    info: *const CF_CALLBACK_INFO,
    _params: *const CF_CALLBACK_PARAMETERS,
) {
    if info.is_null() {
        return;
    }
    let info = &*info;
    if info.CallbackContext.is_null() {
        ack_delete(info, false);
        return;
    }
    let ctx = &*(info.CallbackContext as *const CallbackCtx);
    let rel = relative_from_callback(ctx, info);
    if rel.is_empty() {
        ack_delete(info, true);
        return;
    }
    match ctx.vfs.remove(&rel) {
        Ok(()) => ack_delete(info, true),
        Err(err) => {
            eprintln!("Drive delete failed for {rel}: {err}");
            ack_delete(info, false);
        }
    }
}

unsafe extern "system" fn notify_rename(
    info: *const CF_CALLBACK_INFO,
    params: *const CF_CALLBACK_PARAMETERS,
) {
    if info.is_null() {
        return;
    }
    let info = &*info;
    if info.CallbackContext.is_null() {
        ack_rename(info, false);
        return;
    }
    let ctx = &*(info.CallbackContext as *const CallbackCtx);
    let from = relative_from_callback(ctx, info);
    let dest_raw = if params.is_null() {
        String::new()
    } else {
        (*params)
            .Anonymous
            .Rename
            .TargetPath
            .to_string()
            .unwrap_or_default()
    };
    let dest_rel = if dest_raw.is_empty() {
        None
    } else {
        let volume = info.VolumeDosName.to_string().unwrap_or_default();
        let rel =
            relative_from_callback_path(&dest_raw, &volume, &ctx.mountpoint.to_string_lossy());
        if dest_looks_outside_mount(&dest_raw, &ctx.mountpoint.to_string_lossy(), &rel) {
            None
        } else {
            Some(rel)
        }
    };
    match rename_action(&from, dest_rel.as_deref()) {
        RenameAction::Ignore => ack_rename(info, true),
        RenameAction::Rename { from, to } => match ctx.vfs.rename(&from, &to) {
            Ok(()) => ack_rename(info, true),
            Err(err) => {
                eprintln!("Drive rename failed for {from} -> {to}: {err}");
                ack_rename(info, false);
            }
        },
        RenameAction::Delete { path } => match ctx.vfs.remove(&path) {
            Ok(()) => ack_rename(info, true),
            Err(err) => {
                eprintln!("Drive move-out delete failed for {path}: {err}");
                ack_rename(info, false);
            }
        },
    }
}

fn dest_looks_outside_mount(dest_raw: &str, mountpoint: &str, dest_rel: &str) -> bool {
    let dest = dest_raw.replace('\\', "/").to_ascii_lowercase();
    let mount = mountpoint.replace('\\', "/").to_ascii_lowercase();
    if dest.contains(&mount) {
        return false;
    }
    // If stripping failed, dest_rel still looks like an absolute path.
    dest_rel.contains(':') || dest_rel.starts_with("device/")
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
