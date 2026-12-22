//! macOS File Provider host. The extension talks to this process over a
//! local socket. Unsigned builds report that Finder approval is needed.

#![cfg(target_os = "macos")]

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};

use crate::fs::{OpenFlags, Vfs};
use crate::macos_proto::{
    fail_reply, interpret_registration, registration_result, socket_path_fits, RegisterDecision,
    SOCKET_FILE_NAME,
};

#[derive(Debug, Deserialize)]
struct Request {
    op: String,
    path: Option<String>,
    dest: Option<String>,
    id: Option<String>,
    file: Option<String>,
    cursor: Option<String>,
}

#[derive(Debug, Serialize)]
struct Reply {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entries: Option<Vec<EntryDto>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entry: Option<EntryDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
struct EntryDto {
    name: String,
    path: String,
    dir: bool,
    size: i64,
    id: String,
}

pub struct FileProviderHost {
    socket: PathBuf,
    lock_path: PathBuf,
    _lock: std::fs::File,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FileProviderHost {
    pub fn start(vfs: Arc<Vfs>, socket: &Path) -> std::io::Result<Self> {
        if !socket_path_fits(&socket.to_string_lossy()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "socket path is too long",
            ));
        }
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let lock_path = socket.with_file_name(format!("{SOCKET_FILE_NAME}.lock"));
        let lock = OpenOptions::new()
            .create(true)
            .write(true)
            .open(&lock_path)?;
        let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                "drive socket is already in use",
            ));
        }
        if socket.exists() {
            if UnixStream::connect(socket).is_ok() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AddrInUse,
                    "drive socket is already in use",
                ));
            }
            let _ = std::fs::remove_file(socket);
        }
        let listener = UnixListener::bind(socket)?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let thread = thread::spawn(move || serve(listener, vfs, stop_thread));
        Ok(Self {
            socket: socket.to_path_buf(),
            lock_path,
            _lock: lock,
            stop,
            thread: Some(thread),
        })
    }

    #[allow(dead_code)]
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for FileProviderHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.socket);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

fn serve(listener: UnixListener, vfs: Arc<Vfs>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let vfs = Arc::clone(&vfs);
                thread::spawn(move || {
                    let _ = handle_client(stream, vfs);
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(std::time::Duration::from_millis(40));
            }
            Err(_) => break,
        }
    }
}

fn read_frame(stream: &mut UnixStream) -> std::io::Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

fn write_frame(stream: &mut UnixStream, payload: &[u8]) -> std::io::Result<()> {
    let len = (payload.len() as u32).to_be_bytes();
    stream.write_all(&len)?;
    stream.write_all(payload)?;
    stream.flush()
}

fn handle_client(mut stream: UnixStream, vfs: Arc<Vfs>) -> std::io::Result<()> {
    let body = read_frame(&mut stream)?;
    let reply = match serde_json::from_slice::<Request>(&body) {
        Ok(req) => dispatch(&vfs, req),
        Err(_) => fail("bad request"),
    };
    let payload = serde_json::to_vec(&reply).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    write_frame(&mut stream, &payload)?;
    Ok(())
}

fn entry_dto(info: crate::fs::Info) -> EntryDto {
    let id = crate::macos_proto::item_identifier(&info.object_id, &info.path, info.dir);
    EntryDto {
        name: info.name,
        path: info.path,
        dir: info.dir,
        size: info.size,
        id,
    }
}

fn dispatch(vfs: &Arc<Vfs>, req: Request) -> Reply {
    let path = match resolve_path(vfs, req.path.as_deref(), req.id.as_deref()) {
        Ok(path) => path,
        Err(reply) => return reply,
    };
    match req.op.as_str() {
        "readdir" => match vfs.readdir(&path) {
            Ok(list) => Reply {
                ok: true,
                error: None,
                code: None,
                entries: Some(list.into_iter().map(entry_dto).collect()),
                entry: None,
                file: None,
                cursor: Some(vfs.catalog_cursor()),
                deleted: None,
            },
            Err(err) => fail_detail("readdir", &err.to_string()),
        },
        "stat" => match vfs.stat(&path) {
            Ok(info) => Reply {
                ok: true,
                error: None,
                code: None,
                entries: None,
                entry: Some(entry_dto(info)),
                file: None,
                cursor: None,
                deleted: None,
            },
            Err(err) => fail_detail("stat", &err.to_string()),
        },
        "read" => match vfs.read_file(&path) {
            Ok(data) => {
                let dest = req.file.clone().unwrap_or_else(|| {
                    std::env::temp_dir()
                        .join(format!("td-{}.bin", std::process::id()))
                        .to_string_lossy()
                        .into_owned()
                });
                if let Some(parent) = Path::new(&dest).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::write(&dest, data) {
                    Ok(()) => Reply {
                        ok: true,
                        error: None,
                        code: None,
                        entries: None,
                        entry: None,
                        file: Some(dest),
                        cursor: None,
                        deleted: None,
                    },
                    Err(err) => fail_detail("read", &err.to_string()),
                }
            }
            Err(err) => fail_detail("read", &err.to_string()),
        },
        "write" => {
            let data = if let Some(file) = req.file.as_deref() {
                match std::fs::read(file) {
                    Ok(data) => data,
                    Err(err) => return fail_detail("write", &err.to_string()),
                }
            } else {
                Vec::new()
            };
            match vfs.write_file(&path, &data) {
                Ok(()) => {
                    if let Some(file) = req.file.as_deref() {
                        let _ = std::fs::remove_file(file);
                    }
                    ok()
                }
                Err(err) => fail_detail("write", &err.to_string()),
            }
        }
        "mkdir" => match vfs.mkdir(&path) {
            Ok(()) => ok(),
            Err(err) => fail_detail("mkdir", &err.to_string()),
        },
        "remove" => match vfs.remove(&path) {
            Ok(()) => ok(),
            Err(err) => fail_detail("remove", &err.to_string()),
        },
        "rename" => match vfs.rename(&path, req.dest.as_deref().unwrap_or("")) {
            Ok(()) => ok(),
            Err(err) => fail_detail("rename", &err.to_string()),
        },
        "changes" => {
            let from = req
                .cursor
                .as_deref()
                .and_then(|text| text.parse().ok())
                .unwrap_or(0);
            let changes = vfs.changes_since(from);
            if changes.expired {
                return fail_detail("changes", "sync anchor expired");
            }
            Reply {
                ok: true,
                error: None,
                code: None,
                entries: Some(changes.updated.into_iter().map(entry_dto).collect()),
                entry: None,
                file: None,
                cursor: Some(changes.cursor),
                deleted: Some(changes.deleted),
            }
        }
        "cursor" => Reply {
            ok: true,
            error: None,
            code: None,
            entries: None,
            entry: None,
            file: None,
            cursor: Some(vfs.catalog_cursor()),
            deleted: None,
        },
        other => fail_detail(other, "unsupported drive request"),
    }
}

