//! Remote path rules shared with the Tessera CLI.
//!
//! The CLI reserves `.tessera-trash` and `.tessera-versions`. This app adds
//! `.tessera-thumbs` for thumbnails. The CLI does not know that prefix, so
//! `tessera list` still shows those objects. See `cli_list_would_show`.

/// Soft-deleted objects. Same prefix as `tessera-cli` `TrashPrefix`.
pub const TRASH_PREFIX: &str = ".tessera-trash";

/// Earlier copies kept beside a file by older folder-sync clients.
/// Same prefix as `tessera-cli` `VersionsPrefix`.
pub const VERSIONS_PREFIX: &str = ".tessera-versions";

/// Thumbnail objects. Hidden by this app. Not reserved by the CLI.
pub const THUMB_PREFIX: &str = ".tessera-thumbs";

/// Empty folders. Tessera stores files, not directories, so an empty folder is
/// a zero-byte object under this prefix. The desktop hides it and shows the
/// folder it names. The CLI `list` command shows the object, because it only
/// hides `.tessera-trash` and `.tessera-versions`.
pub const FOLDER_PREFIX: &str = ".tessera-folders";

/// Layout under [`THUMB_PREFIX`]. Bump the version segment if the jpeg
/// encoding changes so old thumbnails are left in place rather than misread.
pub const THUMB_LAYOUT: &str = "v1";

/// One erasure-coded data slab: 10 data shards × 4 MiB. Matches the CLI.
pub const SLAB_BYTES: u64 = 40 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("empty path")]
    Empty,
    #[error("absolute path not allowed: {0}")]
    Absolute(String),
    #[error("path escapes its root: {0}")]
    Escape(String),
    #[error("\"{0}\" is inside a reserved Tessera folder")]
    Reserved(String),
}

/// Slash-separated path, no leading slash, no `..`.
pub fn normalize_rel(input: &str) -> Result<String, PathError> {
    let p = input.replace('\\', "/");
    let p = p.trim().trim_matches('/');
    if p.is_empty() || p == "." {
        return Err(PathError::Empty);
    }
    if input.starts_with('/') || input.starts_with('\\') {
        return Err(PathError::Absolute(input.to_string()));
    }
    let mut out = Vec::new();
    for part in p.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(PathError::Escape(input.to_string()));
        }
        out.push(part);
    }
    if out.is_empty() {
        return Err(PathError::Empty);
    }
    Ok(out.join("/"))
}

pub fn is_namespace(path: &str, namespace: &str) -> bool {
    let p = path.trim_matches('/');
    p == namespace
        || p.starts_with(&format!("{namespace}/"))
        || p.contains(&format!("/{namespace}/"))
}

/// Thumbnail saves run in the transfer queue but are not a row, a count, or a notice.
pub fn quiet_transfer(path: &str) -> bool {
    is_namespace(path, THUMB_PREFIX)
}

pub fn is_reserved(path: &str) -> bool {
    is_namespace(path, TRASH_PREFIX)
        || is_namespace(path, VERSIONS_PREFIX)
        || is_namespace(path, THUMB_PREFIX)
        || is_namespace(path, FOLDER_PREFIX)
}

/// Paths the desktop file browser shows.
pub fn desktop_visible(path: &str) -> bool {
    !is_reserved(path)
}

/// Paths `tessera list` shows. Trash and versions are hidden. Thumbnails are not,
/// because the CLI's `isInternalPath` only names those two namespaces.
pub fn cli_list_would_show(path: &str) -> bool {
    !is_namespace(path, TRASH_PREFIX) && !is_namespace(path, VERSIONS_PREFIX)
}

pub fn reject_upload_path(path: &str) -> Result<String, PathError> {
    let path = normalize_rel(path)?;
    if is_reserved(&path) {
        return Err(PathError::Reserved(path));
    }
    Ok(path)
}

pub fn thumb_remote_path(sha256: &str) -> String {
    format!("{THUMB_PREFIX}/{THUMB_LAYOUT}/{sha256}.jpg")
}

/// Remote path of the hidden object that stands for an empty folder.
pub fn folder_marker_remote(logical: &str) -> String {
    format!("{FOLDER_PREFIX}/{THUMB_LAYOUT}/{logical}")
}

