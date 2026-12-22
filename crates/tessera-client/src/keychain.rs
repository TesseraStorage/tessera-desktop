//! OS keychain. Logout deletes every entry this module writes.
//!
//! A new build can have a different code signature. macOS then asks before
//! it will hand over these items, and that question can sit unanswered.
//! Reading the items runs on its own thread and gives up after a short wait
//! so startup can show the sign-in screen.

use std::time::Duration;

use keyring::Entry;
use zeroize::Zeroize;

const SERVICE: &str = "tessera-desktop";
const SESSION: &str = "session";
const LEGACY: [&str; 4] = ["account-id", "app-id", "api-key", "app-key"];

/// How long startup will wait for the keychain before showing sign-in.
/// A hidden prompt must not hold the window on the opening screen.
pub const LOAD_TIMEOUT: Duration = Duration::from_secs(2);

pub const UNAVAILABLE: &str = "The saved sign-in could not be read. Sign in again.";

pub const SAVE_FAILED: &str = "Your sign-in could not be saved on this computer. You are signed in for now. Sign in again the next time you open Tessera.";

#[derive(Clone)]
pub struct SavedSession {
    pub account_id: String,
    pub app_id: String,
    pub api_key: String,
    pub app_key: [u8; 32],
    /// Name chosen at signup. Empty when the person did not pick one.
    pub display_name: String,
}

impl Drop for SavedSession {
    fn drop(&mut self) {
        self.api_key.zeroize();
        self.app_key.zeroize();
    }
}

pub fn save(session: &SavedSession) -> Result<(), String> {
    save_in(&OsItems, session).map_err(|_| SAVE_FAILED.to_string())
}

/// Reads the saved sign-in. Gives up when `read` does not finish in time,
/// or when it returns an error, and always uses the same plain sentence.
/// A timed-out read does not change what is stored, and the next call starts
/// clean.
pub async fn read_within<T, F>(timeout: Duration, read: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("keychain-load".into())
        .spawn(move || {
            let _ = tx.send(read());
        })
        .map_err(|_| UNAVAILABLE.to_string())?;
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(Ok(value))) => Ok(value),
        _ => Err(UNAVAILABLE.to_string()),
    }
}

pub async fn load_within(timeout: Duration) -> Result<Option<SavedSession>, String> {
    read_within(timeout, load).await
}

pub async fn save_within(timeout: Duration, session: &SavedSession) -> Result<(), String> {
    let session = session.clone();
    read_within(timeout, move || save(&session)).await
}

pub async fn clear_within(timeout: Duration) -> Result<(), String> {
    read_within(timeout, clear).await
}

pub fn load() -> Result<Option<SavedSession>, String> {
    load_in(&OsItems)
}

pub fn clear() -> Result<(), String> {
    clear_in(&OsItems).map_err(|_| UNAVAILABLE.to_string())
}

enum Slot {
    Empty,
    Value(String),
    Denied,
}

trait Items {
    fn get(&self, name: &str) -> Slot;
    fn put(&self, name: &str, value: &str) -> Result<(), ()>;
    fn del(&self, name: &str);
}

struct OsItems;

impl Items for OsItems {
    fn get(&self, name: &str) -> Slot {
        let Ok(item) = Entry::new(SERVICE, name) else {
            return Slot::Denied;
        };
        match item.get_password() {
            Ok(value) => Slot::Value(value),
            Err(keyring::Error::NoEntry) => Slot::Empty,
            Err(_) => Slot::Denied,
        }
    }

    fn put(&self, name: &str, value: &str) -> Result<(), ()> {
        let item = Entry::new(SERVICE, name).map_err(|_| ())?;
        item.set_password(value).map_err(|_| ())
    }

    fn del(&self, name: &str) {
        if let Ok(item) = Entry::new(SERVICE, name) {
            let _ = item.delete_credential();
        }
    }
}

