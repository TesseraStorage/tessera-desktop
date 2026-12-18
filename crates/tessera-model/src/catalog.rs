//! What the browser, trash, and version list show.
//!
//! Several objects may share one logical path. The newest is the current file.
//! Older ones are earlier versions. That is the CLI rule, and it is what a
//! later sync loop will compare against `local_path`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::media::{self, MediaKind};
use crate::paths::{self, base_name, desktop_visible, logical_from_trash, logical_from_version};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    File,
    Version,
    Trash,
    Thumb,
    /// Hidden placeholder that makes an empty folder visible in the browser.
    Folder,
}

impl ObjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Version => "version",
            Self::Trash => "trash",
            Self::Thumb => "thumb",
            Self::Folder => "folder",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "file" => Self::File,
            "version" => Self::Version,
            "trash" => Self::Trash,
            "thumb" => Self::Thumb,
            "folder" => Self::Folder,
            _ => return None,
        })
    }
}

/// One stored object, plus the local file that holds those bytes, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectRecord {
    pub object_id: String,
    pub remote_path: String,
    pub logical_path: String,
    pub sha256: String,
    pub size: i64,
    pub mtime: Option<String>,
    pub remote_updated: String,
    pub kind: ObjectKind,
    /// 1 is the oldest object for `logical_path`. The highest number is current.
    pub version: i32,
    pub local_path: Option<String>,
    pub local_sha256: Option<String>,
    pub local_size: Option<i64>,
    pub local_mtime: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Folder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortKey {
    Name,
    Size,
    Updated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseEntry {
    pub name: String,
    pub path: String,
    pub entry_kind: EntryKind,
    pub size: i64,
    pub updated: String,
    pub object_id: Option<String>,
    pub sha256: Option<String>,
    pub version: i32,
    pub local_path: Option<String>,
    pub media: MediaKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Selection {
    pub remote_path: String,
    pub is_folder: bool,
}

pub fn classify(remote_path: &str) -> (ObjectKind, String) {
    if paths::is_namespace(remote_path, paths::THUMB_PREFIX) {
        return (ObjectKind::Thumb, remote_path.trim_matches('/').to_string());
    }
    if paths::is_namespace(remote_path, paths::FOLDER_PREFIX) {
        let logical = paths::logical_from_folder_marker(remote_path).unwrap_or_default();
        return (ObjectKind::Folder, logical);
    }
    if paths::is_namespace(remote_path, paths::TRASH_PREFIX) {
        let logical = logical_from_trash(remote_path).unwrap_or_else(|| remote_path.to_string());
        return (ObjectKind::Trash, logical);
    }
    if paths::is_namespace(remote_path, paths::VERSIONS_PREFIX) {
        let logical = logical_from_version(remote_path).unwrap_or_else(|| remote_path.to_string());
        return (ObjectKind::Version, logical);
    }
    (ObjectKind::File, remote_path.trim_matches('/').to_string())
}

pub fn assign_versions(rows: &mut [ObjectRecord]) {
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    let mut singles = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if matches!(row.kind, ObjectKind::File | ObjectKind::Version) {
            groups.entry(row.logical_path.clone()).or_default().push(i);
        } else {
            singles.push(i);
        }
    }
    for i in singles {
        rows[i].version = 1;
    }
    for idxs in groups.values_mut() {
        idxs.sort_by(|a, b| {
            rows[*a]
                .remote_updated
                .cmp(&rows[*b].remote_updated)
                .then(rows[*a].object_id.cmp(&rows[*b].object_id))
        });
        for (n, idx) in idxs.iter().enumerate() {
            rows[*idx].version = (n as i32) + 1;
        }
    }
}

pub fn current_files(objects: &[ObjectRecord]) -> Vec<ObjectRecord> {
    let mut best: HashMap<String, ObjectRecord> = HashMap::new();
    for object in objects {
        if object.kind != ObjectKind::File || !desktop_visible(&object.remote_path) {
            continue;
        }
        match best.get(&object.logical_path) {
            Some(prev) if prev.remote_updated > object.remote_updated => {}
            Some(prev)
                if prev.remote_updated == object.remote_updated
                    && prev.object_id > object.object_id => {}
            _ => {
                best.insert(object.logical_path.clone(), object.clone());
            }
        }
    }
    let mut out: Vec<_> = best.into_values().collect();
    out.sort_by(|a, b| a.logical_path.cmp(&b.logical_path));
    out
}

pub fn earlier_versions(objects: &[ObjectRecord], logical_path: &str) -> Vec<ObjectRecord> {
    let current = current_files(objects)
        .into_iter()
        .find(|o| o.logical_path == logical_path);
    let mut out: Vec<_> = objects
        .iter()
        .filter(|o| o.logical_path == logical_path)
        .filter(|o| matches!(o.kind, ObjectKind::File | ObjectKind::Version))
        .filter(|o| {
            current
                .as_ref()
                .map(|c| c.object_id != o.object_id)
                .unwrap_or(true)
        })
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.remote_updated
            .cmp(&b.remote_updated)
            .then(a.object_id.cmp(&b.object_id))
    });
    out
}