/// Folder path stored in [`folder_marker_remote`].
pub fn logical_from_folder_marker(remote: &str) -> Option<String> {
    let p = remote.trim_matches('/');
    let prefix = format!("{FOLDER_PREFIX}/{THUMB_LAYOUT}/");
    let rest = p.strip_prefix(&prefix)?;
    if rest.is_empty() || rest.contains("//") {
        return None;
    }
    Some(rest.to_string())
}

pub fn trash_remote_path(sha256: &str, original: &str) -> String {
    let short = short_hash(sha256);
    format!("{TRASH_PREFIX}/{short}/{original}")
}

pub fn short_hash(sha256: &str) -> &str {
    let s = sha256.trim();
    if s.len() > 8 {
        &s[..8]
    } else {
        s
    }
}

/// Original path stored under `.tessera-trash/<8 hex>/<original>`.
pub fn logical_from_trash(remote: &str) -> Option<String> {
    let p = remote.trim_matches('/');
    let rest = p.strip_prefix(&format!("{TRASH_PREFIX}/")).or_else(|| {
        p.find(&format!("/{TRASH_PREFIX}/"))
            .map(|i| &p[i + 1 + TRASH_PREFIX.len() + 1..])
    })?;
    let mut parts = rest.splitn(2, '/');
    let tag = parts.next()?;
    let original = parts.next()?;
    if tag.len() != 8 || original.is_empty() {
        return None;
    }
    Some(original.to_string())
}

/// User path for `<dir>/.tessera-versions/<file>/<stamp>`.
pub fn logical_from_version(remote: &str) -> Option<String> {
    let p = remote.trim_matches('/');
    let marker = format!("/{VERSIONS_PREFIX}/");
    if let Some(i) = p.find(&marker) {
        let dir = &p[..i];
        let rest = &p[i + marker.len()..];
        let file = rest.split('/').next().unwrap_or("");
        if file.is_empty() {
            return None;
        }
        if dir.is_empty() {
            return Some(file.to_string());
        }
        return Some(format!("{dir}/{file}"));
    }
    let prefix = format!("{VERSIONS_PREFIX}/");
    if let Some(rest) = p.strip_prefix(&prefix) {
        let file = rest.split('/').next().unwrap_or("");
        if file.is_empty() {
            return None;
        }
        return Some(file.to_string());
    }
    None
}

pub fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[..i],
        None => "",
    }
}

pub fn base_name(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_prefix_is_hidden_here_and_visible_to_cli_list() {
        let path = thumb_remote_path("abcdef0123456789");
        assert!(path.starts_with(".tessera-thumbs/v1/"));
        assert!(!desktop_visible(&path));
        assert!(quiet_transfer(&path));
        assert!(!quiet_transfer("holiday/clip.mp4"));
        assert!(cli_list_would_show(&path));
        assert!(!cli_list_would_show(".tessera-trash/abcd1234/a.txt"));
        assert!(!cli_list_would_show("docs/.tessera-versions/a.txt/stamp"));
        assert!(desktop_visible("photos/a.jpg"));
        assert!(cli_list_would_show("photos/a.jpg"));
        let folder = folder_marker_remote("photos/vacation");
        assert_eq!(
            logical_from_folder_marker(&folder).as_deref(),
            Some("photos/vacation")
        );
        assert!(!desktop_visible(&folder));
        assert!(cli_list_would_show(&folder));
        assert!(reject_upload_path(&folder).is_err());
    }

    #[test]
    fn normalize_rejects_escape_and_reserved() {
        assert_eq!(normalize_rel("a\\b").unwrap(), "a/b");
        assert!(normalize_rel("../x").is_err());
        assert!(normalize_rel("/abs").is_err());
        assert!(reject_upload_path(".tessera-thumbs/v1/a.jpg").is_err());
        assert!(reject_upload_path("notes/.tessera-trash/a").is_err());
        assert_eq!(reject_upload_path("notes/a.txt").unwrap(), "notes/a.txt");
    }

    #[test]
    fn trash_and_version_logical_paths() {
        assert_eq!(
            logical_from_trash(".tessera-trash/abcd1234/notes/a.txt").as_deref(),
            Some("notes/a.txt")
        );
        assert_eq!(
            logical_from_version("docs/.tessera-versions/a.txt/20260101-deadbeef").as_deref(),
            Some("docs/a.txt")
        );
        assert_eq!(
            trash_remote_path("abcdef0123456789", "notes/a.txt"),
            ".tessera-trash/abcdef01/notes/a.txt"
        );
    }
}
