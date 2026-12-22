//! macOS File Provider host. The extension talks to this process over a
//! local socket. Unsigned builds report that Finder approval is needed.

#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};

use crate::fs::{OpenFlags, Vfs};
use crate::macos_proto::{
    base64_encode, decode_write_payload, fail_reply, interpret_registration, registration_result,
    RegisterDecision,
};

#[derive(Debug, Deserialize)]
struct Request {
    op: String,
    path: Option<String>,
    dest: Option<String>,
    data_b64: Option<String>,
}

#[derive(Debug, Serialize)]
struct Reply {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entries: Option<Vec<EntryDto>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data_b64: Option<String>,
}

#[derive(Debug, Serialize)]
struct EntryDto {
    name: String,
    path: String,
    dir: bool,
    size: i64,
}

pub struct FileProviderHost {
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FileProviderHost {
    pub fn start(vfs: Arc<Vfs>, socket: &Path) -> std::io::Result<Self> {
        if socket.exists() {
            let _ = std::fs::remove_file(socket);
        }
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let listener = UnixListener::bind(socket)?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let thread = thread::spawn(move || serve(listener, vfs, stop_thread));
        Ok(Self {
            socket: socket.to_path_buf(),
            stop,
            thread: Some(thread),
        })
    }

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
    if len > 64 * 1024 * 1024 {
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
        Err(_) => Reply {
            ok: false,
            error: Some("bad request".into()),
            entries: None,
            data_b64: None,
        },
    };
    let payload = serde_json::to_vec(&reply).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    write_frame(&mut stream, &payload)?;
    Ok(())
}

fn dispatch(vfs: &Arc<Vfs>, req: Request) -> Reply {
    let path = req.path.unwrap_or_default();
    match req.op.as_str() {
        "readdir" => match vfs.readdir(&path) {
            Ok(list) => Reply {
                ok: true,
                error: None,
                entries: Some(
                    list.into_iter()
                        .map(|e| EntryDto {
                            name: e.name,
                            path: e.path,
                            dir: e.dir,
                            size: e.size,
                        })
                        .collect(),
                ),
                data_b64: None,
            },
            Err(err) => fail_detail("readdir", &err.to_string()),
        },
        "read" => match vfs.read_file(&path) {
            Ok(data) => Reply {
                ok: true,
                error: None,
                entries: None,
                data_b64: Some(base64_encode(&data)),
            },
            Err(err) => fail_detail("read", &err.to_string()),
        },
        "write" => {
            let data = match decode_write_payload(req.data_b64.as_deref()) {
                Ok(data) => data,
                Err(err) => return fail_detail("write", &err),
            };
            match vfs.write_file(&path, &data) {
                Ok(()) => ok(),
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
        other => fail_detail(other, "unsupported drive request"),
    }
}

fn ok() -> Reply {
    Reply {
        ok: true,
        error: None,
        entries: None,
        data_b64: None,
    }
}

fn fail_detail(op: &str, detail: &str) -> Reply {
    let reply = fail_reply(detail);
    eprintln!(
        "File Provider {op} failed: {}",
        reply.error.as_deref().unwrap_or(detail)
    );
    Reply {
        ok: reply.ok,
        error: reply.error,
        entries: None,
        data_b64: None,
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
    run_domain_helper(false)
}

/// Remove the File Provider domain when Drive is turned off.
pub fn unregister_domain() -> Result<(), String> {
    run_domain_helper(true)
}

fn run_domain_helper(remove: bool) -> Result<(), String> {
    let helper = helper_path();
    let helper_present = helper.as_ref().is_some_and(|path| path.exists());
    let mut helper_ok = None;
    if helper_present {
        if let Some(helper) = helper.as_ref() {
            let mut command = std::process::Command::new(helper);
            if remove {
                command.arg("remove");
            }
            helper_ok = Some(command.status().map(|out| out.success()).unwrap_or(false));
        }
        if remove {
            return if helper_ok == Some(true) {
                Ok(())
            } else {
                Err("needs-approval".into())
            };
        }
        return registration_result(interpret_registration(true, helper_ok, false, ""));
    }
    if remove {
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
                eprintln!(
                    "File Provider registration helper is missing and pluginkit failed: {stderr}"
                );
            }
            registration_result(interpret_registration(
                false,
                None,
                out.status.success(),
                &stdout,
            ))
        }
        Err(err) => {
            eprintln!("File Provider registration could not query pluginkit: {err}");
            registration_result(RegisterDecision::NeedsApproval)
        }
    }
}

#[allow(dead_code)]
fn _open_flags() -> OpenFlags {
    OpenFlags::read_only()
}
