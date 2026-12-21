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
            Err(_) => fail(),
        },
        "read" => match vfs.read_file(&path) {
            Ok(data) => Reply {
                ok: true,
                error: None,
                entries: None,
                data_b64: Some(base64_encode(&data)),
            },
            Err(_) => fail(),
        },
        "write" => {
            let data = req
                .data_b64
                .as_deref()
                .and_then(base64_decode)
                .unwrap_or_default();
            match vfs.write_file(&path, &data) {
                Ok(()) => ok(),
                Err(_) => fail(),
            }
        }
        "mkdir" => match vfs.mkdir(&path) {
            Ok(()) => ok(),
            Err(_) => fail(),
        },
        "remove" => match vfs.remove(&path) {
            Ok(()) => ok(),
            Err(_) => fail(),
        },
        "rename" => match vfs.rename(&path, req.dest.as_deref().unwrap_or("")) {
            Ok(()) => ok(),
            Err(_) => fail(),
        },
        _ => fail(),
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

fn fail() -> Reply {
    Reply {
        ok: false,
        error: Some("unavailable".into()),
        entries: None,
        data_b64: None,
    }
}

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let a = chunk[0] as u32;
        let b = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let c = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (a << 16) | (b << 8) | c;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(T[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(T[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = text.bytes().filter(|b| *b != b'=' && !b.is_ascii_whitespace()).collect();
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            n |= (val(*b)? as u32) << (18 - 6 * i);
        }
        out.push(((n >> 16) & 255) as u8);
        if chunk.len() > 2 {
            out.push(((n >> 8) & 255) as u8);
        }
        if chunk.len() > 3 {
            out.push((n & 255) as u8);
        }
    }
    Some(out)
}

/// Register the File Provider domain with the system. Unsigned CI builds
/// cannot add a domain; the caller shows a plain-language note instead.
pub fn register_domain() -> Result<(), String> {
    let helper = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("tessera-register-domain")));
    if let Some(helper) = helper {
        if helper.exists() {
            let status = std::process::Command::new(&helper).status();
            return match status {
                Ok(out) if out.success() => Ok(()),
                _ => Err("needs-approval".into()),
            };
        }
    }
    let status = std::process::Command::new("pluginkit")
        .args(["-m", "-i", "storage.tessera.desktop.fileprovider"])
        .output();
    match status {
        Ok(out) if out.status.success() => {
            // Presence of the plugin is not the same as adding the domain.
            Err("needs-approval".into())
        }
        _ => Err("needs-approval".into()),
    }
}

#[allow(dead_code)]
fn _open_flags() -> OpenFlags {
    OpenFlags::read_only()
}
