//! Rotating timestamped log in the app data directory.
//!
//! Lines never include recovery phrases, tokens, or other secrets.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_BYTES: u64 = 1_000_000;
const LOG_NAME: &str = "tessera.log";
const ROTATED_NAME: &str = "tessera.log.1";

struct LogState {
    dir: PathBuf,
}

static LOG: Mutex<Option<LogState>> = Mutex::new(None);

/// Start writing `tessera.log` in `dir`. Safe to call more than once.
pub fn init_log(dir: impl AsRef<Path>) {
    let dir = dir.as_ref().to_path_buf();
    let _ = fs::create_dir_all(&dir);
    *LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(LogState { dir });
    log_line("Tessera is ready.");
}

pub fn log_path() -> Option<PathBuf> {
    LOG.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|state| state.dir.join(LOG_NAME))
}

pub fn read_log_text() -> String {
    let Some(path) = log_path() else {
        return String::new();
    };
    let mut text = String::new();
    if let Some(dir) = path.parent() {
        let rotated = dir.join(ROTATED_NAME);
        if let Ok(prev) = fs::read_to_string(&rotated) {
            text.push_str(&prev);
            if !text.ends_with('\n') {
                text.push('\n');
            }
        }
    }
    if let Ok(current) = fs::read_to_string(&path) {
        text.push_str(&current);
    }
    text
}

pub fn log_line(message: &str) {
    let redacted = redact(message);
    let stamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let line = format!("{stamp} {redacted}\n");
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_mut() else {
        return;
    };
    rotate_if_needed(&state.dir);
    let path = state.dir.join(LOG_NAME);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn rotate_if_needed(dir: &Path) {
    let path = dir.join(LOG_NAME);
    let Ok(meta) = fs::metadata(&path) else {
        return;
    };
    if meta.len() < MAX_BYTES {
        return;
    }
    let rotated = dir.join(ROTATED_NAME);
    let _ = fs::remove_file(&rotated);
    let _ = fs::rename(&path, &rotated);
}

fn redact(message: &str) -> String {
    let lower = message.to_lowercase();
    if lower.contains("recovery phrase")
        || lower.contains("mnemonic")
        || lower.contains("app_key")
        || lower.contains("app key")
        || lower.contains("authorization:")
        || lower.contains("bearer ")
    {
        return "[redacted]".into();
    }
    let mut out = String::new();
    for token in message.split_whitespace() {
        if looks_secret(token) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str("[redacted]");
        } else {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(token);
        }
    }
    if out.is_empty() {
        message.to_string()
    } else {
        out
    }
}

fn looks_secret(token: &str) -> bool {
    let trimmed = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    if trimmed.len() >= 32 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    let lower = trimmed.to_lowercase();
    lower.starts_with("sk-") || lower.contains("token=")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_file_gets_timestamped_lines_and_hides_secrets() {
        let dir = tempfile::tempdir().unwrap();
        init_log(dir.path());
        log_line("Folder sync listing finished.");
        log_line("recovery phrase abandon abandon abandon");
        log_line("token=super-secret-value");
        let text = read_log_text();
        assert!(text.contains("Folder sync listing finished."));
        assert!(text.contains("Tessera is ready."));
        assert!(!text.to_lowercase().contains("abandon"));
        assert!(!text.contains("super-secret-value"));
        assert!(dir.path().join("tessera.log").is_file());
        let first = text.lines().next().unwrap_or("");
        assert!(first.contains('T') && first.contains('Z'));
    }
}
