//! Portable File Provider helpers. These compile on every OS so registration,
//! write decoding, and error replies can be unit-tested without macOS.

use serde::Serialize;

pub const FILE_PROVIDER_BUNDLE_ID: &str = "storage.tessera.desktop.fileprovider";
pub const NEEDS_APPROVAL: &str = "needs-approval";
/// Short socket name so the Unix path stays under the 104-byte macOS limit.
pub const SOCKET_FILE_NAME: &str = "d.sock";
pub const MAX_UNIX_SOCKET_PATH: usize = 103;
pub const APP_GROUP_ID: &str = "group.storage.tessera.desktop";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderErrorKind {
    NoSuchItem,
    NotAuthenticated,
    ServerUnreachable,
    Failed,
}

pub fn socket_path_fits(path: &str) -> bool {
    path.len() <= MAX_UNIX_SOCKET_PATH
}

pub fn reply_ok(ok: Option<bool>) -> bool {
    ok == Some(true)
}

pub fn map_provider_error(detail: &str) -> ProviderErrorKind {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("no such file") || lower.contains("not found") || lower.contains("enoent") {
        ProviderErrorKind::NoSuchItem
    } else if lower.contains("sign in")
        || lower.contains("not authenticated")
        || lower.contains("unauthorized")
        || lower.contains("401")
    {
        ProviderErrorKind::NotAuthenticated
    } else if lower.contains("unreachable")
        || lower.contains("timed out")
        || lower.contains("connection")
        || lower.contains("offline")
    {
        ProviderErrorKind::ServerUnreachable
    } else {
        ProviderErrorKind::Failed
    }
}

pub fn sync_anchor_expired(detail: &str) -> bool {
    detail.to_ascii_lowercase().contains("sync anchor expired")
}

pub fn registration_already_exists(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("already exists")
        || lower.contains("already added")
        || lower.contains("domain exists")
}

pub fn registration_wait_failed(finished: bool, helper_failed: bool) -> bool {
    !finished || helper_failed
}

/// Resolve a File Provider identifier to a drive path.
/// Unknown object IDs are missing items, never the drive root.
pub fn resolve_item_id(
    id: &str,
    lookup_object_path: impl Fn(&str) -> Option<String>,
) -> Result<String, &'static str> {
    if id.is_empty() {
        return Ok(String::new());
    }
    if let Some(rest) = id.strip_prefix("dir:").or_else(|| id.strip_prefix("path:")) {
        return Ok(rest.to_string());
    }
    lookup_object_path(id).ok_or("no such file or directory")
}

pub fn item_identifier(object_id: &str, path: &str, dir: bool) -> String {
    if !object_id.is_empty() {
        object_id.to_string()
    } else if dir {
        format!("dir:{path}")
    } else {
        format!("path:{path}")
    }
}

pub fn change_anchor(cursor: u64) -> String {
    format!("c{cursor}")
}

pub fn parse_change_anchor(anchor: &str) -> u64 {
    anchor
        .strip_prefix('c')
        .and_then(|rest| rest.parse().ok())
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterDecision {
    Registered,
    NeedsApproval,
}

/// Decode a File Provider write payload. Invalid base64 is an error; it must
/// never become an empty file.
pub fn decode_write_payload(data_b64: Option<&str>) -> Result<Vec<u8>, String> {
    match data_b64 {
        None => Ok(Vec::new()),
        Some(text) => {
            base64_decode(text).ok_or_else(|| "write payload could not be decoded".into())
        }
    }
}

pub fn provider_error_detail(detail: &str) -> String {
    let trimmed = detail.trim();
    if trimmed.is_empty() {
        "drive request failed".into()
    } else {
        trimmed.to_string()
    }
}

pub fn fail_reply(detail: &str) -> ProviderReply {
    ProviderReply {
        ok: false,
        error: Some(provider_error_detail(detail)),
    }
}

/// Trust a successful helper or pluginkit result. Unsigned builds and
/// extensions macOS has not approved still report `needs-approval`.
pub fn interpret_registration(
    helper_present: bool,
    helper_ok: Option<bool>,
    pluginkit_ok: bool,
    pluginkit_output: &str,
) -> RegisterDecision {
    if helper_present {
        return if helper_ok == Some(true) {
            RegisterDecision::Registered
        } else {
            RegisterDecision::NeedsApproval
        };
    }
    if pluginkit_ok && pluginkit_lists_provider(pluginkit_output) {
        RegisterDecision::Registered
    } else {
        RegisterDecision::NeedsApproval
    }
}

pub fn pluginkit_lists_provider(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.contains(FILE_PROVIDER_BUNDLE_ID) && !line.contains("(disabled)"))
}

pub fn registration_result(decision: RegisterDecision) -> Result<(), String> {
    match decision {
        RegisterDecision::Registered => Ok(()),
        RegisterDecision::NeedsApproval => Err(NEEDS_APPROVAL.into()),
    }
}

