//! Portable Cloud Files helpers. Path stripping, dirty-close decisions,
//! fetch-data replies, and placeholder diffs compile on every OS.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchDataReply {
    pub complete: bool,
    pub success: bool,
    pub offset: i64,
    pub length: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceholderSpec {
    pub name: String,
    pub path: String,
    pub dir: bool,
    pub size: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameAction {
    Rename { from: String, to: String },
    Delete { path: String },
    Ignore,
}

/// Convert a Cloud Files callback path into a drive-relative path.
/// Handles DOS paths, `\\?\` / `\??\` prefixes, and NT volume paths.
pub fn relative_from_callback_path(normalized: &str, volume_dos: &str, mountpoint: &str) -> String {
    let path = normalize_callback_path(normalized, volume_dos);
    let mount = normalize_mountpoint(mountpoint);
    if path.is_empty() {
        return String::new();
    }
    if let Some(rel) = strip_prefix_ignore_case(&path, &mount) {
        return rel.trim_start_matches('/').to_string();
    }
    if let Some(mount_tail) = mount_without_drive(&mount) {
        if let Some(rel) = strip_after_ignore_case(&path, mount_tail) {
            return rel.trim_start_matches('/').to_string();
        }
    }
    path.trim_start_matches('/').to_string()
}

pub fn close_should_upload(
    is_directory: bool,
    deleted: bool,
    in_sync: Option<bool>,
    modified_data_size: Option<i64>,
    local_matches_store: Option<bool>,
) -> bool {
    if is_directory || deleted {
        return false;
    }
    if modified_data_size.unwrap_or(0) > 0 {
        return true;
    }
    if in_sync == Some(true) {
        return false;
    }
    if let Some(matches) = local_matches_store {
        return !matches;
    }
    in_sync == Some(false)
}

/// Fetch-data must always complete the CFAPI callback, including failures.
pub fn fetch_data_reply(
    opened: bool,
    read_ok: bool,
    offset: i64,
    bytes_read: usize,
) -> FetchDataReply {
    if opened && read_ok {
        FetchDataReply {
            complete: true,
            success: true,
            offset,
            length: bytes_read as i64,
        }
    } else {
        FetchDataReply {
            complete: true,
            success: false,
            offset,
            length: 0,
        }
    }
}

pub fn missing_placeholders(
    remote: &[PlaceholderSpec],
    existing_names: &[String],
) -> Vec<PlaceholderSpec> {
    remote
        .iter()
        .filter(|entry| {
            !existing_names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&entry.name))
        })
        .cloned()
        .collect()
}

pub fn rename_action(from_rel: &str, dest_rel: Option<&str>) -> RenameAction {
    if from_rel.is_empty() {
        return RenameAction::Ignore;
    }
    match dest_rel {
        Some(dest) if !dest.is_empty() && dest != from_rel => RenameAction::Rename {
            from: from_rel.to_string(),
            to: dest.to_string(),
        },
        Some(_) => RenameAction::Ignore,
        None => RenameAction::Delete {
            path: from_rel.to_string(),
        },
    }
}

fn normalize_callback_path(normalized: &str, volume_dos: &str) -> String {
    let mut path = normalized.replace('\\', "/");
    for prefix in ["//?/", "/??/", "//./"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            path = rest.to_string();
            break;
        }
    }
    if path.starts_with("/Device/") || path.starts_with("Device/") {
        path = path.trim_start_matches('/').to_string();
        if let Some((_, rest)) = path.split_once('/') {
            path = format!("/{rest}");
        }
    }
    let volume = volume_dos.trim().trim_end_matches(['\\', '/']);
    if !volume.is_empty() && !has_drive_letter(&path) {
        let joined = format!(
            "{}/{}",
            volume.replace('\\', "/").trim_end_matches('/'),
            path.trim_start_matches('/')
        );
        path = joined;
    }
    collapse_slashes(&path)
}

fn normalize_mountpoint(mountpoint: &str) -> String {
    let mut mount = mountpoint.replace('\\', "/");
    for prefix in ["//?/", "/??/", "//./"] {
        if let Some(rest) = mount.strip_prefix(prefix) {
            mount = rest.to_string();
            break;
        }
    }
    collapse_slashes(mount.trim_end_matches('/'))
}

fn collapse_slashes(path: &str) -> String {
    let mut out = String::new();
    let mut prev_slash = false;
    for ch in path.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            prev_slash = false;
            out.push(ch);
        }
    }
    out
}

fn has_drive_letter(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()
}

fn mount_without_drive(mount: &str) -> Option<&str> {
    if has_drive_letter(mount) {
        Some(mount[2..].trim_start_matches('/'))
    } else {
        Some(mount.trim_start_matches('/'))
    }
}

fn strip_prefix_ignore_case<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if path.len() < prefix.len() {
        return None;
    }
    if path[..prefix.len()].eq_ignore_ascii_case(prefix) {
        let rest = &path[prefix.len()..];
        if rest.is_empty() || rest.starts_with('/') {
            return Some(rest);
        }
    }
    None
}

