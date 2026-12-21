//! Shared scenario fixtures copied from tessera-cli `testdata/sync-scenarios`.

#![cfg(test)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::engine::{describe_ops, SyncConfig, SyncEngine};
use super::state::{EntryState, RemoteEntry, SyncState};
use super::store::{hash_bytes, MemSyncStore, PathInfo, SyncStore};

#[derive(Debug, Deserialize)]
struct ScenarioFile {
    content: String,
    #[serde(default)]
    mtime: Option<String>,
    #[serde(default)]
    machine: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ScenarioState {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    remote: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ScenarioExpect {
    #[serde(default)]
    local: HashMap<String, String>,
    #[serde(default)]
    remote: HashMap<String, String>,
    #[serde(default)]
    local_contains: Vec<String>,
    #[serde(default)]
    remote_contains: Vec<String>,
    #[serde(default)]
    local_absent: Vec<String>,
    #[serde(default)]
    remote_absent: Vec<String>,
    #[serde(default)]
    trash_remote: bool,
    #[serde(default)]
    uploads_paused: bool,
    #[serde(default)]
    ops_contain: Vec<String>,
    #[serde(default)]
    ops_absent: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct SyncScenario {
    #[allow(dead_code)]
    name: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    policy: Option<String>,
    #[serde(default)]
    delete_remote: bool,
    #[serde(default)]
    machine: Option<String>,
    #[serde(default)]
    now: Option<String>,
    #[serde(default)]
    ignore_file: Option<String>,
    #[serde(default)]
    balance_blocked: bool,
    #[serde(default)]
    local: HashMap<String, ScenarioFile>,
    #[serde(default)]
    remote: HashMap<String, ScenarioFile>,
    #[serde(default)]
    synced: HashMap<String, ScenarioState>,
    #[serde(default)]
    deleted_local: Vec<String>,
    #[serde(default)]
    deleted_remote: Vec<String>,
    expect: ScenarioExpect,
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/sync-scenarios")
}

#[tokio::test]
async fn shared_sync_scenarios_match_cli_fixtures() {
    let dir = fixtures_dir();
    let mut names: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".json"))
        .collect();
    names.sort();
    assert!(!names.is_empty(), "no scenario fixtures found");
    let mut failures = Vec::new();
    for name in names {
        if let Err(err) = run_scenario(&dir.join(&name)).await {
            failures.push(format!("{name}: {err}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

async fn run_scenario(path: &Path) -> Result<(), String> {
    let raw = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let sc: SyncScenario = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let now = sc
        .now
        .as_deref()
        .and_then(parse_time)
        .unwrap_or_else(|| parse_time("2026-12-21T12:00:00Z").unwrap());
    let root = tempfile::tempdir().map_err(|e| e.to_string())?;
    if let Some(ignore) = &sc.ignore_file {
        fs::write(root.path().join(".tesseraignore"), ignore).map_err(|e| e.to_string())?;
    }
    for (rel, file) in &sc.local {
        write_file(root.path(), rel, file, now)?;
    }
    let store = MemSyncStore::new();
    store.set_blocked(sc.balance_blocked);
    let prefix = "tessera/scenario";
    for (rel, file) in &sc.remote {
        let mtime = file.mtime.as_deref().and_then(parse_time).unwrap_or(now);
        let machine = file.machine.as_deref().unwrap_or("peer");
        store.put(&format!("{prefix}/{rel}"), &file.content, machine, mtime);
    }
    let cfg = SyncConfig {
        id: "scenario".into(),
        local_path: root.path().to_path_buf(),
        remote_prefix: prefix.into(),
        conflict_policy: sc.policy.clone().unwrap_or_else(|| "keep-both".into()),
        mode: sc.mode.clone().unwrap_or_else(|| "two-way".into()),
        delete_remote: sc.delete_remote,
    };
    let mut state = SyncState::new(&cfg.id);
    let live = store.live_paths().await.map_err(|e| e.to_string())?;
    for (rel, synced) in &sc.synced {
        let mut hash = synced.base.clone().unwrap_or_default();
        let mut size = 0i64;
        if let Some(content) = &synced.content {
            if hash.is_empty() {
                hash = hash_bytes(content.as_bytes());
            }
            size = content.len() as i64;
        } else if let Some(file) = sc.local.get(rel) {
            if hash.is_empty() {
                hash = hash_bytes(file.content.as_bytes());
            }
            size = file.content.len() as i64;
        } else if let Some(file) = sc.remote.get(rel) {
            if hash.is_empty() {
                hash = hash_bytes(file.content.as_bytes());
            }
            size = file.content.len() as i64;
        }
        let mut ent = EntryState {
            base_sha256: hash.clone(),
            object_id: format!("base-{rel}"),
            size,
            mtime: Some(now),
            ..EntryState::default()
        };
        if let Some(info) = live.get(&format!("{prefix}/{rel}")) {
            state.apply_remote_event(rel, info);
        } else if let Some(remote_hash) = &synced.remote {
            state.remote.insert(
                rel.clone(),
                RemoteEntry {
                    object_id: format!("remote-{rel}"),
                    sha256: remote_hash.clone(),
                    size,
                    mtime: Some(now),
                    ..RemoteEntry::default()
                },
            );
        } else if synced.content.is_some() {
            state.remote.insert(
                rel.clone(),
                RemoteEntry {
                    object_id: ent.object_id.clone(),
                    sha256: hash,
                    size,
                    mtime: Some(now),
                    ..RemoteEntry::default()
                },
            );
        }
        let _ = &mut ent;
        state.entries.insert(rel.clone(), ent);
    }
    for rel in &sc.deleted_local {
        if let Some(ent) = state.entries.get_mut(rel) {
            ent.deleted_local = true;
        } else {
            state.entries.insert(
                rel.clone(),
                EntryState {
                    deleted_local: true,
                    base_sha256: "gone".into(),
                    ..EntryState::default()
                },
            );
        }
    }
    for rel in &sc.deleted_remote {
        state.remote.insert(
            rel.clone(),
            RemoteEntry {
                deleted: true,
                updated: Some(now),
                ..RemoteEntry::default()
            },
        );
    }
    let live = store.live_paths().await.map_err(|e| e.to_string())?;
    let machine = sc.machine.clone().unwrap_or_else(|| "testhost".into());
    let mut engine = SyncEngine::new(cfg, state, &store, machine);
    engine.now = now;
    engine.balance_blocked = sc.balance_blocked;
    engine.ignore = super::ignore::Ignore::new(root.path(), &[]);
    for (remote_path, info) in live {
        let (rel, ours) = engine.local_path_for_remote(&remote_path);
        if !ours {
            continue;
        }
        if !engine.state.remote.contains_key(&rel) {
            let mut info = info;
            info.path = rel.clone();
            engine.state.apply_remote_event(&rel, &info);
        }
    }
    engine.scan_local().map_err(|e| e.to_string())?;
    engine.mark_missing_local();
    let ops = engine.plan();
    let got_ops = describe_ops(&ops);
    for want in &sc.expect.ops_contain {
        if !got_ops.contains(want) {
            return Err(format!("plan {got_ops:?} does not contain {want:?}"));
        }
    }
    for bad in &sc.expect.ops_absent {
        if got_ops.contains(bad) {
            return Err(format!("plan {got_ops:?} unexpectedly contains {bad:?}"));
        }
    }
    let result = engine.apply(ops).await.map_err(|e| e.to_string())?;
    if !result.errors.is_empty() && !sc.balance_blocked {
        return Err(format!("apply errors: {:?}", result.errors));
    }
    if sc.expect.uploads_paused && !result.uploads_paused {
        return Err("want uploads paused".into());
    }
    if !sc.expect.uploads_paused && result.uploads_paused {
        return Err(format!("uploads paused unexpectedly: {}", result.pause_reason));
    }
    for (rel, want) in &sc.expect.local {
        let got = fs::read_to_string(root.path().join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)))
            .map_err(|e| format!("local {rel}: {e}"))?;
        if got != *want {
            return Err(format!("local {rel} = {got:?}, want {want:?}"));
        }
    }
    for rel in &sc.expect.local_absent {
        if root
            .path()
            .join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))
            .exists()
        {
            return Err(format!("local {rel} should be absent"));
        }
    }
    for needle in &sc.expect.local_contains {
        if !local_tree_contains(root.path(), needle) {
            return Err(format!("local tree does not contain {needle:?}"));
        }
    }
    for (rel, want) in &sc.expect.remote {
        let got = store
            .content_at(&format!("{prefix}/{rel}"))
            .ok_or_else(|| format!("remote {rel} missing"))?;
        if got != *want {
            return Err(format!("remote {rel} = {got:?}, want {want:?}"));
        }
    }
    for rel in &sc.expect.remote_absent {
        if store.content_at(&format!("{prefix}/{rel}")).is_some() {
            return Err(format!("remote {rel} should be absent"));
        }
    }
    for needle in &sc.expect.remote_contains {
        if !store.live_contains(needle) {
            return Err(format!("remote store does not contain {needle:?}"));
        }
    }
    if sc.expect.trash_remote && !store.has_trash() {
        return Err("want the deleted remote object in trash".into());
    }
    Ok(())
}

fn write_file(root: &Path, rel: &str, file: &ScenarioFile, fallback: DateTime<Utc>) -> Result<(), String> {
    let abs = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&abs, file.content.as_bytes()).map_err(|e| e.to_string())?;
    let mtime = file.mtime.as_deref().and_then(parse_time).unwrap_or(fallback);
    let sys = std::time::SystemTime::from(mtime);
    let _ = fs::File::open(&abs).and_then(|f| f.set_modified(sys));
    Ok(())
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn local_tree_contains(root: &Path, needle: &str) -> bool {
    fn walk(dir: &Path, root: &Path, needle: &str) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if walk(&path, root, needle) {
                    return true;
                }
            } else if let Ok(rel) = path.strip_prefix(root) {
                if rel.to_string_lossy().replace('\\', "/").contains(needle) {
                    return true;
                }
            }
        }
        false
    }
    walk(root, root, needle)
}

#[allow(dead_code)]
fn _keep_pathinfo(_: PathInfo) {}