pub fn trash_entries(objects: &[ObjectRecord]) -> Vec<ObjectRecord> {
    let mut out: Vec<_> = objects
        .iter()
        .filter(|o| o.kind == ObjectKind::Trash)
        .cloned()
        .collect();
    out.sort_by(|a, b| b.remote_updated.cmp(&a.remote_updated));
    out
}

pub fn total_stored(objects: &[ObjectRecord]) -> i64 {
    current_files(objects)
        .iter()
        .map(|file| file.size.max(0))
        .sum()
}

/// Bytes in each folder, including everything nested inside it.
fn subtree_sizes(files: &[ObjectRecord]) -> HashMap<String, i64> {
    let mut sizes: HashMap<String, i64> = HashMap::new();
    for file in files {
        let mut parent = file.logical_path.as_str();
        while let Some((dir, _)) = parent.rsplit_once('/') {
            if dir.is_empty() {
                break;
            }
            *sizes.entry(dir.to_string()).or_default() += file.size.max(0);
            parent = dir;
        }
    }
    sizes
}

/// Every folder the window can show, including parents that only exist because a file is inside them.
pub fn folder_paths(objects: &[ObjectRecord]) -> Vec<String> {
    let mut paths = HashSet::new();
    for object in objects
        .iter()
        .filter(|object| object.kind == ObjectKind::Folder && desktop_visible(&object.logical_path))
    {
        remember_folder(&mut paths, &object.logical_path);
    }
    for file in current_files(objects) {
        if let Some((dir, _)) = file.logical_path.rsplit_once('/') {
            remember_folder(&mut paths, dir);
        }
    }
    let mut out: Vec<_> = paths.into_iter().filter(|path| !path.is_empty()).collect();
    out.sort();
    out
}

fn remember_folder(paths: &mut HashSet<String>, path: &str) {
    let mut acc = String::new();
    for part in path.split('/').filter(|part| !part.is_empty()) {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(part);
        paths.insert(acc.clone());
    }
}

