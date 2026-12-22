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
    let mut text = strip_query_strings(message);
    text = redact_labeled_secrets(&text);
    let mut out = String::new();
    for token in text.split_whitespace() {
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
        text
    } else {
        out
    }
}

fn strip_query_strings(message: &str) -> String {
    let mut out = String::new();
    let mut rest = message;
    while let Some(index) = rest.find('?') {
        let before = &rest[..index];
        out.push_str(before);
        let after = &rest[index + 1..];
        let end = after
            .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(after.len());
        if after[..end].contains('=') {
            out.push_str("?[redacted]");
            rest = &after[end..];
        } else {
            out.push('?');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn redact_labeled_secrets(message: &str) -> String {
    let lower = message.to_lowercase();
    let labels = [
        "recovery phrase",
        "mnemonic",
        "app_key",
        "app key",
        "authorization:",
        "bearer ",
        "api_key",
        "api key",
    ];
    let mut cut = message.to_string();
    for label in labels {
        if let Some(index) = lower.find(label) {
            let keep = index + label.len();
            if keep <= cut.len() {
                cut.truncate(keep);
                cut.push_str(" [redacted]");
                return cut;
            }
        }
    }
    cut
}

fn looks_secret(token: &str) -> bool {
    let trimmed = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
    // Object ids are 64 hex chars and must stay in the log. Longer blobs and
    // tokens with a known prefix are secrets.
    if trimmed.len() > 64 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    let lower = trimmed.to_lowercase();
    lower.starts_with("sk-")
        || lower.contains("token=")
        || lower.starts_with("bearer")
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
        log_line("Sync listing step failed after 2s: HTTP 503 https://example.test/objects?sig=abc123&key=deadbeef");
        log_line("object aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899 stayed listed");
        let text = read_log_text();
        assert!(text.contains("Folder sync listing finished."));
        assert!(text.contains("Tessera is ready."));
        assert!(!text.to_lowercase().contains("abandon"));
        assert!(!text.contains("super-secret-value"));
        assert!(text.contains("HTTP 503"));
        assert!(text.contains("?[redacted]"));
        assert!(!text.contains("sig=abc123"));
        assert!(text.contains("aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899"));
        assert!(dir.path().join("tessera.log").is_file());
        let first = text.lines().next().unwrap_or("");
        assert!(first.contains('T') && first.contains('Z'));
    }
}
