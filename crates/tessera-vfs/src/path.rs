//! Path rules for the mounted drive. Reserved Tessera namespaces stay hidden.

use std::collections::HashMap;

use unicode_normalization::UnicodeNormalization;

pub const FOLDERS_PREFIX: &str = ".tessera-folders/v1";
pub const TRASH_PREFIX: &str = ".tessera-trash";

pub fn nfc(p: &str) -> String {
    p.nfc().collect()
}

/// Slash-separated relative path. The drive root is `""`.
pub fn clean_path(p: &str) -> Result<String, crate::error::VfsError> {
    let p = nfc(&p.replace('\\', "/"));
    let mut depth = 0i32;
    let mut parts = Vec::new();
    for part in p.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            depth -= 1;
            if depth < 0 {
                return Err(crate::error::VfsError::Invalid);
            }
            parts.pop();
            continue;
        }
        depth += 1;
        parts.push(part);
    }
    Ok(parts.join("/"))
}

pub fn join_path(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

pub fn parent_path(p: &str) -> &str {
    match p.rfind('/') {
        Some(i) => &p[..i],
        None => "",
    }
}

pub fn base_name(p: &str) -> &str {
    match p.rfind('/') {
        Some(i) => &p[i + 1..],
        None => p,
    }
}

pub fn is_reserved(p: &str) -> bool {
    let Ok(p) = clean_path(p) else {
        return false;
    };
    if p.is_empty() {
        return false;
    }
    p.split('/').any(|part| part.starts_with(".tessera-"))
}

/// OS metadata Finder and Explorer write. Kept locally and never uploaded.
pub fn is_junk(p: &str) -> bool {
    let name = {
        let base = base_name(p);
        if base.is_empty() {
            p
        } else {
            base
        }
    };
    matches!(
        name,
        ".DS_Store" | "Thumbs.db" | "desktop.ini" | ".localized"
    ) || name.starts_with("._")
        || name.starts_with("~$")
        || name.starts_with(".~lock.")
        || name.to_ascii_lowercase().ends_with(".tmp")
}

pub fn folder_placeholder(dir: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() {
        FOLDERS_PREFIX.to_string()
    } else {
        format!("{FOLDERS_PREFIX}/{dir}")
    }
}

pub fn dir_from_placeholder(p: &str) -> Option<String> {
    let p = p.trim_matches('/');
    if p == FOLDERS_PREFIX {
        return Some(String::new());
    }
    p.strip_prefix(&format!("{FOLDERS_PREFIX}/"))
        .map(|rest| rest.to_string())
}

pub fn trash_path(sha: &str, orig: &str) -> String {
    let short = if sha.len() > 8 { &sha[..8] } else { sha };
    let short = if short.is_empty() { "unknown" } else { short };
    format!("{TRASH_PREFIX}/{short}/{orig}")
}

pub fn sanitize_device(s: &str) -> String {
    let s = nfc(s.trim());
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
    let mut out = out
        .trim_matches(|c| c == ' ' || c == '.' || c == '-')
        .to_string();
    if out.is_empty() {
        return "device".into();
    }
    if out.len() > 40 {
        out.truncate(40);
        out = out
            .trim_matches(|c| c == ' ' || c == '.' || c == '-')
            .to_string();
    }
    if out.is_empty() {
        "device".into()
    } else {
        out
    }
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// `name (conflict <device> <YYYY-MM-DD>).ext`
pub fn conflict_name(name: &str, device: &str, day: &str, n: u32) -> String {
    let device = sanitize_device(device);
    let (stem, ext) = split_ext(name);
    if n <= 1 {
        format!("{stem} (conflict {device} {day}){ext}")
    } else {
        format!("{stem} (conflict {device} {day} {n}){ext}")
    }
}

pub fn valid_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.chars().count() > 255 {
        return false;
    }
    !name.contains('/') && !name.contains('\\')
}

/// Windows and macOS treat names that differ only by case as the same file.
pub fn case_insensitive_drive() -> bool {
    cfg!(windows) || cfg!(target_os = "macos")
}

pub fn case_fold_key(path: &str) -> String {
    nfc(path).to_lowercase()
}

/// When two remote paths differ only by case, keep the first and give the
/// other a conflict name so a case-insensitive disk never silently overwrites.
pub fn disambiguate_case_collisions(paths: &[String]) -> Vec<(String, String)> {
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut used: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for path in paths {
        let key = case_fold_key(path);
        if let Some(kept) = seen.get(&key) {
            if kept != path {
                let parent = parent_path(path);
                let name = base_name(path);
                let mut n = 1u32;
                let renamed = loop {
                    let candidate = join_path(parent, &conflict_name(name, "drive", "case", n));
                    let candidate_key = case_fold_key(&candidate);
                    if !used.contains_key(&candidate_key) {
                        break candidate;
                    }
                    n = n.saturating_add(1);
                };
                used.insert(case_fold_key(&renamed), renamed.clone());
                out.push((path.clone(), renamed));
                continue;
            }
        } else {
            seen.insert(key, path.clone());
        }
        used.insert(case_fold_key(path), path.clone());
        out.push((path.clone(), path.clone()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_reserved_and_names_conflicts() {
        assert!(is_reserved(".tessera-trash/abcd1234/a.txt"));
        assert!(is_reserved("docs/.tessera-thumbs/x"));
        assert!(!is_reserved("docs/a.txt"));
        assert!(is_junk(".DS_Store"));
        assert!(is_junk("folder/._Icon"));
        assert!(is_junk("Thumbs.db"));
        assert!(is_junk("desktop.ini"));
        assert!(is_junk("~$report.docx"));
        assert!(is_junk("docs/.~lock.notes.odt#"));
        assert!(is_junk("sheet.tmp"));
        assert!(!is_junk("report.docx"));
        assert_eq!(
            conflict_name("report.pdf", "Mac Book", "2026-12-21", 1),
            "report (conflict Mac-Book 2026-12-21).pdf"
        );
        assert_eq!(
            dir_from_placeholder(".tessera-folders/v1/photos/vacation").as_deref(),
            Some("photos/vacation")
        );
        assert_eq!(clean_path("a/../b").unwrap(), "b");
        assert!(clean_path("../x").is_err());
    }

    #[test]
    fn case_only_remote_names_get_a_conflict_copy() {
        let mapped = disambiguate_case_collisions(&[
            "Readme.txt".into(),
            "README.txt".into(),
            "notes.txt".into(),
        ]);
        assert_eq!(mapped[0], ("Readme.txt".into(), "Readme.txt".into()));
        assert_eq!(mapped[1].0, "README.txt");
        assert_ne!(mapped[1].1, "README.txt");
        assert!(mapped[1].1.to_lowercase().contains("conflict"));
        assert_eq!(mapped[2], ("notes.txt".into(), "notes.txt".into()));
    }

    #[test]
    fn case_collisions_increment_until_the_name_is_unique() {
        let mapped = disambiguate_case_collisions(&[
            "Readme.txt".into(),
            "README.txt".into(),
            "readme.txt".into(),
        ]);
        let names: Vec<&str> = mapped.iter().map(|(_, to)| to.as_str()).collect();
        let unique: std::collections::HashSet<_> = names.iter().copied().collect();
        assert_eq!(unique.len(), 3, "got {names:?}");
        assert_eq!(mapped[0].1, "Readme.txt");
        assert_ne!(mapped[1].1, mapped[2].1);
    }
}