pub fn browse(
    objects: &[ObjectRecord],
    prefix: &str,
    query: &str,
    sort: SortKey,
) -> Vec<BrowseEntry> {
    let prefix = prefix.trim_matches('/');
    let query = query.trim().to_ascii_lowercase();
    let files = current_files(objects);
    let sizes = subtree_sizes(&files);
    if !query.is_empty() {
        let mut hits: Vec<_> = files
            .iter()
            .filter(|o| o.logical_path.to_ascii_lowercase().contains(&query))
            .map(|o| file_entry(o))
            .collect();
        for object in objects
            .iter()
            .filter(|object| object.kind == ObjectKind::Folder)
        {
            if object.logical_path.to_ascii_lowercase().contains(&query) {
                hits.push(folder_hit(
                    object,
                    sizes.get(&object.logical_path).copied().unwrap_or(0),
                ));
            }
        }
        sort_entries(&mut hits, sort);
        return hits;
    }
    let mut folders: HashMap<String, BrowseEntry> = HashMap::new();
    let mut files_here = Vec::new();
    for object in objects
        .iter()
        .filter(|object| object.kind == ObjectKind::Folder)
    {
        note_folder(
            &mut folders,
            prefix,
            &object.logical_path,
            &object.remote_updated,
        );
    }
    for object in files {
        let rel = if prefix.is_empty() {
            object.logical_path.as_str()
        } else if object.logical_path == prefix {
            continue;
        } else if let Some(rest) = object.logical_path.strip_prefix(&format!("{prefix}/")) {
            rest
        } else {
            continue;
        };
        if rel.is_empty() {
            continue;
        }
        if let Some((folder, _)) = rel.split_once('/') {
            let path = if prefix.is_empty() {
                folder.to_string()
            } else {
                format!("{prefix}/{folder}")
            };
            let entry = folders.entry(path.clone()).or_insert_with(|| BrowseEntry {
                name: folder.to_string(),
                path,
                entry_kind: EntryKind::Folder,
                size: 0,
                updated: object.remote_updated.clone(),
                object_id: None,
                sha256: None,
                version: 0,
                local_path: None,
                media: MediaKind::Other,
            });
            if object.remote_updated > entry.updated {
                entry.updated = object.remote_updated.clone();
            }
        } else {
            files_here.push(file_entry(&object));
        }
    }
    let mut entries: Vec<_> = folders.into_values().collect();
    for entry in &mut entries {
        if entry.entry_kind == EntryKind::Folder {
            entry.size = sizes.get(&entry.path).copied().unwrap_or(0);
        }
    }
    entries.append(&mut files_here);
    sort_entries(&mut entries, sort);
    entries
}

fn note_folder(
    folders: &mut HashMap<String, BrowseEntry>,
    prefix: &str,
    logical: &str,
    updated: &str,
) {
    if logical.is_empty() {
        return;
    }
    let rel = if prefix.is_empty() {
        logical
    } else if logical == prefix {
        return;
    } else if let Some(rest) = logical.strip_prefix(&format!("{prefix}/")) {
        rest
    } else {
        return;
    };
    let Some(name) = rel.split('/').next().filter(|name| !name.is_empty()) else {
        return;
    };
    let path = if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    };
    let entry = folders.entry(path.clone()).or_insert_with(|| BrowseEntry {
        name: name.to_string(),
        path,
        entry_kind: EntryKind::Folder,
        size: 0,
        updated: updated.to_string(),
        object_id: None,
        sha256: None,
        version: 0,
        local_path: None,
        media: MediaKind::Other,
    });
    if updated > entry.updated.as_str() {
        entry.updated = updated.to_string();
    }
}

fn folder_hit(object: &ObjectRecord, size: i64) -> BrowseEntry {
    BrowseEntry {
        name: base_name(&object.logical_path).to_string(),
        path: object.logical_path.clone(),
        entry_kind: EntryKind::Folder,
        size,
        updated: object.remote_updated.clone(),
        object_id: None,
        sha256: None,
        version: 0,
        local_path: None,
        media: MediaKind::Other,
    }
}

fn file_entry(object: &ObjectRecord) -> BrowseEntry {
    BrowseEntry {
        name: base_name(&object.logical_path).to_string(),
        path: object.logical_path.clone(),
        entry_kind: EntryKind::File,
        size: object.size,
        updated: object.remote_updated.clone(),
        object_id: Some(object.object_id.clone()),
        sha256: Some(object.sha256.clone()),
        version: object.version,
        local_path: object.local_path.clone(),
        media: media::media_kind(&object.logical_path),
    }
}

