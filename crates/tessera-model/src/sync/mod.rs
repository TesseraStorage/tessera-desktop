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
