//! Catalog, transfer queue, and video streaming for Tessera Desktop.
//!
//! The database in [`db`] is the single local record of files (remote path,
//! content hash, version, and local path when this machine has the bytes).
//! [`engine`] uploads and downloads through [`store::ObjectStore`]. Folder
//! sync lives in [`sync`] and uses the same store. See `docs/ARCHITECTURE.md`.

pub mod auth;
pub mod auth_wait;
pub mod balance;
pub mod cache;
pub mod catalog;
pub mod db;
pub mod engine;
pub mod log;
pub mod media;
pub mod metadata;
pub mod mp4;
pub mod optimize;
pub mod pack;
pub mod paths;
pub mod pause;
pub mod prefetch;
pub mod process;
pub mod range_math;
pub mod server;
pub mod source;
pub mod store;
pub mod sync;
pub mod walk;

pub use auth::{AuthError, Phase, Session};
pub use auth_wait::{
    attempt_timeout, auth_diagnostic_line, auth_diagnostics, note_auth_failure, pause_before_next,
    retry_auth, AuthDeadline, AuthPace, AUTH_ATTEMPT_TIMEOUT, AUTH_BUDGET,
};
pub use balance::{
    format_account_balance, format_bytes, format_usd, gate_from_account, TransferGate,
};
pub use cache::SlabCache;
pub use catalog::{BrowseEntry, EntryKind, ObjectKind, ObjectRecord, Selection, SortKey};
pub use db::Database;
pub use engine::{BulkProgress, BulkReport, BulkTick, Engine, EngineError};
pub use log::{init_log, log_line, log_path, read_log_text};
pub use media::{media_kind, MediaKind};
pub use pause::PauseGate;
pub use server::StreamServer;
pub use source::{MemorySource, RangeSource};
pub use store::{
    auth_failure_is_transient, plain_window_error, BUSY_MESSAGE, REJECTED_MESSAGE,
    UNREACHABLE_MESSAGE,
};
pub use optimize::{
    apply_optimize_plan, balance_covers, build_optimize_plan, newest_layouts_by_path, payback_phrase,
    uploads_allowed_for_optimize, OptimizeApplyOutcome, OptimizePlan, OptimizeRates,
};
pub use pack::{is_packable, plan_optimize_batches, plan_upload_batches, UploadBatch};
pub use store::{
    CatalogPage, CatalogProgress, ObjectLayout, ObjectStore, PackedFile, SlabSlice, StoreError,
};
pub use sync::{
    SyncConflict, SyncMode, SyncRoot, SyncRootStatus, SyncSupervisor, LOW_BALANCE_PAUSE,
};
