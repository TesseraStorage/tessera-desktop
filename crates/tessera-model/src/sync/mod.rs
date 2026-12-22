//! Folder sync for Tessera Desktop.
//!
//! The planner matches `tessera-cli` `docs/SYNC_SPEC.md` so a folder kept in
//! sync here behaves the same way as `tessera sync`.

mod engine;
mod ignore;
pub(crate) mod paths;
mod persist;
mod scenarios;
mod state;
mod store;
mod supervisor;
mod trash;
mod watch;

pub use engine::LOW_BALANCE_PAUSE;
pub use supervisor::{SyncConflict, SyncMode, SyncRoot, SyncRootStatus, SyncSupervisor};

/// Transfer-row id for a folder-sync upload or download.
///
/// `local_rel_path` is the path inside the synced folder, matching
/// `SyncTransfer.path`, not the remote path with its prefix.
pub(crate) fn sync_transfer_job_id(root_id: &str, local_rel_path: &str) -> String {
    format!("sync-{root_id}-{}", job_token(local_rel_path))
}

fn job_token(path: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hex::encode(hasher.finalize())[..16].to_string()
}
