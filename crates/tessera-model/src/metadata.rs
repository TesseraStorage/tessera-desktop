//! Object metadata envelope. Field names match `tessera-cli` `metadata.go`.

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

use crate::paths::base_name;

pub const METADATA_VERSION: i32 = 1;
pub const METADATA_LIMIT: usize = 1000;

/// SHA-256 of the single ASCII byte `0`, the CLI empty-file sentinel.
pub const EMPTY_SENTINEL_SHA: &str =
    "5feceb66ffc86f38d952786c6d696c79c2dbc239dd4e91b46729d73a27fb57e9";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    pub name: String,
    pub path: String,
    pub sha256: String,
    pub size: i64,
    pub mode: String,
    pub mtime: DateTime<Utc>,
    pub machine: String,
    pub root: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MetaError {
    #[error("metadata is too large ({0} bytes, limit {METADATA_LIMIT})")]
    TooLarge(usize),
    #[error("decode metadata: {0}")]
    Decode(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Envelope {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    name: String,
    v: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tessera: Option<TsMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct TsMeta {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    root: String,
    path: String,
    sha256: String,
    size: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mtime: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    machine: String,
}

impl FileMeta {
    pub fn logical_path(&self) -> &str {
        &self.path
    }
}

pub fn encode_metadata(meta: &FileMeta) -> Result<Vec<u8>, MetaError> {
    let env = Envelope {
        name: meta.name.clone(),
        v: METADATA_VERSION,
        tessera: Some(TsMeta {
            root: meta.root.clone(),
            path: meta.path.clone(),
            sha256: meta.sha256.clone(),
            size: meta.size,
            mode: meta.mode.clone(),
            mtime: Some(meta.mtime),
            machine: meta.machine.clone(),
        }),
    };
    let data = serde_json::to_vec(&env).map_err(|e| MetaError::Decode(e.to_string()))?;
    if data.len() > METADATA_LIMIT {
        return Err(MetaError::TooLarge(data.len()));
    }
    Ok(data)
}

pub fn decode_metadata(raw: &[u8]) -> Result<FileMeta, MetaError> {
    if raw.is_empty() {
        return Ok(empty_meta());
    }
    if let Ok(env) = serde_json::from_slice::<Envelope>(raw) {
        return Ok(from_envelope(env));
    }
    let legacy: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(raw).map_err(|e| MetaError::Decode(e.to_string()))?;
    let name = legacy
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut meta = empty_meta();
    meta.name = name;
    meta.path = meta.name.clone();
    Ok(meta)
}

fn empty_meta() -> FileMeta {
    FileMeta {
        name: String::new(),
        path: String::new(),
        sha256: String::new(),
        size: 0,
        mode: String::new(),
        mtime: DateTime::<Utc>::UNIX_EPOCH,
        machine: String::new(),
        root: String::new(),
    }
}

fn from_envelope(env: Envelope) -> FileMeta {
    if let Some(ts) = env.tessera {
        let path = if ts.path.is_empty() {
            env.name.clone()
        } else {
            ts.path
        };
        FileMeta {
            name: if env.name.is_empty() {
                base_name(&path).to_string()
            } else {
                env.name
            },
            path,
            sha256: ts.sha256,
            size: ts.size,
            mode: ts.mode,
            mtime: ts.mtime.unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
            machine: ts.machine,
            root: ts.root,
        }
    } else {
        let mut meta = empty_meta();
        meta.name = env.name.clone();
        meta.path = env.name;
        meta
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub struct UploadHash {
    pub sha256: String,
    pub size: i64,
    pub empty: bool,
}

pub fn hash_for_upload(path: &Path) -> std::io::Result<UploadHash> {
    let meta = std::fs::metadata(path)?;
    let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    if size == 0 {
        return Ok(UploadHash {
            sha256: EMPTY_SENTINEL_SHA.to_string(),
            size: 0,
            empty: true,
        });
    }
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(UploadHash {
        sha256: hex::encode(hasher.finalize()),
        size,
        empty: false,
    })
}

pub fn format_mtime(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_matches_cli_field_names() {
        let meta = FileMeta {
            name: "a.txt".into(),
            path: "notes/a.txt".into(),
            sha256: "abc".into(),
            size: 3,
            mode: "0644".into(),
            mtime: DateTime::<Utc>::UNIX_EPOCH,
            machine: "test".into(),
            root: String::new(),
        };
        let raw = encode_metadata(&meta).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["name"], "a.txt");
        assert_eq!(v["tessera"]["path"], "notes/a.txt");
        assert_eq!(v["tessera"]["sha256"], "abc");
        assert!(v["tessera"].get("root").is_none());
        let back = decode_metadata(&raw).unwrap();
        assert_eq!(back.path, "notes/a.txt");
        assert_eq!(back.sha256, "abc");
    }

    #[test]
    fn legacy_name_only() {
        let raw = br#"{"name":"old.txt"}"#;
        let meta = decode_metadata(raw).unwrap();
        assert_eq!(meta.path, "old.txt");
        assert!(meta.sha256.is_empty());
    }

    #[test]
    fn empty_file_sentinel_hash() {
        assert_eq!(sha256_hex(b"0"), EMPTY_SENTINEL_SHA);
    }
}