fn load_in(items: &impl Items) -> Result<Option<SavedSession>, String> {
    match items.get(SESSION) {
        Slot::Value(raw) => match session_from_json(&raw) {
            Some(session) => Ok(Some(session)),
            None => {
                forget(items);
                Err(UNAVAILABLE.to_string())
            }
        },
        Slot::Empty => match legacy_session(items) {
            Ok(None) => Ok(None),
            Ok(Some(session)) => {
                let _ = save_in(items, &session);
                forget_legacy(items);
                Ok(Some(session))
            }
            Err(()) => Err(UNAVAILABLE.to_string()),
        },
        Slot::Denied => {
            // A new build or a signature change can deny the read. Keep the
            // saved sign-in so the next launch can try again.
            Err(UNAVAILABLE.to_string())
        }
    }
}

fn save_in(items: &impl Items, session: &SavedSession) -> Result<(), ()> {
    let raw = session_json(session);
    if items.put(SESSION, &raw).is_err() {
        items.del(SESSION);
        items.put(SESSION, &raw)?;
    }
    forget_legacy(items);
    Ok(())
}

fn clear_in(items: &impl Items) -> Result<(), ()> {
    forget(items);
    Ok(())
}

fn forget(items: &impl Items) {
    items.del(SESSION);
    forget_legacy(items);
}

fn forget_legacy(items: &impl Items) {
    for name in LEGACY {
        items.del(name);
    }
}

fn legacy_session(items: &impl Items) -> Result<Option<SavedSession>, ()> {
    let mut parts = Vec::with_capacity(4);
    for name in LEGACY {
        match items.get(name) {
            Slot::Empty => return Ok(None),
            Slot::Denied => return Err(()),
            Slot::Value(value) => parts.push(value),
        }
    }
    let bytes = hex::decode(parts[3].trim()).map_err(|_| ())?;
    if bytes.len() != 32 {
        return Err(());
    }
    let mut app_key = [0u8; 32];
    app_key.copy_from_slice(&bytes);
    Ok(Some(SavedSession {
        account_id: parts[0].clone(),
        app_id: parts[1].clone(),
        api_key: parts[2].clone(),
        app_key,
        display_name: String::new(),
    }))
}

fn session_json(session: &SavedSession) -> String {
    serde_json::json!({
        "account_id": session.account_id,
        "app_id": session.app_id,
        "api_key": session.api_key,
        "app_key": hex::encode(session.app_key),
        "display_name": session.display_name,
    })
    .to_string()
}