fn strip_after_ignore_case<'a>(path: &'a str, needle: &str) -> Option<&'a str> {
    if needle.is_empty() {
        return None;
    }
    let lower_path = path.to_ascii_lowercase();
    let lower_needle = needle.to_ascii_lowercase();
    let idx = lower_path.find(&lower_needle)?;
    let end = idx + needle.len();
    let rest = &path[end..];
    if rest.is_empty() || rest.starts_with('/') {
        Some(rest)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_dos_mount_prefix() {
        let rel = relative_from_callback_path(
            r"C:\Users\Tessera\Tessera\docs\a.txt",
            "C:",
            r"C:\Users\Tessera\Tessera",
        );
        assert_eq!(rel, "docs/a.txt");
    }

    #[test]
    fn strips_nt_and_extended_prefixes() {
        let mount = r"C:\Users\Tessera\Tessera";
        assert_eq!(
            relative_from_callback_path(r"\??\C:\Users\Tessera\Tessera\notes.txt", "C:", mount),
            "notes.txt"
        );
        assert_eq!(
            relative_from_callback_path(r"\\?\C:\Users\Tessera\Tessera\notes.txt", "C:", mount),
            "notes.txt"
        );
    }

    #[test]
    fn joins_volume_dos_name_with_normalized_nt_path() {
        let rel = relative_from_callback_path(
            r"\Users\Tessera\Tessera\photos\cat.jpg",
            "C:",
            r"C:\Users\Tessera\Tessera",
        );
        assert_eq!(rel, "photos/cat.jpg");
    }

    #[test]
    fn strips_device_volume_paths() {
        let rel = relative_from_callback_path(
            r"\Device\HarddiskVolume3\Users\Tessera\Tessera\readme.md",
            "C:",
            r"C:\Users\Tessera\Tessera",
        );
        assert_eq!(rel, "readme.md");
    }

    #[test]
    fn mount_root_is_empty_relative_path() {
        let rel = relative_from_callback_path(
            r"C:\Users\Tessera\Tessera",
            "C:",
            r"C:\Users\Tessera\Tessera",
        );
        assert_eq!(rel, "");
    }

    #[test]
    fn path_match_is_case_insensitive() {
        let rel = relative_from_callback_path(
            r"c:\users\tessera\tessera\Docs\A.txt",
            "C:",
            r"C:\Users\Tessera\Tessera",
        );
        assert_eq!(rel, "Docs/A.txt");
    }

    #[test]
    fn read_only_close_does_not_upload() {
        assert!(!close_should_upload(
            false,
            false,
            Some(true),
            Some(0),
            Some(true)
        ));
        assert!(!close_should_upload(
            true,
            false,
            Some(false),
            Some(12),
            Some(false)
        ));
        assert!(!close_should_upload(
            false,
            true,
            Some(false),
            Some(12),
            Some(false)
        ));
    }

    #[test]
    fn dirty_close_uploads() {
        assert!(close_should_upload(
            false,
            false,
            Some(false),
            Some(0),
            Some(false)
        ));
        assert!(close_should_upload(
            false,
            false,
            Some(true),
            Some(8),
            Some(true)
        ));
        assert!(close_should_upload(false, false, None, None, Some(false)));
    }

    #[test]
    fn fetch_data_always_completes_on_open_or_read_failure() {
        let open_fail = fetch_data_reply(false, false, 10, 0);
        assert!(open_fail.complete);
        assert!(!open_fail.success);
        assert_eq!(open_fail.length, 0);

        let read_fail = fetch_data_reply(true, false, 4, 0);
        assert!(read_fail.complete);
        assert!(!read_fail.success);

        let ok = fetch_data_reply(true, true, 4, 16);
        assert!(ok.complete);
        assert!(ok.success);
        assert_eq!(ok.offset, 4);
        assert_eq!(ok.length, 16);
    }

    #[test]
    fn placeholder_refresh_adds_only_missing_remote_files() {
        let remote = vec![
            PlaceholderSpec {
                name: "old.txt".into(),
                path: "old.txt".into(),
                dir: false,
                size: 3,
            },
            PlaceholderSpec {
                name: "new.txt".into(),
                path: "new.txt".into(),
                dir: false,
                size: 4,
            },
        ];
        let missing = missing_placeholders(&remote, &["old.txt".into()]);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].name, "new.txt");
    }

    #[test]
    fn rename_inside_drive_and_move_out_are_handled() {
        assert_eq!(
            rename_action("docs/a.txt", Some("docs/b.txt")),
            RenameAction::Rename {
                from: "docs/a.txt".into(),
                to: "docs/b.txt".into()
            }
        );
        assert_eq!(
            rename_action("docs/a.txt", None),
            RenameAction::Delete {
                path: "docs/a.txt".into()
            }
        );
        assert_eq!(rename_action("", Some("x")), RenameAction::Ignore);
    }
}
