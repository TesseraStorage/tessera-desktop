//! Path hygiene shared with the Tessera CLI folder-sync engine.

use unicode_normalization::UnicodeNormalization;

pub const LOCAL_TRASH_DIR: &str = ".tessera-trash-local";

pub fn nfc_path(p: &str) -> String {
    p.nfc().collect()
}

pub fn case_insensitive_fs() -> bool {
    cfg!(windows) || cfg!(target_os = "macos")
}

/// Remote object paths always use `/`, even if a client stored `\`.
pub fn remote_slash(p: &str) -> String {
    nfc_path(&p.replace('\\', "/"))
}

fn local_slash(p: &str) -> String {
    if cfg!(windows) {
        p.replace('\\', "/")
    } else {
        p.to_string()
    }
}

/// Identity used when matching local and remote paths.
pub fn path_key(p: &str) -> String {
    let p = nfc_path(&local_slash(p));
    if case_insensitive_fs() {
        p.to_lowercase()
    } else {
        p
    }
}

pub fn slash_rel(rel: &str) -> String {
    let cleaned = local_slash(rel);
    let mut parts = Vec::new();
    for part in cleaned.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        parts.push(part);
    }
    nfc_path(&parts.join("/"))
}

pub fn is_reserved_sync_name(name: &str) -> bool {
    nfc_path(name).starts_with(".tessera-")
}

pub fn is_reserved_sync_path(rel: &str) -> bool {
    let rel = nfc_path(&local_slash(rel));
    let rel = rel.trim_matches('/');
    if rel.is_empty() {
        return false;
    }
    rel.split('/').any(is_reserved_sync_name)
}

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn unsafe_path_reason(rel: &str) -> Option<&'static str> {
    let rel = nfc_path(&local_slash(rel));
    if rel.is_empty() {
        return Some("empty path");
    }
    if rel.chars().count() > 1024 || rel.len() > 4096 {
        return Some("path is too long");
    }
    for part in rel.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Some("path contains an empty or relative component");
        }
        if let Some(reason) = unsafe_name_reason(part) {
            return Some(reason);
        }
    }
    None
}

fn unsafe_name_reason(name: &str) -> Option<&'static str> {
    if name.chars().any(|c| "<>:\"|?*".contains(c)) {
        return Some("name contains characters that are not allowed on Windows");
    }
    if name.chars().any(|r| (r as u32) < 32 || r as u32 == 127) {
        return Some("name contains a control character");
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Some("name ends with a space or a dot");
    }
    let base = name.split('.').next().unwrap_or(name);
    if WINDOWS_RESERVED.iter().any(|r| r.eq_ignore_ascii_case(base)) {
        return Some("name is reserved on Windows");
    }
    None
}

pub fn sanitize_file_token(s: &str) -> String {
    let s = nfc_path(s.trim());
    if s.is_empty() {
        return "device".into();
    }
    let mut out = String::new();
    for r in s.chars() {
        if (r as u32) < 32 || r as u32 == 127 || "<>:\"/\\|?*".contains(r) || r.is_whitespace() {
            out.push('-');
        } else {
            out.push(r);
        }
    }
    let mut out = out.trim_matches(|c| c == ' ' || c == '.' || c == '-').to_string();
    if out.is_empty() {
        return "device".into();
    }
    if WINDOWS_RESERVED
        .iter()
        .any(|r| r.eq_ignore_ascii_case(&out))
    {
        out.push_str("-device");
    }
    if out.len() > 40 {
        out.truncate(40);
        out = out.trim_matches(|c| c == ' ' || c == '.' || c == '-').to_string();
    }
    if out.is_empty() {
        "device".into()
    } else {
        out
    }
}

pub fn conflict_name(path: &str, machine: &str, at: chrono::DateTime<chrono::Utc>) -> String {
    let machine = sanitize_file_token(machine);
    let stamp = at.format("%Y-%m-%d");
    let (base, ext) = split_ext(path);
    format!("{base} (conflict {machine} {stamp}){ext}")
}

pub fn split_ext(path: &str) -> (&str, &str) {
    match path.rfind('.') {
        Some(i) if i > path.rfind('/').map(|s| s + 1).unwrap_or(0) => (&path[..i], &path[i..]),
        _ => (path, ""),
    }
}

pub const CONFLICT_MARKER: &str = " (conflict ";
pub const CONFLICT_MARKER_LEGACY: &str = " (conflicted copy, ";

pub fn is_conflict_copy(p: &str) -> Option<String> {
    for marker in [CONFLICT_MARKER, CONFLICT_MARKER_LEGACY] {
        if let Some(i) = p.find(marker) {
            if i == 0 {
                continue;
            }
            let rest = &p[i + marker.len()..];
            if rest.rfind(')').is_none() {
                continue;
            }
            let ext = split_ext(p).1;
            return Some(format!("{}{ext}", &p[..i]));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfc_and_conflict_names() {
        let nfd = "cafe\u{0301}.txt";
        assert_eq!(nfc_path(nfd), "café.txt");
        let name = conflict_name("shared.txt", "testhost", chrono::DateTime::parse_from_rfc3339("2026-12-21T12:00:00Z").unwrap().with_timezone(&chrono::Utc));
        assert_eq!(name, "shared (conflict testhost 2026-12-21).txt");
        assert_eq!(
            is_conflict_copy(&name).as_deref(),
            Some("shared.txt")
        );
        assert!(is_reserved_sync_path(".tessera-thumbs/cache.bin"));
        assert!(unsafe_path_reason("CON.txt").is_some());
    }

    #[test]
    fn backslash_stays_in_unix_names_and_splits_windows_paths() {
        if cfg!(windows) {
            assert_eq!(slash_rel("Incorporation Docs\\notes.txt"), "Incorporation Docs/notes.txt");
        } else {
            assert_eq!(slash_rel("notes\\draft.txt"), "notes\\draft.txt");
            assert_eq!(path_key("notes\\draft.txt"), "notes\\draft.txt");
        }
        assert_eq!(remote_slash("Incorporation Docs\\notes.txt"), "Incorporation Docs/notes.txt");
    }
}