fn session_from_json(raw: &str) -> Option<SavedSession> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let account_id = value.get("account_id")?.as_str()?.to_string();
    let app_id = value.get("app_id")?.as_str()?.to_string();
    let api_key = value.get("api_key")?.as_str()?.to_string();
    let app_key_hex = value.get("app_key")?.as_str()?;
    let bytes = hex::decode(app_key_hex.trim()).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    let mut app_key = [0u8; 32];
    app_key.copy_from_slice(&bytes);
    Some(SavedSession {
        account_id,
        app_id,
        api_key,
        app_key,
        display_name: value
            .get("display_name")
            .and_then(|item| item.as_str())
            .unwrap_or("")
            .trim()
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_finished_read_is_returned() {
        let value = read_within(Duration::from_millis(500), || Ok(7))
            .await
            .unwrap();
        assert_eq!(value, 7);
    }

    #[tokio::test]
    async fn a_keychain_error_is_a_plain_sentence() {
        let err = read_within(Duration::from_millis(500), || {
            Err::<(), String>(
                "User interaction is not allowed. (errSecInteractionNotAllowed)".into(),
            )
        })
        .await
        .unwrap_err();
        assert_eq!(err, UNAVAILABLE);
        assert!(!err.contains("errSec"));
    }

    #[tokio::test]
    async fn a_read_that_does_not_return_gives_up() {
        let started = std::time::Instant::now();
        let err = read_within(Duration::from_millis(150), || {
            std::thread::sleep(Duration::from_secs(30));
            Ok(())
        })
        .await
        .unwrap_err();
        assert_eq!(err, UNAVAILABLE);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn the_next_read_still_works_after_a_timeout() {
        let _ = read_within(Duration::from_millis(80), || {
            std::thread::sleep(Duration::from_secs(30));
            Ok(())
        })
        .await;
        let value = read_within(Duration::from_millis(500), || Ok("ready"))
            .await
            .unwrap();
        assert_eq!(value, "ready");
    }

    struct Mem {
        items: std::sync::Mutex<std::collections::HashMap<String, String>>,
        deny: std::sync::Mutex<std::collections::HashSet<String>>,
        fail_put: std::sync::Mutex<u32>,
    }

    impl Mem {
        fn new() -> Self {
            Self {
                items: std::sync::Mutex::new(std::collections::HashMap::new()),
                deny: std::sync::Mutex::new(std::collections::HashSet::new()),
                fail_put: std::sync::Mutex::new(0),
            }
        }
    }

    impl Items for Mem {
        fn get(&self, name: &str) -> Slot {
            if self.deny.lock().unwrap().contains(name) {
                return Slot::Denied;
            }
            match self.items.lock().unwrap().get(name) {
                Some(value) => Slot::Value(value.clone()),
                None => Slot::Empty,
            }
        }

        fn put(&self, name: &str, value: &str) -> Result<(), ()> {
            let mut left = self.fail_put.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return Err(());
            }
            self.items.lock().unwrap().insert(name.to_string(), value.to_string());
            Ok(())
        }

        fn del(&self, name: &str) {
            self.items.lock().unwrap().remove(name);
            self.deny.lock().unwrap().remove(name);
        }
    }

    fn sample() -> SavedSession {
        SavedSession {
            account_id: "acct-test".into(),
            app_id: "app".into(),
            api_key: "api".into(),
            app_key: [7u8; 32],
            display_name: String::new(),
        }
    }

    #[test]
    fn four_old_items_become_one_item() {
        let mem = Mem::new();
        let session = sample();
        mem.items.lock().unwrap().insert("account-id".into(), session.account_id.clone());
        mem.items.lock().unwrap().insert("app-id".into(), session.app_id.clone());
        mem.items.lock().unwrap().insert("api-key".into(), session.api_key.clone());
        mem.items.lock().unwrap().insert("app-key".into(), hex::encode(session.app_key));
        let loaded = load_in(&mem).unwrap().unwrap();
        assert_eq!(loaded.account_id, session.account_id);
        assert_eq!(loaded.app_key, session.app_key);
        assert!(mem.items.lock().unwrap().contains_key(SESSION));
        assert!(!mem.items.lock().unwrap().contains_key("api-key"));
        assert!(!mem.items.lock().unwrap().contains_key("app-key"));
    }

    #[test]
    fn a_denied_read_keeps_the_saved_sign_in() {
        let mem = Mem::new();
        mem.items.lock().unwrap().insert(SESSION.into(), session_json(&sample()));
        mem.deny.lock().unwrap().insert(SESSION.into());
        let err = match load_in(&mem) {
            Err(err) => err,
            Ok(_) => panic!("a denied read should not return a sign-in"),
        };
        assert_eq!(err, UNAVAILABLE);
        assert!(!err.contains("errSec"));
        assert!(mem.items.lock().unwrap().contains_key(SESSION));
    }

    #[test]
    fn corrupt_saved_sign_in_is_removed() {
        let mem = Mem::new();
        mem.items.lock().unwrap().insert(SESSION.into(), "{not-json".into());
        let err = match load_in(&mem) {
            Err(err) => err,
            Ok(_) => panic!("corrupt data should not return a sign-in"),
        };
        assert_eq!(err, UNAVAILABLE);
        assert!(!mem.items.lock().unwrap().contains_key(SESSION));
    }

    #[test]
    fn a_failed_save_is_replaced_and_a_second_failure_stays_plain() {
        let mem = Mem::new();
        *mem.fail_put.lock().unwrap() = 1;
        save_in(&mem, &sample()).unwrap();
        assert!(mem.items.lock().unwrap().contains_key(SESSION));

        let mem = Mem::new();
        *mem.fail_put.lock().unwrap() = 2;
        let err = save_in(&mem, &sample()).unwrap_err();
        let _ = err;
        assert!(!SAVE_FAILED.contains("errSec"));
        assert!(SAVE_FAILED.contains("could not be saved"));
        assert!(!mem.items.lock().unwrap().contains_key(SESSION));
    }
}