fn sort_entries(entries: &mut [BrowseEntry], sort: SortKey) {
    entries.sort_by(|a, b| {
        let folder = (a.entry_kind != EntryKind::Folder).cmp(&(b.entry_kind != EntryKind::Folder));
        let key = match sort {
            SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            SortKey::Size => a
                .size
                .cmp(&b.size)
                .then(a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            SortKey::Updated => b
                .updated
                .cmp(&a.updated)
                .then(a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        };
        folder.then(key)
    });
}

pub fn plan_downloads(
    objects: &[ObjectRecord],
    selections: &[Selection],
    dest: &Path,
) -> Vec<(String, PathBuf)> {
    let files = current_files(objects);
    let mut planned = Vec::new();
    for selection in selections {
        if selection.is_folder {
            let prefix = selection.remote_path.trim_matches('/');
            let folder_name = base_name(prefix);
            for file in &files {
                let rel = if file.logical_path == prefix {
                    None
                } else {
                    file.logical_path.strip_prefix(&format!("{prefix}/"))
                };
                let Some(rel) = rel else { continue };
                planned.push((file.logical_path.clone(), dest.join(folder_name).join(rel)));
            }
        } else if let Some(file) = files
            .iter()
            .find(|f| f.logical_path == selection.remote_path)
        {
            planned.push((
                file.logical_path.clone(),
                dest.join(base_name(&file.logical_path)),
            ));
        }
    }
    disambiguate(planned)
}

fn disambiguate(planned: Vec<(String, PathBuf)>) -> Vec<(String, PathBuf)> {
    let mut seen: HashMap<PathBuf, usize> = HashMap::new();
    let mut out = Vec::with_capacity(planned.len());
    for (remote, local) in planned {
        let count = seen.entry(local.clone()).or_insert(0);
        *count += 1;
        if *count == 1 {
            out.push((remote, local));
        } else {
            let name = local.file_name().and_then(|s| s.to_str()).unwrap_or("file");
            let (stem, ext) = match name.rsplit_once('.') {
                Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
                _ => (name.to_string(), String::new()),
            };
            let renamed = local.with_file_name(format!("{stem} ({}){ext}", *count));
            out.push((remote, renamed));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(id: &str, path: &str, updated: &str) -> ObjectRecord {
        let (kind, logical) = classify(path);
        ObjectRecord {
            object_id: id.into(),
            remote_path: path.into(),
            logical_path: logical,
            sha256: format!("hash-{id}"),
            size: 10,
            mtime: None,
            remote_updated: updated.into(),
            kind,
            version: 1,
            local_path: None,
            local_sha256: None,
            local_size: None,
            local_mtime: None,
        }
    }

    #[test]
    fn newest_object_is_current_and_older_is_a_version() {
        let mut rows = vec![
            obj("a", "notes/a.txt", "2026-01-01T00:00:00Z"),
            obj("b", "notes/a.txt", "2026-02-01T00:00:00Z"),
            obj("t", ".tessera-thumbs/v1/abc.jpg", "2026-02-01T00:00:00Z"),
            obj(
                "d",
                ".tessera-trash/abcd1234/notes/a.txt",
                "2026-03-01T00:00:00Z",
            ),
        ];
        assign_versions(&mut rows);
        assert_eq!(current_files(&rows)[0].object_id, "b");
        assert!(browse(&rows, "", "", SortKey::Name)
            .iter()
            .all(|e| e.name != ".tessera-thumbs"));
        let found = browse(&rows, "", "tessera-thumbs", SortKey::Name);
        assert!(found.is_empty(), "search showed a thumbnail: {found:?}");
        assert!(browse(&rows, "", "abc", SortKey::Name)
            .iter()
            .all(|e| !e.path.contains(".tessera-thumbs")));
        let versions = earlier_versions(&rows, "notes/a.txt");
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].object_id, "a");
        assert_eq!(trash_entries(&rows).len(), 1);
        assert_eq!(rows.iter().find(|r| r.object_id == "b").unwrap().version, 2);
    }

    #[test]
    fn folder_paths_include_nested_and_empty_folders() {
        let rows = vec![
            obj("a", "notes/a.txt", "2026-01-01T00:00:00Z"),
            obj("b", "notes/sub/b.txt", "2026-01-02T00:00:00Z"),
            obj(
                "m",
                ".tessera-folders/v1/albums/vacation",
                "2026-04-01T00:00:00Z",
            ),
        ];
        assert_eq!(
            folder_paths(&rows),
            vec![
                "albums".to_string(),
                "albums/vacation".to_string(),
                "notes".to_string(),
                "notes/sub".to_string(),
            ]
        );
    }

    #[test]
    fn browse_builds_folders_and_search() {
        let rows = vec![
            obj("a", "notes/a.txt", "2026-01-01T00:00:00Z"),
            obj("b", "notes/sub/b.txt", "2026-01-02T00:00:00Z"),
            obj("c", "photos/c.jpg", "2026-01-03T00:00:00Z"),
        ];
        let root = browse(&rows, "", "", SortKey::Name);
        assert_eq!(
            root.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["notes", "photos"]
        );
        assert_eq!(root.iter().find(|e| e.name == "notes").unwrap().size, 20);
        assert_eq!(root.iter().find(|e| e.name == "photos").unwrap().size, 10);
        assert_eq!(total_stored(&rows), 30);
        let notes = browse(&rows, "notes", "", SortKey::Name);
        assert_eq!(notes[0].name, "sub");
        assert_eq!(notes[0].size, 10);
        assert_eq!(notes[1].name, "a.txt");
        let found = browse(&rows, "", "b.txt", SortKey::Name);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "notes/sub/b.txt");
    }

    #[test]
    fn empty_folder_marker_is_a_folder_and_not_a_file() {
        let marker = obj(
            "m",
            ".tessera-folders/v1/albums/vacation",
            "2026-04-01T00:00:00Z",
        );
        assert_eq!(marker.kind, ObjectKind::Folder);
        assert_eq!(marker.logical_path, "albums/vacation");
        let root = browse(&[marker.clone()], "", "", SortKey::Name);
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "albums");
        assert_eq!(root[0].entry_kind, EntryKind::Folder);
        let albums = browse(&[marker.clone()], "albums", "", SortKey::Name);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].path, "albums/vacation");
        assert!(browse(&[marker.clone()], "albums/vacation", "", SortKey::Name).is_empty());
        let found = browse(&[marker], "", "vacation", SortKey::Name);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].entry_kind, EntryKind::Folder);
    }

    #[test]
    fn download_plan_keeps_folder_structure_and_renames_collisions() {
        let rows = vec![
            obj("a", "notes/a.txt", "2026-01-01T00:00:00Z"),
            obj("b", "notes/sub/b.txt", "2026-01-02T00:00:00Z"),
            obj("c", "other/a.txt", "2026-01-03T00:00:00Z"),
        ];
        let dest = Path::new("/tmp/out");
        let plan = plan_downloads(
            &rows,
            &[
                Selection {
                    remote_path: "notes".into(),
                    is_folder: true,
                },
                Selection {
                    remote_path: "other/a.txt".into(),
                    is_folder: false,
                },
            ],
            dest,
        );
        assert!(plan
            .iter()
            .any(|(r, p)| r == "notes/sub/b.txt" && p.ends_with("notes/sub/b.txt")));
        let names: Vec<_> = plan
            .iter()
            .filter(|(r, _)| r.ends_with("a.txt"))
            .map(|(_, p)| p.clone())
            .collect();
        assert_eq!(names.len(), 2);
        assert_ne!(names[0], names[1]);
    }
}
