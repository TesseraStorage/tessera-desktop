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
    pub object_id: String,
    pub sha256: String,
}

pub fn placeholder_identity(spec: &PlaceholderSpec) -> String {
    if spec.object_id.is_empty() {
        spec.path.clone()
    } else if spec.sha256.is_empty() {
        spec.object_id.clone()
    } else {
        format!("{}:{}", spec.object_id, spec.sha256)
    }
}

pub fn identity_is_stale(local_identity: Option<&str>, spec: &PlaceholderSpec) -> bool {
    let Some(local) = local_identity.filter(|value| !value.is_empty()) else {
        return false;
    };
    if local == spec.path {
        return false;
    }
    local != placeholder_identity(spec)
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
    // A regular file dropped into Drive, or saved by Word/Excel with
    // save-and-replace, is not a placeholder. Those files must upload.
    if in_sync.is_none() && modified_data_size.is_none() {
        return true;
    }
    if modified_data_size.unwrap_or(0) > 0 {
        return true;
    }
    if in_sync == Some(false) {
        return true;
    }
    if in_sync == Some(true) {
        return local_matches_store == Some(false);
    }
    if let Some(matches) = local_matches_store {
        return !matches;
    }
    true
}

/// Decide whether a close needs a full local/remote byte compare.
/// Size, dirty placeholder state, and stored hash are enough in the common case.
pub fn close_needs_byte_compare(
    is_placeholder: bool,
    in_sync: Option<bool>,
    modified_data_size: Option<i64>,
    local_size: Option<i64>,
    remote_size: Option<i64>,
) -> bool {
    if !is_placeholder {
        return false;
    }
    if modified_data_size.unwrap_or(0) > 0 || in_sync == Some(false) {
        return false;
    }
    match (local_size, remote_size) {
        (Some(local), Some(remote)) if local != remote => false,
        (Some(_), Some(_)) => in_sync != Some(true),
        _ => true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteReconcile {
    Create,
    Update,
    DeleteClean,
    KeepDirtyConflict,
    Leave,
}

/// Compare one local name with the remote listing.
pub fn reconcile_local_entry(
    local_name: &str,
    remote_names: &[String],
    is_placeholder: bool,
    in_sync: Option<bool>,
    local_size: Option<i64>,
    remote_size: Option<i64>,
) -> RemoteReconcile {
    let remote = remote_names
        .iter()
        .find(|name| name.eq_ignore_ascii_case(local_name));
    match remote {
        None if is_placeholder && in_sync != Some(false) => RemoteReconcile::DeleteClean,
        None if is_placeholder => RemoteReconcile::KeepDirtyConflict,
        None => RemoteReconcile::Leave,
        Some(_) if !is_placeholder => RemoteReconcile::Leave,
        Some(_) if local_size != remote_size => RemoteReconcile::Update,
        Some(_) => RemoteReconcile::Leave,
    }
}

/// Same-size remote replacements still need a refresh when the stored
/// object identity or content hash changed.
pub fn remote_content_changed(
    local_size: Option<i64>,
    remote_size: Option<i64>,
    local_id: Option<&str>,
    remote_id: Option<&str>,
    local_sha: Option<&str>,
    remote_sha: Option<&str>,
) -> bool {
    if local_size != remote_size {
        return true;
    }
    match (local_id, remote_id) {
        (Some(local), Some(remote))
            if !local.is_empty() && !remote.is_empty() && local != remote =>
        {
            return true;
        }
        _ => {}
    }
    matches!(
        (local_sha, remote_sha),
        (Some(local), Some(remote)) if !local.is_empty() && !remote.is_empty() && local != remote
    )
}

#[allow(clippy::too_many_arguments)]
pub fn reconcile_local_entry_with_identity(
    local_name: &str,
    remote_names: &[String],
    is_placeholder: bool,
    in_sync: Option<bool>,
    local_size: Option<i64>,
    remote_size: Option<i64>,
    local_id: Option<&str>,
    remote_id: Option<&str>,
    local_sha: Option<&str>,
    remote_sha: Option<&str>,
) -> RemoteReconcile {
    let base = reconcile_local_entry(
        local_name,
        remote_names,
        is_placeholder,
        in_sync,
        local_size,
        remote_size,
    );
    if base == RemoteReconcile::Leave
        && is_placeholder
        && remote_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(local_name))
        && remote_content_changed(
            local_size,
            remote_size,
            local_id,
            remote_id,
            local_sha,
            remote_sha,
        )
    {
        RemoteReconcile::Update
    } else {
        base
    }
}

pub fn folder_delete_is_safe(descendant_dirty: &[bool]) -> bool {
    descendant_dirty.iter().all(|dirty| !*dirty)
}

pub fn local_write_still_settling(mtime_age_ms: u64, exclusively_locked: bool) -> bool {
    exclusively_locked || mtime_age_ms < 2_000
}

pub fn case_collision_names(names: &[String]) -> Vec<(String, String)> {
    let mut seen: Vec<String> = Vec::new();
    let mut collisions = Vec::new();
    for name in names {
        if let Some(kept) = seen
            .iter()
            .find(|other| other.eq_ignore_ascii_case(name) && *other != name)
        {
            collisions.push((kept.clone(), name.clone()));
        } else {
            seen.push(name.clone());
        }
    }
    collisions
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
        assert!(close_should_upload(false, false, None, None, None));
    }

    #[test]
    fn new_non_placeholder_files_upload_on_close() {
        assert!(close_should_upload(false, false, None, None, None));
        assert!(!close_should_upload(true, false, None, None, None));
    }

    #[test]
    fn close_skips_full_compare_when_placeholder_is_clean() {
        assert!(!close_needs_byte_compare(
            true,
            Some(true),
            Some(0),
            Some(12),
            Some(12)
        ));
        assert!(!close_needs_byte_compare(
            true,
            Some(false),
            Some(4),
            Some(16),
            Some(12)
        ));
        assert!(!close_needs_byte_compare(false, None, None, Some(8), None));
    }

    #[test]
    fn remote_delete_removes_clean_placeholders_and_keeps_dirty_ones() {
        assert_eq!(
            reconcile_local_entry("gone.txt", &[], true, Some(true), Some(3), None),
            RemoteReconcile::DeleteClean
        );
        assert_eq!(
            reconcile_local_entry("edit.txt", &[], true, Some(false), Some(3), None),
            RemoteReconcile::KeepDirtyConflict
        );
        assert_eq!(
            reconcile_local_entry("new.txt", &[], false, None, Some(3), None),
            RemoteReconcile::Leave
        );
        assert_eq!(
            reconcile_local_entry(
                "doc.txt",
                &["doc.txt".into()],
                true,
                Some(true),
                Some(3),
                Some(9)
            ),
            RemoteReconcile::Update
        );
        assert_eq!(
            reconcile_local_entry_with_identity(
                "doc.txt",
                &["doc.txt".into()],
                true,
                Some(true),
                Some(3),
                Some(3),
                Some("old-id"),
                Some("new-id"),
                Some("aaa"),
                Some("bbb"),
            ),
            RemoteReconcile::Update
        );
        assert!(!folder_delete_is_safe(&[false, true]));
        assert!(folder_delete_is_safe(&[false, false]));
        assert!(local_write_still_settling(500, false));
        assert!(local_write_still_settling(5_000, true));
        assert!(!local_write_still_settling(5_000, false));
    }

    #[test]
    fn case_only_names_are_reported_as_collisions() {
        let hits =
            case_collision_names(&["Readme.txt".into(), "README.txt".into(), "a.txt".into()]);
        assert_eq!(hits, vec![("Readme.txt".into(), "README.txt".into())]);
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
                object_id: "old".into(),
                sha256: "aaa".into(),
            },
            PlaceholderSpec {
                name: "new.txt".into(),
                path: "new.txt".into(),
                dir: false,
                size: 4,
                object_id: "new".into(),
                sha256: "bbb".into(),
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