fn resolve_path(vfs: &Arc<Vfs>, path: Option<&str>, id: Option<&str>) -> Result<String, Reply> {
    if let Some(path) = path.filter(|p| !p.is_empty()) {
        return Ok(path.to_string());
    }
    let Some(id) = id.filter(|value| !value.is_empty()) else {
        return Ok(String::new());
    };
    crate::macos_proto::resolve_item_id(id, |object_id| {
        vfs.store()
            .list()
            .ok()?
            .into_iter()
            .find(|obj| obj.id == object_id)
            .map(|obj| obj.path)
    })
    .map_err(|detail| fail_detail("stat", detail))
}

fn ok() -> Reply {
    Reply {
        ok: true,
        error: None,
        code: None,
        entries: None,
        entry: None,
        file: None,
        cursor: None,
        deleted: None,
    }
}

fn fail(detail: &str) -> Reply {
    fail_detail("request", detail)
}

fn fail_detail(op: &str, detail: &str) -> Reply {
    let reply = fail_reply(detail);
    let logged = reply.error.as_deref().unwrap_or(detail);
    tessera_model::log_line(&format!("Drive {op} failed: {logged}"));
    Reply {
        ok: reply.ok,
        error: reply.error,
        code: Some(format!(
            "{:?}",
            crate::macos_proto::map_provider_error(detail)
        )),
        entries: None,
        entry: None,
        file: None,
        cursor: None,
        deleted: None,
    }
}

fn helper_path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("tessera-register-domain")))
}

/// Register the File Provider domain with the system. Unsigned CI builds
/// cannot add a domain; the caller shows a plain-language note instead.
pub fn register_domain() -> Result<(), String> {
    run_domain_helper(&[])
}

/// Remove the File Provider domain when Drive is turned off.
pub fn unregister_domain() -> Result<(), String> {
    run_domain_helper(&["remove"])
}

pub fn user_visible_path() -> Option<PathBuf> {
    helper_stdout(&["url"]).and_then(|text| {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        }
    })
}

pub fn signal_enumerator() {
    let _ = helper_stdout(&["signal"]);
}

fn helper_stdout(args: &[&str]) -> Option<String> {
    let helper = helper_path()?;
    if !helper.exists() {
        return None;
    }
    let output = std::process::Command::new(helper)
        .args(args)
        .output()
        .ok()?;
    if !output.stderr.is_empty() {
        tessera_model::log_line(&format!(
            "Drive helper: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        None
    }
}

fn run_domain_helper(args: &[&str]) -> Result<(), String> {
    let helper = helper_path();
    let helper_present = helper.as_ref().is_some_and(|path| path.exists());
    let mut helper_ok = None;
    if helper_present {
        if let Some(helper) = helper.as_ref() {
            let output = std::process::Command::new(helper).args(args).output();
            match output {
                Ok(out) => {
                    if !out.stderr.is_empty() {
                        tessera_model::log_line(&format!(
                            "Drive helper: {}",
                            String::from_utf8_lossy(&out.stderr).trim()
                        ));
                    }
                    helper_ok = Some(out.status.success());
                }
                Err(err) => {
                    tessera_model::log_line(&format!("Drive helper could not start: {err}"));
                    helper_ok = Some(false);
                }
            }
        }
        if args.contains(&"remove") {
            return if helper_ok == Some(true) {
                Ok(())
            } else {
                Err("needs-approval".into())
            };
        }
        return registration_result(interpret_registration(true, helper_ok, false, ""));
    }
    if args.contains(&"remove") {
        return Ok(());
    }
    let status = std::process::Command::new("pluginkit")
        .args(["-m", "-i", crate::macos_proto::FILE_PROVIDER_BUNDLE_ID])
        .output();
    match status {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !out.status.success() {
                tessera_model::log_line(&format!(
                    "Drive registration helper is missing and the plugin query failed: {stderr}"
                ));
            }
            registration_result(interpret_registration(
                false,
                None,
                out.status.success(),
                &stdout,
            ))
        }
        Err(err) => {
            tessera_model::log_line(&format!(
                "Drive registration could not query installed plugins: {err}"
            ));
            registration_result(RegisterDecision::NeedsApproval)
        }
    }
}

#[allow(dead_code)]
fn _open_flags() -> OpenFlags {
    OpenFlags::read_only()
}
