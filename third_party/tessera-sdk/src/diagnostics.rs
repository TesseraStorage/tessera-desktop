//! Recent transfer problems, for the notes a person can save from Settings.
//!
//! The text never includes a host key, an account key, a recovery phrase, a
//! signed request, or file bytes. Reasons are chosen from a fixed list.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use chrono::SecondsFormat;

const CAP: usize = 200;

static NOTES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Keeps a reason only when it is one of the labels the upload path produces.
pub(crate) fn safe_reason(reason: &str) -> &'static str {
    match reason {
        "timed out" => "timed out",
        "connection closed" => "connection closed",
        "could not connect" => "could not connect",
        "not enough funds" => "not enough funds",
        "host refused the write" => "host refused the write",
        _ => "host error",
    }
}

fn push(line: String) {
    let mut notes = NOTES.lock().unwrap();
    if notes.len() >= CAP {
        notes.pop_front();
    }
    notes.push_back(line);
}

fn stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub(crate) fn record_dropout(
    slab: usize,
    shard: usize,
    reason: &str,
    elapsed: Duration,
    usable: usize,
) {
    let reason = safe_reason(reason);
    let secs = elapsed.as_secs_f64();
    push(format!(
        "{} slab {slab} shard {shard} dropped out ({reason}) after {secs:.1}s. {usable} hosts still available.",
        stamp()
    ));
}

pub(crate) fn record_refill_failure(reason: &str) {
    let reason = if reason.contains("http://")
        || reason.contains("https://")
        || reason.contains("sc=")
        || reason.contains("ss=")
    {
        "request failed"
    } else {
        reason
    };
    push(format!(
        "{} Asking for storage hosts did not finish ({reason}).",
        stamp()
    ));
}

pub(crate) fn record_refill(received: usize) {
    push(format!(
        "{} Asked for storage hosts again and received {received}.",
        stamp()
    ));
}

pub(crate) fn record_busy() {
    push(format!(
        "{} The storage server was busy. The upload kept the hosts it already had.",
        stamp()
    ));
}

pub(crate) fn record_save_retry(reason: &str) {
    let reason = safe_reason(reason);
    push(format!(
        "{} Saving the upload did not finish ({reason}). Trying again.",
        stamp()
    ));
}

/// The notes written by Save diagnostics. Empty sessions say so.
pub fn transfer_notes() -> String {
    let notes = NOTES.lock().unwrap();
    let mut text = String::from("Tessera transfer notes\n");
    if notes.is_empty() {
        text.push_str("No transfer problems have been recorded in this session.\n");
        return text;
    }
    for line in notes.iter() {
        text.push_str(line);
        text.push('\n');
    }
    text
}

#[cfg(test)]
pub(crate) fn clear_notes() {
    NOTES.lock().unwrap().clear();
}

/// Tests that read the shared notes buffer must hold this for the whole test.
/// The buffer is process-wide, and a parallel test used to clear it mid-read.
#[cfg(test)]
pub(crate) fn lock_notes() -> NotesGuard {
    while NOTES_HELD
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_err()
    {
        std::thread::sleep(Duration::from_millis(1));
    }
    NotesGuard
}

#[cfg(test)]
static NOTES_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) struct NotesGuard;

#[cfg(test)]
impl Drop for NotesGuard {
    fn drop(&mut self) {
        NOTES_HELD.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sia_core_derive::cross_target_test]
    fn notes_keep_the_reason_and_drop_a_host_key() {
        let _guard = lock_notes();
        clear_notes();
        record_dropout(84, 14, "connection closed", Duration::from_millis(2800), 29);
        record_dropout(84, 15, "ed25519:abcdef", Duration::from_secs(1), 28);
        record_refill(40);
        record_save_retry("https://index.example/slabs?sc=secret");
        let text = transfer_notes();
        assert!(text.contains("connection closed"));
        assert!(text.contains("host error"));
        assert!(text.contains("slab 84 shard 14"));
        assert!(text.contains("29 hosts still available"));
        assert!(text.contains("received 40"));
        assert!(text.contains("Trying again"));
        assert!(!text.contains("ed25519"));
        assert!(!text.contains("sc="));
        assert!(!text.contains("https://"));
        clear_notes();
    }
}
