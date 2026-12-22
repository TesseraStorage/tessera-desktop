//! Shared virtual filesystem over Tessera objects.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use parking_lot::Mutex;

use crate::cache::DiskCache;
use crate::error::{Result, VfsError};
use crate::path::{
    base_name, case_fold_key, case_insensitive_drive, clean_path, conflict_name,
    dir_from_placeholder, folder_placeholder, is_junk, is_reserved, join_path, parent_path,
    valid_name,
};
use crate::store::{hash_bytes, VfsObject, VfsStore};

pub const DEFAULT_CACHE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
pub const DEFAULT_BLOCK_SIZE: u64 = 1024 * 1024;
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(400);
pub const DEFAULT_UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
pub const DEFAULT_QUEUE_BOUND: usize = 32;

#[derive(Clone)]
pub struct Options {
    pub cache_dir: PathBuf,
    pub staging_dir: PathBuf,
    pub cache_size: u64,
    pub block_size: u64,
    pub debounce: Duration,
    pub upload_timeout: Duration,
    pub queue_bound: usize,
    pub persist_cache: bool,
    pub device: String,
    pub read_only: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            cache_dir: std::env::temp_dir().join("tessera-drive-cache"),
            staging_dir: std::env::temp_dir().join("tessera-drive-staging"),
            cache_size: DEFAULT_CACHE_SIZE,
            block_size: DEFAULT_BLOCK_SIZE,
            debounce: DEFAULT_DEBOUNCE,
            upload_timeout: DEFAULT_UPLOAD_TIMEOUT,
            queue_bound: DEFAULT_QUEUE_BOUND,
            persist_cache: true,
            device: "device".into(),
            read_only: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Info {
    pub path: String,
    pub name: String,
    pub dir: bool,
    pub size: i64,
    pub mtime: SystemTime,
    pub object_id: String,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct ChangeSet {
    pub cursor: u64,
    pub updated: Vec<Info>,
    pub deleted: Vec<String>,
    pub expired: bool,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub read_only: bool,
    pub writes_paused: bool,
    pub files: usize,
    pub cache_used: u64,
    pub cache_limit: u64,
}

#[derive(Clone)]
struct Node {
    path: String,
    obj: VfsObject,
    staging: Option<PathBuf>,
    size: i64,
    mtime: SystemTime,
    write_gen: u64,
}

struct Pending {
    base_id: String,
    base_sha: String,
    due: SystemTime,
    attempts: u32,
}

#[derive(Clone, PartialEq, Eq)]
struct SnapItem {
    object_id: String,
    size: i64,
    sha256: String,
    mtime_ms: u128,
    dir: bool,
}

struct ChangeBatch {
    cursor: u64,
    updated: Vec<Info>,
    deleted: Vec<String>,
}

struct Inner {
    nodes: HashMap<String, Node>,
    dirs: HashSet<String>,
    junk: HashMap<String, Vec<u8>>,
    pending: HashMap<String, Pending>,
    paused: bool,
    closed: bool,
    cursor: u64,
    snapshot: HashMap<String, SnapItem>,
    change_log: Vec<ChangeBatch>,
    log_floor: u64,
}

const CHANGE_LOG_LIMIT: usize = 512;

pub struct Vfs {
    store: Arc<dyn VfsStore>,
    opts: Mutex<Options>,
    cache: DiskCache,
    inner: Mutex<Inner>,
    queue_inflight: AtomicU64,
    stop: AtomicBool,
    path_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    flush_thread: Mutex<Option<JoinHandle<()>>>,
}

impl Vfs {
    pub fn open(store: Arc<dyn VfsStore>, mut opts: Options) -> Result<Arc<Self>> {
        if opts.cache_size == 0 {
            opts.cache_size = DEFAULT_CACHE_SIZE;
        }
        if opts.block_size == 0 {
            opts.block_size = DEFAULT_BLOCK_SIZE;
        }
        fs::create_dir_all(&opts.staging_dir).map_err(|e| VfsError::Message(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&opts.staging_dir, fs::Permissions::from_mode(0o700));
        }
        let cache = DiskCache::open(&opts.cache_dir, opts.cache_size, opts.block_size)
            .map_err(|e| VfsError::Message(e.to_string()))?;
        let fs = Arc::new(Self {
            store,
            cache,
            inner: Mutex::new(Inner {
                nodes: HashMap::new(),
                dirs: HashSet::from([String::new()]),
                junk: HashMap::new(),
                pending: HashMap::new(),
                paused: false,
                closed: false,
                cursor: 1,
                snapshot: HashMap::new(),
                change_log: Vec::new(),
                log_floor: 1,
            }),
            opts: Mutex::new(opts),
            queue_inflight: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            path_locks: Mutex::new(HashMap::new()),
            flush_thread: Mutex::new(None),
        });
        fs.reload()?;
        fs.recover_staging()?;
        fs.start_flush_worker();
        Ok(fs)
    }

    fn start_flush_worker(self: &Arc<Self>) {
        let this = Arc::clone(self);
        let handle = thread::Builder::new()
            .name("tessera-drive-flush".into())
            .spawn(move || {
                while !this.stop.load(Ordering::SeqCst) {
                    let _ = this.flush_due();
                    thread::sleep(Duration::from_millis(300));
                }
            })
            .ok();
        *self.flush_thread.lock() = handle;
    }

    fn lock_path(&self, p: &str) -> Arc<Mutex<()>> {
        let mut locks = self.path_locks.lock();
        locks
            .entry(p.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn recover_staging(&self) -> Result<()> {
        let staging_dir = self.opts.lock().staging_dir.clone();
        let Ok(entries) = fs::read_dir(&staging_dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.ends_with(".path") || name.starts_with("up-") {
                continue;
            }
            let sidecar = staging_dir.join(format!("{name}.path"));
            let Ok(rel) = fs::read_to_string(&sidecar) else {
                continue;
            };
            let rel = rel.trim().to_string();
            if rel.is_empty() || is_junk(&rel) {
                continue;
            }
            let meta = fs::metadata(&path).ok();
            let size = meta.as_ref().map(|m| m.len() as i64).unwrap_or(0);
            let mtime = meta
                .and_then(|m| m.modified().ok())
                .unwrap_or_else(SystemTime::now);
            let mut inner = self.inner.lock();
            if let Some(node) = inner.nodes.get_mut(&rel) {
                node.staging = Some(path.clone());
                node.size = size;
                node.mtime = mtime;
                node.write_gen = node.write_gen.saturating_add(1);
                let base_id = node.obj.id.clone();
                let base_sha = node.obj.sha256.clone();
                inner.pending.insert(
                    rel,
                    Pending {
                        base_id,
                        base_sha,
                        due: SystemTime::now(),
                        attempts: 0,
                    },
                );
            } else {
                ensure_parents_locked(&mut inner, &rel);
                inner.nodes.insert(
                    rel.clone(),
                    Node {
                        path: rel.clone(),
                        obj: VfsObject {
                            id: String::new(),
                            path: rel.clone(),
                            sha256: String::new(),
                            size,
                            mtime,
                        },
                        staging: Some(path),
                        size,
                        mtime,
                        write_gen: 1,
                    },
                );
                inner.pending.insert(
                    rel,
                    Pending {
                        base_id: String::new(),
                        base_sha: String::new(),
                        due: SystemTime::now(),
                        attempts: 0,
                    },
                );
            }
        }
        Ok(())
    }

    pub fn store(&self) -> &Arc<dyn VfsStore> {
        &self.store
    }

    pub fn reload(&self) -> Result<()> {
        let objs = self.store.list()?;
        let mut inner = self.inner.lock();
        let keep: HashMap<String, Node> = inner
            .nodes
            .iter()
            .filter(|(_, n)| n.staging.is_some())
            .map(|(p, n)| (p.clone(), n.clone()))
            .collect();
        inner.nodes.clear();
        inner.dirs = HashSet::from([String::new()]);
        let objs = disambiguate_remote_objects(objs);
        for obj in objs {
            ingest_locked(&mut inner, obj);
        }
        bump_cursor_locked(&mut inner);
        for (p, n) in keep {
            if let Some(cur) = inner.nodes.get_mut(&p) {
                cur.staging = n.staging;
                cur.size = n.size;
                cur.mtime = n.mtime;
            } else {
                ensure_parents_locked(&mut inner, &p);
                inner.nodes.insert(p, n);
            }
        }
        Ok(())
    }

    pub fn status(&self) -> Status {
        let inner = self.inner.lock();
        let opts = self.opts.lock();
        Status {
            read_only: opts.read_only || inner.paused,
            writes_paused: inner.paused,
            files: inner.nodes.len(),
            cache_used: self.cache.used(),
            cache_limit: self.cache.max_bytes(),
        }
    }

    pub fn set_cache_limit(&self, bytes: u64) {
        self.opts.lock().cache_size = bytes.max(1);
        self.cache.set_max_bytes(bytes.max(1));
    }

    pub fn cache_usage_bytes(&self) -> u64 {
        self.cache.used()
    }

    pub fn clear_cache(&self) -> Result<()> {
        self.cache
            .wipe()
            .map_err(|e| VfsError::Message(e.to_string()))
    }

    pub fn set_writes_paused(&self, paused: bool) {
        self.inner.lock().paused = paused;
    }

    pub fn resume_if_funded(&self, can_upload: bool) {
        if can_upload {
            self.inner.lock().paused = false;
        }
    }

    fn writable(&self) -> Result<()> {
        if self.opts.lock().read_only {
            return Err(VfsError::ReadOnly);
        }
        if self.inner.lock().paused {
            return Err(VfsError::LowBalance);
        }
        if self.inner.lock().closed {
            return Err(VfsError::Closed);
        }
        Ok(())
    }

    fn note_write_err(&self, err: VfsError) -> VfsError {
        match &err {
            VfsError::Message(text) if VfsError::is_payment_required(text) => {
                self.inner.lock().paused = true;
                VfsError::LowBalance
            }
            VfsError::LowBalance => {
                self.inner.lock().paused = true;
                VfsError::LowBalance
            }
            _ => err,
        }
    }

    pub fn stat(&self, p: &str) -> Result<Info> {
        let p = clean_path(p)?;
        let inner = self.inner.lock();
        stat_locked(&inner, &p)
    }

    pub fn readdir(&self, p: &str) -> Result<Vec<Info>> {
        let p = clean_path(p)?;
        let inner = self.inner.lock();
        if !p.is_empty() {
            if inner.nodes.contains_key(&p) && !inner.dirs.contains(&p) {
                return Err(VfsError::NotDir);
            }
            if !inner.dirs.contains(&p) {
                return Err(VfsError::NotFound);
            }
        }
        let mut seen: HashMap<String, Info> = HashMap::new();
        for d in &inner.dirs {
            if d.is_empty() || parent_path(d) != p {
                continue;
            }
            seen.insert(
                base_name(d).to_string(),
                Info {
                    path: d.clone(),
                    name: base_name(d).to_string(),
                    dir: true,
                    size: 0,
                    mtime: SystemTime::now(),
                    object_id: String::new(),
                    sha256: String::new(),
                },
            );
        }
        for (fp, n) in &inner.nodes {
            if parent_path(fp) != p {
                continue;
            }
            seen.insert(
                base_name(fp).to_string(),
                Info {
                    path: fp.clone(),
                    name: base_name(fp).to_string(),
                    dir: false,
                    size: n.size,
                    mtime: n.mtime,
                    object_id: n.obj.id.clone(),
                    sha256: n.obj.sha256.clone(),
                },
            );
        }
        for (jp, data) in &inner.junk {
            if parent_path(jp) != p {
                continue;
            }
            seen.insert(
                base_name(jp).to_string(),
                Info {
                    path: jp.clone(),
                    name: base_name(jp).to_string(),
                    dir: false,
                    size: data.len() as i64,
                    mtime: SystemTime::now(),
                    object_id: String::new(),
                    sha256: String::new(),
                },
            );
        }
        let mut out: Vec<Info> = seen.into_values().collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn mkdir(&self, p: &str) -> Result<()> {
        self.writable()?;
        let p = clean_path(p)?;
        if p.is_empty() {
            return Err(VfsError::Invalid);
        }
        if is_reserved(&p) || is_junk(&p) {
            return Ok(());
        }
        if !valid_name(base_name(&p)) {
            return Err(VfsError::Invalid);
        }
        {
            let mut inner = self.inner.lock();
            if inner.nodes.contains_key(&p) {
                return Err(VfsError::Exists);
            }
            if inner.dirs.contains(&p) {
                return Ok(());
            }
            inner.dirs.insert(p.clone());
            ensure_parents_locked(&mut inner, &p);
            bump_cursor_locked(&mut inner);
        }
        let remote = folder_placeholder(&p);
        match self.store.upload(&remote, &[], SystemTime::now()) {
            Ok(_) => Ok(()),
            Err(err) => {
                self.inner.lock().dirs.remove(&p);
                Err(self.note_write_err(err))
            }
        }
    }

    pub fn remove(&self, p: &str) -> Result<()> {
        self.writable()?;
        let p = clean_path(p)?;
        if p.is_empty() {
            return Err(VfsError::Invalid);
        }
        if is_junk(&p) {
            self.inner.lock().junk.remove(&p);
            return Ok(());
        }
        if is_reserved(&p) {
            return Err(VfsError::NotFound);
        }
        let node = {
            let inner = self.inner.lock();
            inner.nodes.get(&p).cloned()
        };
        if let Some(n) = node {
            if !n.obj.id.is_empty() {
                if let Err(err) = self.store.trash(&n.obj) {
                    return Err(self.note_write_err(err));
                }
                self.cache.invalidate(&n.obj.id);
            }
            let mut inner = self.inner.lock();
            inner.nodes.remove(&p);
            inner.pending.remove(&p);
            bump_cursor_locked(&mut inner);
            drop(inner);
            if let Some(staging) = n.staging {
                let _ = fs::remove_file(&staging);
                let _ = fs::remove_file(staging.with_extension("path"));
            }
            return Ok(());
        }
        let is_dir = {
            let inner = self.inner.lock();
            if inner.dirs.contains(&p) {
                if dir_has_children_locked(&inner, &p) {
                    return Err(VfsError::NotEmpty);
                }
                true
            } else {
                false
            }
        };
        if is_dir {
            self.trash_placeholder(&p)?;
            let mut inner = self.inner.lock();
            inner.dirs.remove(&p);
            bump_cursor_locked(&mut inner);
            return Ok(());
        }
        Err(VfsError::NotFound)
    }

    fn trash_placeholder(&self, dir: &str) -> Result<()> {
        let want = folder_placeholder(dir);
        let objs = self.store.list()?;
        for obj in objs {
            if obj.path == want {
                return self.store.trash(&obj).map_err(|e| self.note_write_err(e));
            }
        }
        Ok(())
    }

    pub fn rename(&self, oldp: &str, newp: &str) -> Result<()> {
        self.writable()?;
        let oldp = clean_path(oldp)?;
        let newp = clean_path(newp)?;
        if oldp.is_empty() || newp.is_empty() {
            return Err(VfsError::Invalid);
        }
        if is_junk(&oldp) || is_junk(&newp) {
            let mut inner = self.inner.lock();
            if let Some(data) = inner.junk.remove(&oldp) {
                inner.junk.insert(newp, data);
            }
            return Ok(());
        }
        let mut inner = self.inner.lock();
        if inner.nodes.contains_key(&oldp) {
            if let Some(dest) = inner.nodes.get(&newp).cloned() {
                if dest.obj.id
                    != inner
                        .nodes
                        .get(&oldp)
                        .map(|n| n.obj.id.clone())
                        .unwrap_or_default()
                {
                    drop(inner);
                    if !dest.obj.id.is_empty() {
                        self.store
                            .trash(&dest.obj)
                            .map_err(|e| self.note_write_err(e))?;
                    }
                    inner = self.inner.lock();
                    if let Some(overwritten) = inner.nodes.remove(&newp) {
                        inner.pending.remove(&newp);
                        if let Some(staging) = overwritten.staging {
                            let _ = fs::remove_file(&staging);
                            let _ = fs::remove_file(staging.with_extension("path"));
                        }
                    }
                }
            }
            let mut node = inner.nodes.remove(&oldp).ok_or(VfsError::NotFound)?;
            node.path = newp.clone();
            if let Some(staging) = node.staging.clone() {
                let dest_staging = self.staging_path(&newp);
                let _ = fs::rename(&staging, &dest_staging);
                let old_side = staging.with_file_name(format!(
                    "{}.path",
                    staging.file_name().and_then(|n| n.to_str()).unwrap_or("")
                ));
                let new_side = dest_staging.with_file_name(format!(
                    "{}.path",
                    dest_staging
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                ));
                let _ = fs::remove_file(old_side);
                let _ = fs::write(&new_side, newp.as_bytes());
                node.staging = Some(dest_staging);
            }
            let obj = node.obj.clone();
            if let Some(pending) = inner.pending.remove(&oldp) {
                inner.pending.insert(newp.clone(), pending);
            }
            inner.nodes.insert(newp.clone(), node);
            ensure_parents_locked(&mut inner, &newp);
            bump_cursor_locked(&mut inner);
            drop(inner);
            if !obj.id.is_empty() {
                let updated = self
                    .store
                    .reattach(&obj, &newp)
                    .map_err(|e| self.note_write_err(e))?;
                if let Some(cur) = self.inner.lock().nodes.get_mut(&newp) {
                    cur.obj = updated;
                }
            }
            return Ok(());
        }
        if inner.dirs.contains(&oldp) {
            if inner.nodes.contains_key(&newp) {
                return Err(VfsError::Exists);
            }
            let files: Vec<String> = inner
                .nodes
                .keys()
                .filter(|f| *f == &oldp || f.starts_with(&format!("{oldp}/")))
                .cloned()
                .collect();
            let dirs: Vec<String> = inner
                .dirs
                .iter()
                .filter(|d| *d == &oldp || d.starts_with(&format!("{oldp}/")))
                .cloned()
                .collect();
            drop(inner);
            for f in files {
                let dest = format!("{newp}{}", f.strip_prefix(&oldp).unwrap_or(""));
                self.rename(&f, &dest)?;
            }
            {
                let mut inner = self.inner.lock();
                for d in dirs {
                    inner.dirs.remove(&d);
                    let nd = format!("{newp}{}", d.strip_prefix(&oldp).unwrap_or(""));
                    inner.dirs.insert(nd);
                }
            }
            let _ = self.trash_placeholder(&oldp);
            return self.mkdir(&newp);
        }
        Err(VfsError::NotFound)
    }

    pub fn setattr_size(&self, p: &str, size: u64) -> Result<()> {
        self.writable()?;
        let p = clean_path(p)?;
        if is_junk(&p) {
            let mut inner = self.inner.lock();
            let data = inner.junk.entry(p).or_default();
            data.resize(size as usize, 0);
            return Ok(());
        }
        self.ensure_staging(&p, size == 0)?;
        let staging = {
            let inner = self.inner.lock();
            inner
                .nodes
                .get(&p)
                .and_then(|n| n.staging.clone())
                .ok_or(VfsError::NotFound)?
        };
        let file = OpenOptions::new()
            .write(true)
            .open(&staging)
            .map_err(|e| VfsError::Message(e.to_string()))?;
        file.set_len(size)
            .map_err(|e| VfsError::Message(e.to_string()))?;
        let (base_id, base_sha) = {
            let mut inner = self.inner.lock();
            if let Some(n) = inner.nodes.get_mut(&p) {
                n.size = size as i64;
                n.mtime = SystemTime::now();
                n.write_gen = n.write_gen.saturating_add(1);
                (n.obj.id.clone(), n.obj.sha256.clone())
            } else {
                return Err(VfsError::NotFound);
            }
        };
        self.schedule_flush(&p, base_id, base_sha);
        Ok(())
    }

    pub fn setattr_mtime(&self, p: &str, mtime: SystemTime) -> Result<()> {
        let p = clean_path(p)?;
        let mut inner = self.inner.lock();
        if let Some(n) = inner.nodes.get_mut(&p) {
            n.mtime = mtime;
            return Ok(());
        }
        if inner.dirs.contains(&p) {
            return Ok(());
        }
        Err(VfsError::NotFound)
    }

    fn staging_path(&self, p: &str) -> PathBuf {
        let sum = hash_bytes(p.as_bytes());
        self.opts.lock().staging_dir.join(&sum[..32])
    }

    fn ensure_staging(&self, p: &str, trunc: bool) -> Result<()> {
        {
            let inner = self.inner.lock();
            if inner
                .nodes
                .get(p)
                .and_then(|n| n.staging.as_ref())
                .is_some()
                && !trunc
            {
                return Ok(());
            }
            if !inner.nodes.contains_key(p) {
                return Err(VfsError::NotFound);
            }
        }
        let staging = self.staging_path(p);
        self.materialize(p, &staging, trunc)?;
        let sidecar = staging.with_file_name(format!(
            "{}.path",
            staging.file_name().and_then(|n| n.to_str()).unwrap_or("")
        ));
        let _ = fs::write(sidecar, p.as_bytes());
        if let Some(n) = self.inner.lock().nodes.get_mut(p) {
            n.staging = Some(staging);
        }
        Ok(())
    }

    fn materialize(&self, p: &str, staging: &Path, trunc: bool) -> Result<()> {
        if trunc {
            fs::write(staging, []).map_err(|e| VfsError::Message(e.to_string()))?;
            return Ok(());
        }
        let node = self
            .inner
            .lock()
            .nodes
            .get(p)
            .cloned()
            .ok_or(VfsError::NotFound)?;
        if node.obj.id.is_empty() || node.obj.size == 0 {
            fs::write(staging, []).map_err(|e| VfsError::Message(e.to_string()))?;
            return Ok(());
        }
        let mut file = File::create(staging).map_err(|e| VfsError::Message(e.to_string()))?;
        let mut off = 0u64;
        let block = self.opts.lock().block_size;
        let mut buf = vec![0u8; block as usize];
        while off < node.obj.size as u64 {
            let n = self.read_remote_at(&node.obj, &mut buf, off)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .map_err(|e| VfsError::Message(e.to_string()))?;
            off += n as u64;
        }
        Ok(())
    }

    pub(crate) fn read_remote_at(
        &self,
        obj: &VfsObject,
        dest: &mut [u8],
        off: u64,
    ) -> Result<usize> {
        if obj.id.is_empty() || obj.size == 0 || off >= obj.size as u64 {
            return Ok(0);
        }
        let block_size = self.cache.block_size();
        let mut written = 0usize;
        while written < dest.len() && off + (written as u64) < obj.size as u64 {
            let pos = off + written as u64;
            let block = pos / block_size;
            let block_off = (pos % block_size) as usize;
            let data = if let Some(hit) = self.cache.get(&obj.id, block) {
                hit
            } else {
                let start = block * block_size;
                let mut length = block_size;
                if start + length > obj.size as u64 {
                    length = obj.size as u64 - start;
                }
                let fetched = self.store.read_range(obj, start, length)?;
                self.cache.put(&obj.id, block, &fetched);
                fetched
            };
            if block_off >= data.len() {
                break;
            }
            let n = (data.len() - block_off).min(dest.len() - written);
            dest[written..written + n].copy_from_slice(&data[block_off..block_off + n]);
            written += n;
            if n == 0 {
                break;
            }
        }
        Ok(written)
    }

    pub fn open_handle(self: &Arc<Self>, p: &str, flags: OpenFlags) -> Result<Handle> {
        let p = clean_path(p)?;
        if p.is_empty() {
            return Err(VfsError::IsDir);
        }
        if flags.write {
            self.writable()?;
        }
        if is_reserved(&p) {
            return Err(VfsError::NotFound);
        }
        if is_junk(&p) {
            return self.open_junk(&p, flags);
        }
        {
            let mut inner = self.inner.lock();
            if inner.dirs.contains(&p) && !inner.nodes.contains_key(&p) {
                return Err(VfsError::IsDir);
            }
            if !inner.nodes.contains_key(&p) {
                if !flags.create {
                    return Err(VfsError::NotFound);
                }
                inner.nodes.insert(
                    p.clone(),
                    Node {
                        path: p.clone(),
                        obj: VfsObject {
                            id: String::new(),
                            path: p.clone(),
                            sha256: String::new(),
                            size: 0,
                            mtime: SystemTime::now(),
                        },
                        staging: None,
                        size: 0,
                        mtime: SystemTime::now(),
                        write_gen: 0,
                    },
                );
                ensure_parents_locked(&mut inner, &p);
            }
        }
        let (base_id, base_sha, need_stage) = {
            let inner = self.inner.lock();
            let n = inner.nodes.get(&p).ok_or(VfsError::NotFound)?;
            (
                n.obj.id.clone(),
                n.obj.sha256.clone(),
                flags.write || n.staging.is_some(),
            )
        };
        let mut handle = Handle {
            fs: Arc::clone(self),
            path: p.clone(),
            file: None,
            writable: flags.write,
            base_id,
            base_sha,
            closed: false,
            junk: false,
        };
        if !need_stage {
            return Ok(handle);
        }
        self.ensure_staging(&p, flags.truncate)?;
        let staging = self
            .inner
            .lock()
            .nodes
            .get(&p)
            .and_then(|n| n.staging.clone())
            .ok_or(VfsError::NotFound)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(flags.truncate)
            .open(&staging)
            .map_err(|e| VfsError::Message(e.to_string()))?;
        if flags.truncate {
            if let Some(n) = self.inner.lock().nodes.get_mut(&p) {
                n.size = 0;
            }
        }
        handle.file = Some(file);
        Ok(handle)
    }

    fn open_junk(self: &Arc<Self>, p: &str, flags: OpenFlags) -> Result<Handle> {
        {
            let mut inner = self.inner.lock();
            if !inner.junk.contains_key(p) {
                if !flags.create {
                    return Err(VfsError::NotFound);
                }
                inner.junk.insert(p.to_string(), Vec::new());
            }
            if flags.truncate {
                inner.junk.insert(p.to_string(), Vec::new());
            }
        }
        let staging = self.staging_path(&format!("junk:{p}"));
        let data = self.inner.lock().junk.get(p).cloned().unwrap_or_default();
        fs::write(&staging, &data).map_err(|e| VfsError::Message(e.to_string()))?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&staging)
            .map_err(|e| VfsError::Message(e.to_string()))?;
        Ok(Handle {
            fs: Arc::clone(self),
            path: p.to_string(),
            file: Some(file),
            writable: flags.write,
            base_id: String::new(),
            base_sha: String::new(),
            closed: false,
            junk: true,
        })
    }

    pub fn read_file(&self, p: &str) -> Result<Vec<u8>> {
        let info = self.stat(p)?;
        if info.dir {
            return Err(VfsError::IsDir);
        }
        let mut buf = vec![0u8; info.size.max(0) as usize];
        if is_junk(p) {
            let data = self.inner.lock().junk.get(&clean_path(p)?).cloned();
            return data.ok_or(VfsError::NotFound);
        }
        let inner = self.inner.lock();
        let n = inner.nodes.get(&clean_path(p)?).ok_or(VfsError::NotFound)?;
        if let Some(staging) = &n.staging {
            return fs::read(staging).map_err(|e| VfsError::Message(e.to_string()));
        }
        let obj = n.obj.clone();
        drop(inner);
        let mut off = 0usize;
        while off < buf.len() {
            let nread = self.read_remote_at(&obj, &mut buf[off..], off as u64)?;
            if nread == 0 {
                break;
            }
            off += nread;
        }
        buf.truncate(off);
        Ok(buf)
    }

    pub fn write_file(self: &Arc<Self>, p: &str, data: &[u8]) -> Result<()> {
        let mut h = self.open_handle(
            p,
            OpenFlags {
                read: true,
                write: true,
                create: true,
                truncate: true,
                append: false,
            },
        )?;
        h.write_at(data, 0)?;
        h.close()?;
        self.flush_now(p)
    }

    fn unique_conflict(&self, p: &str) -> String {
        let day = chrono::Utc::now().format("%Y-%m-%d").to_string();
        let dir = parent_path(p).to_string();
        let name = base_name(p).to_string();
        let device = self.opts.lock().device.clone();
        for i in 1..100 {
            let cand = join_path(&dir, &conflict_name(&name, &device, &day, i));
            if !self.inner.lock().nodes.contains_key(&cand) {
                return cand;
            }
        }
        join_path(&dir, &conflict_name(&name, &device, &day, 100))
    }

    fn lookup_remote(&self, remote: &str) -> Result<VfsObject> {
        for obj in self.store.list()? {
            if obj.path == remote {
                return Ok(obj);
            }
        }
        Err(VfsError::NotFound)
    }

    pub fn schedule_flush(&self, p: &str, base_id: String, base_sha: String) {
        let debounce = self.opts.lock().debounce;
        let mut inner = self.inner.lock();
        inner.pending.insert(
            p.to_string(),
            Pending {
                base_id,
                base_sha,
                due: SystemTime::now() + debounce,
                attempts: 0,
            },
        );
    }

    pub fn flush_due(&self) -> Result<()> {
        let due: Vec<String> = {
            let inner = self.inner.lock();
            let now = SystemTime::now();
            inner
                .pending
                .iter()
                .filter(|(_, p)| p.due <= now)
                .map(|(k, _)| k.clone())
                .collect()
        };
        let mut first = None;
        for p in due {
            if let Err(err) = self.flush_now(&p) {
                tessera_model::log_line(&format!("Drive could not save a file: {err}"));
                self.backoff_pending(&p);
                if first.is_none() {
                    first = Some(err);
                }
            }
        }
        if let Some(err) = first {
            return Err(err);
        }
        Ok(())
    }

    fn backoff_pending(&self, p: &str) {
        let mut inner = self.inner.lock();
        if let Some(pending) = inner.pending.get_mut(p) {
            pending.attempts = pending.attempts.saturating_add(1);
            let shift = pending.attempts.min(6);
            let delay = Duration::from_millis(400u64.saturating_mul(1 << shift).min(30_000));
            pending.due = SystemTime::now() + delay;
        }
    }

    pub fn catalog_cursor(&self) -> u64 {
        self.inner.lock().cursor
    }

    pub fn changes_since(&self, cursor: u64) -> ChangeSet {
        let inner = self.inner.lock();
        if cursor < inner.log_floor {
            return ChangeSet {
                cursor: inner.cursor,
                updated: Vec::new(),
                deleted: Vec::new(),
                expired: true,
            };
        }
        let mut updated = Vec::new();
        let mut deleted = Vec::new();
        let mut seen_updated = HashSet::new();
        let mut seen_deleted = HashSet::new();
        for batch in &inner.change_log {
            if batch.cursor <= cursor {
                continue;
            }
            for info in &batch.updated {
                if seen_updated.insert(info.path.clone()) {
                    updated.push(info.clone());
                } else if let Some(existing) = updated.iter_mut().find(|row| row.path == info.path)
                {
                    *existing = info.clone();
                }
                seen_deleted.remove(&crate::macos_proto::item_identifier(
                    &info.object_id,
                    &info.path,
                    info.dir,
                ));
            }
            for id in &batch.deleted {
                if seen_deleted.insert(id.clone()) {
                    deleted.push(id.clone());
                }
                updated.retain(|info| {
                    crate::macos_proto::item_identifier(&info.object_id, &info.path, info.dir)
                        != *id
                });
            }
        }
        ChangeSet {
            cursor: inner.cursor,
            updated,
            deleted,
            expired: false,
        }
    }

    pub fn flush_now(&self, p: &str) -> Result<()> {
        let p = clean_path(p)?;
        self.flush_path(&p)
    }

    fn flush_path(&self, p: &str) -> Result<()> {
        let bound = self.opts.lock().queue_bound as u64;
        while self.queue_inflight.load(Ordering::SeqCst) >= bound {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.queue_inflight.fetch_add(1, Ordering::SeqCst);
        let result = self.flush_path_inner(p);
        self.queue_inflight.fetch_sub(1, Ordering::SeqCst);
        result
    }

    fn flush_path_inner(&self, p: &str) -> Result<()> {
        let path_lock = self.lock_path(p);
        let _guard = path_lock.lock();
        let (staging, mut base_id, mut base_sha, write_gen) = {
            let mut inner = self.inner.lock();
            let Some(n) = inner.nodes.get(p) else {
                inner.pending.remove(p);
                return Ok(());
            };
            let Some(staging) = n.staging.clone() else {
                inner.pending.remove(p);
                return Ok(());
            };
            let mut base_id = n.obj.id.clone();
            let mut base_sha = n.obj.sha256.clone();
            if let Some(pending) = inner.pending.get(p) {
                if !pending.base_id.is_empty() {
                    base_id = pending.base_id.clone();
                    base_sha = pending.base_sha.clone();
                }
            }
            (staging, base_id, base_sha, n.write_gen)
        };
        let _ = (&mut base_id, &mut base_sha);
        let data = fs::read(&staging).map_err(|e| VfsError::Message(e.to_string()))?;
        let sum = hash_bytes(&data);
        if !base_sha.is_empty() && sum == base_sha {
            let mut inner = self.inner.lock();
            let advanced = inner
                .nodes
                .get(p)
                .map(|n| n.write_gen != write_gen)
                .unwrap_or(false);
            if advanced {
                if let Some(pending) = inner.pending.get_mut(p) {
                    pending.due = SystemTime::now();
                } else {
                    inner.pending.insert(
                        p.to_string(),
                        Pending {
                            base_id: base_id.clone(),
                            base_sha: base_sha.clone(),
                            due: SystemTime::now(),
                            attempts: 0,
                        },
                    );
                }
                return Ok(());
            }
            if let Some(n) = inner.nodes.get_mut(p) {
                n.staging = None;
                n.size = data.len() as i64;
            }
            inner.pending.remove(p);
            drop(inner);
            let _ = fs::remove_file(&staging);
            let _ = fs::remove_file(sidecar_for(&staging));
            return Ok(());
        }
        let mut dest = p.to_string();
        let live_before = if !base_id.is_empty() {
            self.lookup_remote(p).ok()
        } else {
            None
        };
        if let Some(live) = live_before.as_ref() {
            if live.id != base_id && live.sha256 != sum {
                dest = self.unique_conflict(p);
            }
        }
        let timeout = self.opts.lock().upload_timeout;
        let started = SystemTime::now();
        let obj = loop {
            match self.store.upload(&dest, &data, SystemTime::now()) {
                Ok(obj) => break obj,
                Err(err) => {
                    let mapped = self.note_write_err(err);
                    if matches!(mapped, VfsError::LowBalance) {
                        return Err(mapped);
                    }
                    if started.elapsed().unwrap_or_default() > timeout {
                        return Err(mapped);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        };
        let live_after = if dest != p {
            self.lookup_remote(p).ok()
        } else {
            None
        };
        {
            let mut inner = self.inner.lock();
            let advanced = inner
                .nodes
                .get(p)
                .map(|n| n.write_gen != write_gen)
                .unwrap_or(false);
            if dest == p {
                if advanced {
                    if let Some(n) = inner.nodes.get_mut(p) {
                        n.obj = obj;
                    }
                    let (next_id, next_sha) = inner
                        .nodes
                        .get(p)
                        .map(|n| (n.obj.id.clone(), n.obj.sha256.clone()))
                        .unwrap_or_default();
                    inner.pending.insert(
                        p.to_string(),
                        Pending {
                            base_id: next_id,
                            base_sha: next_sha,
                            due: SystemTime::now(),
                            attempts: 0,
                        },
                    );
                    return Ok(());
                }
                inner.nodes.insert(
                    p.to_string(),
                    Node {
                        path: p.to_string(),
                        size: obj.size,
                        mtime: obj.mtime,
                        obj,
                        staging: None,
                        write_gen,
                    },
                );
            } else {
                inner.nodes.insert(
                    dest.clone(),
                    Node {
                        path: dest.clone(),
                        size: obj.size,
                        mtime: obj.mtime,
                        obj,
                        staging: None,
                        write_gen: 0,
                    },
                );
                ensure_parents_locked(&mut inner, &dest);
                if let Some(live) = live_after {
                    inner.nodes.insert(
                        p.to_string(),
                        Node {
                            path: p.to_string(),
                            size: live.size,
                            mtime: live.mtime,
                            obj: live,
                            staging: None,
                            write_gen: 0,
                        },
                    );
                }
            }
            inner.pending.remove(p);
            bump_cursor_locked(&mut inner);
        }
        let _ = fs::remove_file(&staging);
        let _ = fs::remove_file(sidecar_for(&staging));
        if !base_id.is_empty() {
            self.cache.invalidate(&base_id);
        }
        Ok(())
    }

    /// Upload every staged write, then stop. Staged bytes stay on disk until
    /// the upload finishes, so unmount does not drop a save.
    pub fn close(&self) -> Result<()> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.flush_thread.lock().take() {
            let _ = handle.join();
        }
        {
            let mut inner = self.inner.lock();
            if inner.closed {
                return Ok(());
            }
            inner.closed = true;
        }
        let pending: Vec<String> = self.inner.lock().pending.keys().cloned().collect();
        let staged: Vec<String> = self
            .inner
            .lock()
            .nodes
            .iter()
            .filter(|(_, n)| n.staging.is_some())
            .map(|(p, _)| p.clone())
            .collect();
        let mut first = None;
        for p in pending.into_iter().chain(staged) {
            if let Err(err) = self.flush_path(&p) {
                if first.is_none() {
                    first = Some(err);
                }
            }
        }
        if !self.opts.lock().persist_cache {
            let _ = self.cache.wipe();
        }
        if let Some(err) = first {
            return Err(err);
        }
        Ok(())
    }
}

fn disambiguate_remote_objects(objs: Vec<VfsObject>) -> Vec<VfsObject> {
    if !case_insensitive_drive() {
        return objs;
    }
    let paths: Vec<String> = objs.iter().map(|obj| obj.path.clone()).collect();
    let mapped = crate::path::disambiguate_case_collisions(&paths);
    objs.into_iter()
        .zip(mapped)
        .map(|(mut obj, (from, to))| {
            if from != to {
                tessera_model::log_line(&format!(
                    "Drive kept both files that differ only by letter case: {from} and {to}"
                ));
                obj.path = to;
            }
            obj
        })
        .collect()
}

fn mtime_ms(mtime: SystemTime) -> u128 {
    mtime
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn live_snapshot_locked(inner: &Inner) -> HashMap<String, SnapItem> {
    let mut live = HashMap::new();
    for (path, node) in &inner.nodes {
        live.insert(
            path.clone(),
            SnapItem {
                object_id: node.obj.id.clone(),
                size: node.size,
                sha256: node.obj.sha256.clone(),
                mtime_ms: mtime_ms(node.mtime),
                dir: false,
            },
        );
    }
    for dir in &inner.dirs {
        if dir.is_empty() || live.contains_key(dir) {
            continue;
        }
        live.insert(
            dir.clone(),
            SnapItem {
                object_id: String::new(),
                size: 0,
                sha256: String::new(),
                mtime_ms: 0,
                dir: true,
            },
        );
    }
    live
}

fn record_changes_locked(inner: &mut Inner) {
    let live = live_snapshot_locked(inner);
    let mut updated = Vec::new();
    let mut deleted = Vec::new();
    for (path, item) in &live {
        if inner.snapshot.get(path) != Some(item) {
            if let Ok(info) = stat_locked(inner, path) {
                updated.push(info);
            }
        }
    }
    for (path, previous) in &inner.snapshot {
        if !live.contains_key(path) {
            deleted.push(crate::macos_proto::item_identifier(
                &previous.object_id,
                path,
                previous.dir,
            ));
        }
    }
    inner.snapshot = live;
    if updated.is_empty() && deleted.is_empty() {
        return;
    }
    inner.change_log.push(ChangeBatch {
        cursor: inner.cursor,
        updated,
        deleted,
    });
    while inner.change_log.len() > CHANGE_LOG_LIMIT {
        if let Some(removed) = inner.change_log.first() {
            inner.log_floor = removed.cursor;
        }
        inner.change_log.remove(0);
    }
}

fn bump_cursor_locked(inner: &mut Inner) {
    inner.cursor = inner.cursor.saturating_add(1);
    record_changes_locked(inner);
}

fn ingest_locked(inner: &mut Inner, obj: VfsObject) {
    if case_insensitive_drive() {
        let key = case_fold_key(&obj.path);
        if inner
            .nodes
            .keys()
            .any(|existing| case_fold_key(existing) == key && existing != &obj.path)
        {
            return;
        }
    }
    if let Some(dir) = dir_from_placeholder(&obj.path) {
        if !dir.is_empty() && !is_reserved(&dir) {
            inner.dirs.insert(dir.clone());
            ensure_parents_locked(inner, &dir);
        }
        return;
    }
    if is_reserved(&obj.path) || is_junk(&obj.path) || obj.path.is_empty() {
        return;
    }
    let path = obj.path.clone();
    inner.nodes.insert(
        path.clone(),
        Node {
            path: path.clone(),
            size: obj.size,
            mtime: obj.mtime,
            staging: None,
            obj,
            write_gen: 0,
        },
    );
    ensure_parents_locked(inner, &path);
}

fn sidecar_for(staging: &Path) -> PathBuf {
    staging.with_file_name(format!(
        "{}.path",
        staging.file_name().and_then(|n| n.to_str()).unwrap_or("")
    ))
}

fn ensure_parents_locked(inner: &mut Inner, p: &str) {
    let mut d = parent_path(p).to_string();
    while !d.is_empty() {
        inner.dirs.insert(d.clone());
        d = parent_path(&d).to_string();
    }
    inner.dirs.insert(String::new());
}

fn dir_has_children_locked(inner: &Inner, p: &str) -> bool {
    let prefix = format!("{p}/");
    inner.dirs.iter().any(|d| d.starts_with(&prefix))
        || inner.nodes.keys().any(|f| f.starts_with(&prefix))
}

fn stat_locked(inner: &Inner, p: &str) -> Result<Info> {
    if p.is_empty() {
        return Ok(Info {
            path: String::new(),
            name: "/".into(),
            dir: true,
            size: 0,
            mtime: SystemTime::now(),
            object_id: String::new(),
            sha256: String::new(),
        });
    }
    if let Some(data) = inner.junk.get(p) {
        return Ok(Info {
            path: p.to_string(),
            name: base_name(p).to_string(),
            dir: false,
            size: data.len() as i64,
            mtime: SystemTime::now(),
            object_id: String::new(),
            sha256: String::new(),
        });
    }
    if let Some(n) = inner.nodes.get(p) {
        return Ok(Info {
            path: p.to_string(),
            name: base_name(p).to_string(),
            dir: false,
            size: n.size,
            mtime: n.mtime,
            object_id: n.obj.id.clone(),
            sha256: n.obj.sha256.clone(),
        });
    }
    if inner.dirs.contains(p) {
        return Ok(Info {
            path: p.to_string(),
            name: base_name(p).to_string(),
            dir: true,
            size: 0,
            mtime: SystemTime::now(),
            object_id: String::new(),
            sha256: String::new(),
        });
    }
    Err(VfsError::NotFound)
}

#[derive(Debug, Clone, Copy)]
pub struct OpenFlags {
    pub read: bool,
    pub write: bool,
    pub create: bool,
    pub truncate: bool,
    pub append: bool,
}

impl OpenFlags {
    pub fn read_only() -> Self {
        Self {
            read: true,
            write: false,
            create: false,
            truncate: false,
            append: false,
        }
    }
}

pub struct Handle {
    fs: Arc<Vfs>,
    path: String,
    file: Option<File>,
    writable: bool,
    base_id: String,
    base_sha: String,
    closed: bool,
    junk: bool,
}

impl Handle {
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn read_at(&mut self, dest: &mut [u8], off: u64) -> Result<usize> {
        if let Some(file) = self.file.as_mut() {
            file.seek(SeekFrom::Start(off))
                .map_err(|e| VfsError::Message(e.to_string()))?;
            return file
                .read(dest)
                .map_err(|e| VfsError::Message(e.to_string()));
        }
        let inner = self.fs.inner.lock();
        let n = inner.nodes.get(&self.path).ok_or(VfsError::NotFound)?;
        if let Some(staging) = &n.staging {
            let mut file = File::open(staging).map_err(|e| VfsError::Message(e.to_string()))?;
            file.seek(SeekFrom::Start(off))
                .map_err(|e| VfsError::Message(e.to_string()))?;
            return file
                .read(dest)
                .map_err(|e| VfsError::Message(e.to_string()));
        }
        let obj = n.obj.clone();
        drop(inner);
        self.fs.read_remote_at(&obj, dest, off)
    }

    pub fn write_at(&mut self, data: &[u8], off: u64) -> Result<usize> {
        if !self.writable {
            return Err(VfsError::ReadOnly);
        }
        let file = self.file.as_mut().ok_or(VfsError::ReadOnly)?;
        file.seek(SeekFrom::Start(off))
            .map_err(|e| VfsError::Message(e.to_string()))?;
        file.write_all(data)
            .map_err(|e| VfsError::Message(e.to_string()))?;
        self.touch_size()?;
        Ok(data.len())
    }

    pub fn truncate(&mut self, size: u64) -> Result<()> {
        if !self.writable {
            return Err(VfsError::ReadOnly);
        }
        let file = self.file.as_mut().ok_or(VfsError::ReadOnly)?;
        file.set_len(size)
            .map_err(|e| VfsError::Message(e.to_string()))?;
        self.touch_size()
    }

    /// Persist staged bytes without closing the handle. FUSE `flush` uses this.
    pub fn sync(&mut self) -> Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.sync_all()
                .map_err(|e| VfsError::Message(e.to_string()))?;
        }
        Ok(())
    }

    fn touch_size(&mut self) -> Result<()> {
        let Some(file) = self.file.as_ref() else {
            return Ok(());
        };
        let size = file
            .metadata()
            .map_err(|e| VfsError::Message(e.to_string()))?
            .len() as i64;
        if self.junk {
            return Ok(());
        }
        if let Some(n) = self.fs.inner.lock().nodes.get_mut(&self.path) {
            n.size = size;
            n.mtime = SystemTime::now();
            n.write_gen = n.write_gen.saturating_add(1);
        }
        Ok(())
    }

    pub fn close(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        if let Some(mut file) = self.file.take() {
            let _ = file.sync_all();
            if self.junk {
                let mut data = Vec::new();
                let _ = file.seek(SeekFrom::Start(0));
                let _ = file.read_to_end(&mut data);
                self.fs.inner.lock().junk.insert(self.path.clone(), data);
                return Ok(());
            }
            drop(file);
            if self.writable {
                self.fs
                    .schedule_flush(&self.path, self.base_id.clone(), self.base_sha.clone());
            }
        }
        Ok(())
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