pub fn base64_encode(data: &[u8]) -> String {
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

pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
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
    let bytes: Vec<u8> = text
        .bytes()
        .filter(|b| *b != b'=' && !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        if chunk.len() == 1 {
            return None;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_success_registers_domain() {
        assert_eq!(
            interpret_registration(true, Some(true), false, ""),
            RegisterDecision::Registered
        );
        assert!(registration_result(RegisterDecision::Registered).is_ok());
    }

    #[test]
    fn helper_failure_needs_approval() {
        assert_eq!(
            interpret_registration(true, Some(false), true, FILE_PROVIDER_BUNDLE_ID),
            RegisterDecision::NeedsApproval
        );
        assert_eq!(
            registration_result(RegisterDecision::NeedsApproval).unwrap_err(),
            NEEDS_APPROVAL
        );
    }

    #[test]
    fn pluginkit_success_registers_when_helper_missing() {
        let output = format!("     {FILE_PROVIDER_BUNDLE_ID}(1.1.0)\n");
        assert_eq!(
            interpret_registration(false, None, true, &output),
            RegisterDecision::Registered
        );
    }

    #[test]
    fn pluginkit_success_without_plugin_needs_approval() {
        assert_eq!(
            interpret_registration(false, None, true, "     com.apple.something(1.0)\n"),
            RegisterDecision::NeedsApproval
        );
    }

    #[test]
    fn pluginkit_failure_needs_approval() {
        assert_eq!(
            interpret_registration(false, None, false, FILE_PROVIDER_BUNDLE_ID),
            RegisterDecision::NeedsApproval
        );
    }

    #[test]
    fn disabled_plugin_needs_approval() {
        let output = format!("     {FILE_PROVIDER_BUNDLE_ID}(1.1.0) (disabled)\n");
        assert_eq!(
            interpret_registration(false, None, true, &output),
            RegisterDecision::NeedsApproval
        );
    }

    #[test]
    fn write_decode_round_trip() {
        let encoded = base64_encode(b"hello drive");
        assert_eq!(
            decode_write_payload(Some(&encoded)).unwrap(),
            b"hello drive"
        );
    }

    #[test]
    fn write_decode_empty_payload_is_empty_file() {
        assert_eq!(decode_write_payload(None).unwrap(), b"");
        assert_eq!(decode_write_payload(Some("")).unwrap(), b"");
    }

    #[test]
    fn write_decode_failure_is_error_not_empty_file() {
        let err = decode_write_payload(Some("!!!!")).unwrap_err();
        assert!(err.contains("decoded"));
        assert!(decode_write_payload(Some("a")).is_err());
    }

    #[test]
    fn error_reply_preserves_real_detail() {
        let reply = fail_reply("no such file or directory");
        assert!(!reply.ok);
        assert_eq!(reply.error.as_deref(), Some("no such file or directory"));
        assert_ne!(reply.error.as_deref(), Some("unavailable"));
    }

    #[test]
    fn error_reply_never_collapses_blank_detail_to_unavailable() {
        let reply = fail_reply("   ");
        assert_eq!(reply.error.as_deref(), Some("drive request failed"));
    }

    #[test]
    fn failed_json_reply_is_not_treated_as_success() {
        assert!(!reply_ok(Some(false)));
        assert!(!reply_ok(None));
        assert!(reply_ok(Some(true)));
    }

    #[test]
    fn missing_stat_maps_to_no_such_item() {
        assert_eq!(
            map_provider_error("no such file or directory"),
            ProviderErrorKind::NoSuchItem
        );
        assert_eq!(
            map_provider_error("Sign in to turn on Tessera Drive."),
            ProviderErrorKind::NotAuthenticated
        );
        assert_eq!(
            map_provider_error("connection timed out"),
            ProviderErrorKind::ServerUnreachable
        );
    }

    #[test]
    fn domain_already_exists_is_success() {
        assert!(registration_already_exists("The domain already exists."));
        assert!(!registration_already_exists("permission denied"));
    }

    #[test]
    fn registration_timeout_is_failure() {
        assert!(registration_wait_failed(false, false));
        assert!(registration_wait_failed(true, true));
        assert!(!registration_wait_failed(true, false));
    }

    #[test]
    fn object_ids_are_stable_item_identifiers() {
        assert_eq!(item_identifier("abc", "docs/a.txt", false), "abc");
        assert_eq!(item_identifier("", "docs", true), "dir:docs");
        assert_eq!(parse_change_anchor(&change_anchor(7)), 7);
        assert_eq!(resolve_item_id("dir:docs", |_| None).unwrap(), "docs");
        assert_eq!(
            resolve_item_id("abc", |id| (id == "abc").then(|| "docs/a.txt".into())).unwrap(),
            "docs/a.txt"
        );
        assert_eq!(
            resolve_item_id("missing", |_| None).unwrap_err(),
            "no such file or directory"
        );
        assert_ne!(
            resolve_item_id("missing", |_| None).ok().as_deref(),
            Some("")
        );
    }

    #[test]
    fn short_socket_name_fits_unix_limit() {
        let path = format!(
            "/Users/a-reasonably-long-mac-username/Library/Group Containers/{APP_GROUP_ID}/{SOCKET_FILE_NAME}"
        );
        assert!(socket_path_fits(&path), "{path} is {} chars", path.len());
        assert!(!socket_path_fits(&"x".repeat(104)));
    }
}
