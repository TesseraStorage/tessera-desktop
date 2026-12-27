//! Tauri shell. Account calls match the CLI. File transfers go through the
//! shared engine and the local database. Folder sync runs in the background
//! after sign-in.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use tessera_billing::{
    choose_username, normalize_display_name, username_after_edit, username_rejection,
    BillingClient, ACCOUNT_PAGE,
};
use tessera_client::{
    clear_keychain_within, connect_sdk_until, jpeg_from_image, jpeg_from_video,
    load_keychain_within, login_with_phrase, save_keychain_within, signup, SavedSession, SdkStore,
    KEYCHAIN_LOAD_TIMEOUT, KEYCHAIN_SAVE_FAILED, KEYCHAIN_UNAVAILABLE,
};
use tessera_model::catalog::{self, BrowseEntry, Selection, SortKey};
use tessera_model::db::{Job as TransferJob, JobStatus};
use tessera_model::media::{self, MediaKind};
use tessera_model::ObjectStore;
use tessera_model::{auth_diagnostics, plain_window_error, AuthDeadline};
use tessera_model::{
    gate_from_account, BulkProgress, Database, Engine, EngineError, ObjectKind, ObjectRecord,
    Session, StreamServer, SyncSupervisor, TransferGate,
};
use tessera_storage::generate_recovery_phrase;
use tessera_vfs::{CatalogStore, DrivePhase, DriveSupervisor};
use tokio_util::sync::CancellationToken;

mod app_menu;
mod updates;

static APP: OnceLock<AppHandle> = OnceLock::new();

struct Desktop {
    root: PathBuf,
    db: Arc<Database>,
    engine: Mutex<Option<Arc<Engine>>>,
    store: Mutex<Option<Arc<SdkStore>>>,
    billing: Mutex<BillingClient>,
    session: Mutex<Session>,
    stream: Mutex<Option<Arc<StreamServer>>>,
    ffmpeg: Mutex<Option<PathBuf>>,
    /// Name chosen at signup on this computer. Another computer reads the name from the account profile.
    display_name: Mutex<String>,
    /// The name this computer showed before the latest username save.
    /// A profile read that still has this older name does not replace the save.
    name_replaced: Mutex<Option<String>>,
    sync: Arc<SyncSupervisor>,
    drive: Arc<DriveSupervisor>,
    optimize_running: Mutex<bool>,
    optimize_cancel: Mutex<Option<CancellationToken>>,
    session_epoch: AtomicU64,
    session_lock: tokio::sync::Mutex<()>,
    pending_signup: Mutex<Option<SavedSession>>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PhaseDto {
    SignedOut {
        #[serde(skip_serializing_if = "Option::is_none")]
        notice: Option<String>,
    },
    Confirming {
        words: Vec<String>,
    },
    SignedIn {
        account_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        notice: Option<String>,
    },
}

#[derive(Serialize)]
struct AccountDto {
    billing_id: String,
    status: String,
    balance_display: String,
    gate: GateDto,
    /// Billed storage, in bytes. Whole blocks, matching the account page.
    stored_bytes: Option<u64>,
    /// Size of the files themselves, before redundancy.
    raw_bytes: Option<u64>,
    /// Size on the network, including redundancy.
    network_bytes: Option<u64>,
    /// Daily storage charge, as the account service reported it.
    storage_daily_usd: String,
    /// Days the balance covers at the current storage rate. The window shows this as time left.
    days_left: Option<f64>,
    /// The account service's own sentence, when it sent one.
    standing: Option<String>,
    /// Name chosen at signup, when one was picked. Empty means show the account id.
    username: String,
    /// Exact balance text used for cost checks. The window still shows `balance_display`.
    balance_usd: String,
}

#[derive(Serialize, Clone)]
struct GateDto {
    can_upload: bool,
    can_download: bool,
    top_up_required: bool,
    summary: String,
    uploads_line: String,
}

#[derive(Serialize)]
struct JobDto {
    id: String,
    direction: String,
    remote_path: String,
    bytes_done: i64,
    bytes_total: i64,
    status: String,
    error: Option<String>,
}

#[derive(Serialize)]
struct BulkReportDto {
    failed: Vec<String>,
    done: u32,
    total: u32,
}

#[derive(Clone, Serialize)]
struct BulkTickDto {
    key: String,
    removed: bool,
    done: u32,
    total: u32,
}

fn plain_failure(err: EngineError, fallback: &str) -> String {
    match err {
        EngineError::Blocked(message) => message,
        EngineError::NotFound(_) => "That item is no longer there.".into(),
        _ => fallback.to_string(),
    }
}

fn emit_tick(app: &AppHandle, event: &str, tick: tessera_model::BulkTick) {
    let _ = app.emit(
        event,
        BulkTickDto {
            key: tick.key,
            removed: tick.removed,
            done: tick.done,
            total: tick.total,
        },
    );
}

fn report_dto(report: tessera_model::BulkReport) -> BulkReportDto {
    BulkReportDto {
        failed: report.failed,
        done: report.done,
        total: report.total,
    }
}

#[derive(Serialize)]
struct PlayDto {
    url: String,
    native: bool,
    name: String,
    duration_s: Option<f64>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Settings {
    theme: String,
    thumbnails: String,
    #[serde(default = "default_parallel")]
    parallel: u32,
    /// Whether selecting one file shows the details panel. Remembered across launches.
    #[serde(default = "default_details")]
    details: bool,
    /// Keep the app running after the window is closed.
    #[serde(default)]
    keep_running: bool,
    /// Open Tessera when this computer starts.
    #[serde(default)]
    start_at_login: bool,
}

fn default_parallel() -> u32 {
    3
}

fn default_details() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            thumbnails: "remote".into(),
            parallel: default_parallel(),
            details: default_details(),
            keep_running: false,
            start_at_login: false,
        }
    }
}

impl Desktop {
    fn open() -> Result<Self, String> {
        let root = dirs::data_dir().ok_or("no data directory")?.join("Tessera");
        fs::create_dir_all(root.join("cache")).map_err(ui_err)?;
        tessera_model::init_log(&root);
        let db = Arc::new(Database::open(&root.join("library.db")).map_err(ui_err)?);
        let sync = SyncSupervisor::new(Arc::clone(&db), machine_name());
        let drive = Arc::new(DriveSupervisor::new(root.clone()));
        Ok(Self {
            root,
            db,
            engine: Mutex::new(None),
            store: Mutex::new(None),
            billing: Mutex::new(BillingClient::from_env()),
            session: Mutex::new(Session::new()),
            stream: Mutex::new(None),
            ffmpeg: Mutex::new(find_ffmpeg()),
            display_name: Mutex::new(String::new()),
            name_replaced: Mutex::new(None),
            sync,
            drive,
            optimize_running: Mutex::new(false),
            optimize_cancel: Mutex::new(None),
            session_epoch: AtomicU64::new(0),
            session_lock: tokio::sync::Mutex::new(()),
            pending_signup: Mutex::new(None),
        })
    }

    fn stop_optimize(&self) {
        if let Some(cancel) = self
            .optimize_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            cancel.cancel();
        }
        for _ in 0..200 {
            if !*self
                .optimize_running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if let Ok(engine) = self.engine() {
            engine.set_hold_uploads(false);
        }
        self.sync.set_hold(false);
    }

    async fn ensure_stream(&self) -> Result<(), String> {
        if self
            .stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            return Ok(());
        }
        let cache = Arc::new(
            tessera_model::SlabCache::new(
                self.root.join("cache").join("stream"),
                256 * 1024 * 1024,
                2 * 1024 * 1024 * 1024,
            )
            .map_err(ui_err)?,
        );
        let ffmpeg = self
            .ffmpeg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let server = Arc::new(StreamServer::start(cache, ffmpeg).await.map_err(ui_err)?);
        *self.stream.lock().unwrap_or_else(|e| e.into_inner()) = Some(server);
        Ok(())
    }

    fn phase(&self) -> PhaseDto {
        match self
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .phase()
        {
            tessera_model::Phase::SignedOut => PhaseDto::SignedOut { notice: None },
            tessera_model::Phase::Confirming { words } => PhaseDto::Confirming {
                words: words.clone(),
            },
            tessera_model::Phase::SignedIn { account_id, .. } => PhaseDto::SignedIn {
                account_id: account_id.clone(),
                notice: None,
            },
        }
    }

    fn phase_noting(&self, notice: Option<String>) -> PhaseDto {
        match self.phase() {
            PhaseDto::SignedIn { account_id, .. } => PhaseDto::SignedIn { account_id, notice },
            other => other,
        }
    }

    fn engine(&self) -> Result<Arc<Engine>, String> {
        self.engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "Not signed in".into())
    }

    async fn restore_if_needed(&self) -> Result<(), String> {
        let _guard = self.session_lock.lock().await;
        if self
            .engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            return Ok(());
        }
        let Some(saved) = load_keychain_within(KEYCHAIN_LOAD_TIMEOUT).await? else {
            return Ok(());
        };
        self.attach(&saved, &AuthDeadline::login()).await
    }

    async fn attach(&self, saved: &SavedSession, deadline: &AuthDeadline) -> Result<(), String> {
        let epoch = self.session_epoch.load(Ordering::SeqCst);
        self.billing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_agent_key(saved.api_key.clone());
        self.billing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bind_deadline(deadline.clone());
        let connected = connect_sdk_until(
            &saved.app_id,
            &saved.app_key,
            &tessera_client::indexer_url(),
            deadline,
        )
        .await;
        let account_now = if connected.is_ok() {
            let billing = self
                .billing
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            billing.account().await.ok()
        } else {
            None
        };
        self.billing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear_deadline();
        let sdk = connected.map_err(ui_err)?;
        let store = Arc::new(SdkStore::with_isolated_uploads(
            sdk,
            saved.app_id.clone(),
            saved.app_key,
        ));
        let engine = Engine::new(Arc::clone(&self.db), store.clone(), machine_name());
        engine.set_parallel(self.read_settings().parallel);
        let billing = self
            .billing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(account) = account_now {
            let gate = gate_from_account(&account);
            engine.set_gate(gate.clone());
            self.sync.set_gate(gate);
        }
        let billing_for_gate = billing.clone();
        engine.set_gate_refresh(move || {
            let billing = billing_for_gate.clone();
            async move {
                match billing.account_once().await {
                    Ok(account) => Some(gate_from_account(&account)),
                    Err(_) => None,
                }
            }
        });
        if self.session_epoch.load(Ordering::SeqCst) != epoch {
            engine.stop();
            return Err("Sign in again.".into());
        }
        let previous = self.db.meta("account_id").ok().flatten();
        let has_local = self
            .db
            .objects()
            .map(|rows| !rows.is_empty())
            .unwrap_or(false)
            || self.db.sync_root_count().unwrap_or(0) > 0;
        if should_clear_local_account_data(previous.as_deref(), &saved.account_id, has_local) {
            let _ = self.db.clear_user_data();
        }
        let _ = self.db.set_meta("account_id", &saved.account_id);
        engine.start();
        if let Some(app) = APP.get() {
            let app = app.clone();
            engine.set_catalog_progress(Arc::new(move |tick| {
                let done = tick.done;
                let _ = app.emit("catalog-progress", tick);
                if done {
                    refresh_mounted_drive(&app);
                }
            }));
        }
        // The file list can be large. Show the window from the catalog already
        // on disk, and catch up in the background. Folder sync waits for this
        // listing instead of starting a second full read.
        let gate_gen = self.db.catalog_gate().begin();
        let refresher = Arc::clone(&engine);
        let catalog_db = Arc::clone(&self.db);
        tokio::spawn(async move {
            let _ = refresher.refresh().await;
            catalog_db.catalog_gate().end(gate_gen);
        });
        self.sync.attach_store(store.clone());
        self.sync.start();
        let catalog = CatalogStore::new(
            Arc::clone(&self.db),
            store.clone(),
            tokio::runtime::Handle::current(),
            self.root.join("drive-staging"),
        );
        self.drive.restore_unsynced(&saved.account_id);
        self.drive.set_store(Arc::new(catalog));
        *self.store.lock().unwrap_or_else(|e| e.into_inner()) = Some(store);
        *self.engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&engine));
        *self.display_name.lock().unwrap_or_else(|e| e.into_inner()) = saved.display_name.clone();
        *self.name_replaced.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if self.session_epoch.load(Ordering::SeqCst) != epoch {
            self.sync.stop();
            self.sync.detach_store();
            engine.stop();
            *self.engine.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err("Sign in again.".into());
        }
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mark_signed_in(saved.account_id.clone(), saved.app_id.clone());
        Ok(())
    }

    fn logout_local(&self) -> Option<String> {
        self.session_epoch.fetch_add(1, Ordering::SeqCst);
        self.stop_optimize();
        let account_id = match self
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .phase()
        {
            tessera_model::Phase::SignedIn { account_id, .. } => account_id.clone(),
            _ => String::new(),
        };
        let flush = self.drive.disable();
        let leftover = self.drive.staging_has_unsynced();
        let notice = if flush.is_err() || leftover {
            if let Err(err) = flush {
                tessera_model::log_line(&format!(
                    "Drive could not finish saving before sign-out: {err}"
                ));
            }
            let _ = self.drive.preserve_unsynced(&account_id);
            self.drive.wipe_cache_only();
            Some("Some Drive files could not be saved before sign-out. Those files were kept on this computer.".into())
        } else {
            self.drive.wipe_local_dirs();
            None
        };
        self.drive.clear_store();
        self.sync.stop();
        self.sync.detach_store();
        self.sync.clear_statuses();
        if let Some(engine) = self.engine.lock().unwrap_or_else(|e| e.into_inner()).take() {
            engine.stop();
        }
        self.db.catalog_gate().reset();
        if let Some(stream) = self.stream.lock().unwrap_or_else(|e| e.into_inner()).take() {
            stream.stop();
        }
        *self.store.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.billing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_agent_key("");
        self.display_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self.name_replaced.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .pending_signup
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .logout();
        let _ = fs::remove_dir_all(self.root.join("cache"));
        let _ = fs::create_dir_all(self.root.join("cache"));
        notice
    }

    fn shutdown_background(&self) {
        self.stop_optimize();
        let _ = self.drive.disable();
        self.sync.stop();
    }

    fn read_settings(&self) -> Settings {
        fs::read(self.root.join("settings.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }
}

#[tauri::command]
async fn session_state(state: State<'_, Desktop>) -> Result<PhaseDto, String> {
    match state.restore_if_needed().await {
        Ok(()) => Ok(state.phase()),
        Err(message) if message == KEYCHAIN_UNAVAILABLE => Ok(PhaseDto::SignedOut {
            notice: Some(message),
        }),
        Err(err) => Err(err),
    }
}

#[tauri::command]
fn begin_signup(state: State<Desktop>) -> Result<PhaseDto, String> {
    let phrase = generate_recovery_phrase();
    state
        .session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .begin_signup(&phrase)
        .map_err(ui_err)?;
    Ok(state.phase())
}

#[tauri::command]
fn cancel_signup(state: State<Desktop>) -> Result<PhaseDto, String> {
    *state
        .pending_signup
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    state
        .session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cancel_signup();
    Ok(state.phase())
}

#[tauri::command]
async fn confirm_signup(
    state: State<'_, Desktop>,
    typed: String,
    name: String,
) -> Result<PhaseDto, String> {
    {
        let mut session = state.session.lock().unwrap_or_else(|e| e.into_inner());
        session.confirm(&typed).map_err(ui_err)?;
    }
    let _guard = state.session_lock.lock().await;
    let pending = state
        .pending_signup
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(saved) = pending {
        let deadline = AuthDeadline::login();
        state.attach(&saved, &deadline).await?;
        *state
            .pending_signup
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        return Ok(state.phase());
    }
    let phrase = state
        .session
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .phrase()
        .ok_or("Sign in again to finish creating this account.")?
        .to_string();
    let deadline = AuthDeadline::login();
    let mut billing = BillingClient::from_env();
    billing.bind_deadline(deadline.clone());
    let secrets = signup(&mut billing, name.trim(), &phrase)
        .await
        .map_err(ui_err)?;
    let saved = SavedSession {
        account_id: secrets.account_id.clone(),
        app_id: secrets.app_id.clone(),
        api_key: secrets.api_key.clone(),
        app_key: secrets.app_key,
        display_name: name.trim().to_string(),
    };
    *state
        .pending_signup
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(saved.clone());
    let notice = match save_keychain_within(KEYCHAIN_LOAD_TIMEOUT, &saved).await {
        Ok(()) => None,
        Err(_) => Some(KEYCHAIN_SAVE_FAILED.to_string()),
    };
    state.attach(&saved, &deadline).await?;
    *state
        .pending_signup
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    Ok(state.phase_noting(notice))
}

#[tauri::command]
async fn login(state: State<'_, Desktop>, phrase: String) -> Result<PhaseDto, String> {
    let _guard = state.session_lock.lock().await;
    let deadline = AuthDeadline::login();
    let mut billing = BillingClient::from_env();
    billing.bind_deadline(deadline.clone());
    let secrets = login_with_phrase(&mut billing, &phrase)
        .await
        .map_err(ui_err)?;
    let kept = match load_keychain_within(KEYCHAIN_LOAD_TIMEOUT).await {
        Ok(Some(old)) if old.account_id == secrets.account_id => old.display_name.clone(),
        _ => String::new(),
    };
    let saved = SavedSession {
        account_id: secrets.account_id.clone(),
        app_id: secrets.app_id.clone(),
        api_key: secrets.api_key.clone(),
        app_key: secrets.app_key,
        display_name: kept,
    };
    let notice = match save_keychain_within(KEYCHAIN_LOAD_TIMEOUT, &saved).await {
        Ok(()) => None,
        Err(_) => Some(KEYCHAIN_SAVE_FAILED.to_string()),
    };
    state.attach(&saved, &deadline).await?;
    Ok(state.phase_noting(notice))
}

#[tauri::command]
async fn logout(state: State<'_, Desktop>) -> Result<PhaseDto, String> {
    let _guard = state.session_lock.lock().await;
    let _ = clear_keychain_within(KEYCHAIN_LOAD_TIMEOUT).await;
    let notice = state.logout_local();
    Ok(match state.phase() {
        PhaseDto::SignedOut { .. } => PhaseDto::SignedOut { notice },
        other => other,
    })
}

#[tauri::command]
async fn account(state: State<'_, Desktop>) -> Result<AccountDto, String> {
    let epoch = state.session_epoch.load(Ordering::SeqCst);
    state.restore_if_needed().await?;
    if state.session_epoch.load(Ordering::SeqCst) != epoch
        && state
            .engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    {
        return Err("Sign in to see your account.".into());
    }
    let billing = state
        .billing
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let account_call = billing.clone();
    let profile_call = billing.clone();
    let (value, profile) = tokio::join!(account_call.account(), profile_call.agent_profile());
    let value = value.map_err(ui_err)?;
    let profile = profile.ok();
    let gate = gate_from_account(&value);
    if let Ok(engine) = state.engine() {
        engine.set_gate(gate.clone());
    }
    state.sync.set_gate(gate.clone());
    state.drive.set_low_balance(!gate.can_upload);
    Ok(AccountDto {
        billing_id: value
            .get("billing_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        status: value
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        balance_display: tessera_model::format_account_balance(&value),
        gate: GateDto::from(gate),
        stored_bytes: json_u64(&value, "stored_bytes"),
        raw_bytes: json_u64(&value, "raw_bytes"),
        network_bytes: json_u64(&value, "network_bytes"),
        storage_daily_usd: json_amount(&value, "storage_daily_usd"),
        days_left: json_f64(&value, "days_left"),
        standing: value
            .get("standing")
            .and_then(|v| v.get("sentence"))
            .and_then(|v| v.as_str())
            .filter(|sentence| !sentence.trim().is_empty())
            .map(str::to_string),
        username: username_for(&value, profile.as_ref(), &state),
        balance_usd: value
            .get("balance_usd")
            .map(|item| match item {
                serde_json::Value::String(text) => text.clone(),
                serde_json::Value::Number(number) => number.to_string(),
                _ => String::new(),
            })
            .unwrap_or_default(),
    })
}

#[derive(Serialize)]
struct OptimizePreviewDto {
    nothing_to_do: bool,
    message: String,
    stored_now: u64,
    stored_after: u64,
    saved_bytes: u64,
    cost_usd: f64,
    monthly_usd: f64,
    payback: String,
    can_confirm: bool,
    funds_message: Option<String>,
}

#[tauri::command]
async fn optimize_preview(state: State<'_, Desktop>) -> Result<OptimizePreviewDto, String> {
    state.restore_if_needed().await?;
    let store = desktop_store(&state).ok_or_else(|| "Sign in to optimize storage.".to_string())?;
    let layouts = store
        .list_layouts()
        .await
        .map_err(|_| "Couldn't check your stored files. Try again.".to_string())?;
    let plan =
        tessera_model::build_optimize_plan(&layouts, tessera_model::OptimizeRates::default());
    let billing = state
        .billing
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let account = billing.account().await.map_err(ui_err)?;
    let stored_now = json_u64(&account, "stored_bytes").unwrap_or(plan.stored_bytes_now);
    let stored_after = stored_now.saturating_sub(plan.saved_bytes);
    let balance = account
        .get("balance_usd")
        .and_then(|item| match item {
            serde_json::Value::String(text) => text.parse::<f64>().ok(),
            serde_json::Value::Number(number) => number.as_f64(),
            _ => None,
        })
        .unwrap_or(0.0);
    let gate = gate_from_account(&account);
    let funded = plan.nothing_to_do
        || tessera_model::uploads_allowed_for_optimize(
            balance,
            plan.cost_one_off_usd,
            gate.can_upload,
        );
    Ok(OptimizePreviewDto {
        nothing_to_do: plan.nothing_to_do,
        message: if plan.nothing_to_do {
            "Your storage is already optimized.".into()
        } else {
            String::new()
        },
        stored_now,
        stored_after: if plan.nothing_to_do {
            stored_now
        } else {
            stored_after
        },
        saved_bytes: plan.saved_bytes,
        cost_usd: plan.cost_one_off_usd,
        monthly_usd: plan.savings_per_month_usd,
        payback: tessera_model::payback_phrase(plan.payback_months),
        can_confirm: !plan.nothing_to_do && funded,
        funds_message: if !plan.nothing_to_do && !funded {
            Some("Add funds before optimizing storage.".into())
        } else {
            None
        },
    })
}

#[tauri::command]
async fn optimize_run(state: State<'_, Desktop>) -> Result<OptimizePreviewDto, String> {
    {
        let mut running = state
            .optimize_running
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *running {
            return Err("Storage is already being optimized.".into());
        }
        *running = true;
    }
    let cancel = CancellationToken::new();
    *state
        .optimize_cancel
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(cancel.clone());
    if let Ok(engine) = state.engine() {
        engine.set_hold_uploads(true);
    }
    state.sync.set_hold(true);
    let result = optimize_run_inner(&state, &cancel).await;
    if let Ok(engine) = state.engine() {
        engine.set_hold_uploads(false);
    }
    state.sync.set_hold(false);
    *state
        .optimize_running
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = false;
    *state
        .optimize_cancel
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    result
}

async fn optimize_run_inner(
    state: &Desktop,
    cancel: &CancellationToken,
) -> Result<OptimizePreviewDto, String> {
    let store = desktop_store(state).ok_or_else(|| "Sign in to optimize storage.".to_string())?;
    let layouts = store
        .list_layouts()
        .await
        .map_err(|_| "Couldn't check your stored files. Try again.".to_string())?;
    let plan =
        tessera_model::build_optimize_plan(&layouts, tessera_model::OptimizeRates::default());
    if plan.nothing_to_do {
        return Ok(OptimizePreviewDto {
            nothing_to_do: true,
            message: "Your storage is already optimized.".into(),
            stored_now: plan.stored_bytes_now,
            stored_after: plan.stored_bytes_after,
            saved_bytes: 0,
            cost_usd: 0.0,
            monthly_usd: 0.0,
            payback: String::new(),
            can_confirm: false,
            funds_message: None,
        });
    }
    let billing = state
        .billing
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let account = billing.account().await.map_err(ui_err)?;
    let balance = account
        .get("balance_usd")
        .and_then(|item| match item {
            serde_json::Value::String(text) => text.parse::<f64>().ok(),
            serde_json::Value::Number(number) => number.as_f64(),
            _ => None,
        })
        .unwrap_or(0.0);
    let gate = gate_from_account(&account);
    if !tessera_model::uploads_allowed_for_optimize(balance, plan.cost_one_off_usd, gate.can_upload)
    {
        return Err("Add funds before optimizing storage.".into());
    }
    let epoch = state.session_epoch.load(Ordering::SeqCst);
    let account_id = signed_in_account(state);
    let catalog = state.db.objects().map_err(ui_err)?;
    let outcome = tessera_model::apply_optimize_plan(
        store.as_ref(),
        &catalog,
        &plan,
        Arc::new(|_, _| {}),
        cancel,
    )
    .await;
    let same_session = state.session_epoch.load(Ordering::SeqCst) == epoch
        && signed_in_account(state) == account_id
        && !account_id.is_empty();
    if same_session {
        for (old, mut new) in outcome.replaced.iter().cloned() {
            new.local_path = old.local_path.clone();
            new.local_sha256 = old.local_sha256.clone();
            new.local_size = old.local_size;
            new.local_mtime = old.local_mtime.clone();
            new.kind = old.kind;
            new.logical_path = old.logical_path.clone();
            state.db.upsert_object(new.clone()).map_err(ui_err)?;
            if old.object_id != new.object_id {
                state.db.delete_object_row(&old.object_id).map_err(ui_err)?;
            }
            if let Ok(roots) = state.db.list_sync_roots() {
                for root in roots {
                    if let Ok(mut sync_state) = state.db.load_sync_state(&root.id) {
                        let mut changed = false;
                        for entry in sync_state.entries.values_mut() {
                            if entry.object_id == old.object_id {
                                entry.object_id = new.object_id.clone();
                                changed = true;
                            }
                        }
                        for remote in sync_state.remote.values_mut() {
                            if remote.object_id == old.object_id {
                                remote.object_id = new.object_id.clone();
                                changed = true;
                            }
                        }
                        if changed {
                            let _ = state.db.save_sync_state(&sync_state);
                        }
                    }
                }
            }
        }
        if let Ok(engine) = state.engine() {
            let _ = engine.refresh().await;
        }
    }
    if let Some(err) = outcome.stopped {
        let partial = !outcome.replaced.is_empty();
        if cancel.is_cancelled() || matches!(err, tessera_model::StoreError::Cancelled) {
            return Err(if partial {
                "Some files were optimized before this stopped.".into()
            } else {
                "Optimize storage was cancelled. Your files were left as they are.".into()
            });
        }
        return Err(if partial {
            "Some files were optimized before this stopped.".into()
        } else {
            "Couldn't optimize storage. Your files were left as they are.".into()
        });
    }
    Ok(OptimizePreviewDto {
        nothing_to_do: true,
        message: "Storage is optimized. Your files now use less space.".into(),
        stored_now: plan.stored_bytes_after,
        stored_after: plan.stored_bytes_after,
        saved_bytes: plan.saved_bytes,
        cost_usd: plan.cost_one_off_usd,
        monthly_usd: plan.savings_per_month_usd,
        payback: tessera_model::payback_phrase(plan.payback_months),
        can_confirm: false,
        funds_message: None,
    })
}

#[tauri::command]
fn optimize_cancel(state: State<'_, Desktop>) -> Result<(), String> {
    if let Some(cancel) = state
        .optimize_cancel
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        cancel.cancel();
    }
    Ok(())
}

fn json_text(value: &serde_json::Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|item| item.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

/// A real profile name replaces the saved one. A failed profile read keeps it.
fn username_for(
    account: &serde_json::Value,
    profile: Option<&serde_json::Value>,
    state: &Desktop,
) -> String {
    let signed_in = signed_in_account(state);
    let billing_id = json_text(account, "billing_id");
    let profile_id = profile
        .map(|value| json_text(value, "billing_id"))
        .unwrap_or_default();
    let profile_account = profile
        .map(|value| json_text(value, "account_id"))
        .unwrap_or_default();
    let ids = [
        billing_id.as_str(),
        profile_id.as_str(),
        profile_account.as_str(),
        signed_in.as_str(),
    ];
    let profile_name = profile
        .and_then(|value| value.get("display_name"))
        .and_then(|item| item.as_str());
    let remembered = state
        .display_name
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clone();
    let previous = state
        .name_replaced
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clone();
    let (resolved, clear_previous) = match previous.as_deref() {
        Some(previous) => username_after_edit(profile_name, &remembered, previous, &ids),
        None => (
            choose_username(
                profile_name,
                account.get("name").and_then(|item| item.as_str()),
                &ids,
                &remembered,
            ),
            false,
        ),
    };
    if clear_previous {
        *state
            .name_replaced
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = None;
    }
    if profile_name
        .is_some_and(|name| choose_username(Some(name), None, &ids, "").as_str() == resolved)
        && resolved != remembered
    {
        remember_display_name(state, &signed_in, &resolved);
    }
    if resolved.is_empty() {
        let again = state
            .display_name
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        return choose_username(None, None, &ids, &again);
    }
    resolved
}

fn signed_in_account(state: &Desktop) -> String {
    match state
        .session
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .phase()
    {
        tessera_model::Phase::SignedIn { account_id, .. } => account_id.clone(),
        _ => String::new(),
    }
}

#[tauri::command]
async fn update_username(state: State<'_, Desktop>, name: String) -> Result<String, String> {
    state.restore_if_needed().await?;
    let trimmed = normalize_display_name(&name).map_err(|err| err.to_string())?;
    let account_at_start = signed_in_account(&state);
    let billing = state
        .billing
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clone();
    let value = billing
        .update_display_name(&trimmed)
        .await
        .map_err(|err| username_rejection(&err))?;
    let returned = value
        .get("display_name")
        .and_then(|item| item.as_str())
        .unwrap_or(trimmed.as_str());
    let saved = normalize_display_name(returned).unwrap_or(trimmed);
    let account_now = signed_in_account(&state);
    // A save that finishes after sign-out or an account switch must not
    // write this name onto the account that is signed in now.
    if !account_at_start.is_empty() && account_at_start == account_now {
        if let Some(name) = cached_username(&saved, &account_now) {
            let previous = state
                .display_name
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .clone();
            remember_display_name(&state, &account_now, &name);
            if previous != name {
                *state
                    .name_replaced
                    .lock()
                    .unwrap_or_else(|err| err.into_inner()) = Some(previous);
            }
        }
    }
    Ok(saved)
}

/// A saved name is kept on this computer only when it is a real name.
/// The account id, which the service stores when no name is set, is not cached.
fn cached_username(saved: &str, account_id: &str) -> Option<String> {
    let name = choose_username(Some(saved), None, &[account_id], "");
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn remember_display_name(state: &Desktop, account_id: &str, name: &str) {
    {
        let mut slot = state
            .display_name
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if *slot == name {
            return;
        }
        *slot = name.to_string();
    }
    let name = name.to_string();
    let account_id = account_id.to_string();
    tokio::spawn(async move {
        let Ok(Some(mut saved)) = load_keychain_within(KEYCHAIN_LOAD_TIMEOUT).await else {
            return;
        };
        if saved.account_id != account_id || saved.display_name == name {
            return;
        }
        saved.display_name = name;
        let _ = save_keychain_within(KEYCHAIN_LOAD_TIMEOUT, &saved).await;
    });
}

#[tauri::command]
fn app_info() -> updates::AppInfo {
    updates::AppInfo {
        version: updates::current_version(),
        updates: updates::updates_enabled(),
    }
}

#[tauri::command]
async fn check_update() -> Result<updates::UpdateOffer, String> {
    if !updates::updates_enabled() {
        return Ok(updates::UpdateOffer {
            enabled: false,
            current: updates::current_version().to_string(),
            latest: String::new(),
            available: false,
        });
    }
    let current = updates::current_version();
    Ok(updates::offer_from_release(
        current,
        updates::latest_release_tag().await?.as_deref(),
    ))
}

#[tauri::command]
fn open_release(app: AppHandle) -> Result<(), String> {
    app.opener()
        .open_url(updates::release_page(), None::<&str>)
        .map_err(ui_err)
}

fn json_u64(value: &serde_json::Value, key: &str) -> Option<u64> {
    match value.get(key)? {
        serde_json::Value::Number(number) => number.as_u64().or_else(|| {
            number
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n as u64)
        }),
        serde_json::Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

fn json_f64(value: &serde_json::Value, key: &str) -> Option<f64> {
    match value.get(key)? {
        serde_json::Value::Number(number) => number.as_f64().filter(|n| n.is_finite()),
        serde_json::Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

fn json_amount(value: &serde_json::Value, key: &str) -> String {
    match value.get(key) {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

#[tauri::command]
async fn browse(
    state: State<'_, Desktop>,
    prefix: String,
    query: String,
    sort: String,
) -> Result<Vec<BrowseEntry>, String> {
    state.restore_if_needed().await?;
    let sort = match sort.as_str() {
        "size" => SortKey::Size,
        "updated" => SortKey::Updated,
        _ => SortKey::Name,
    };
    Ok(catalog::browse(
        &state.db.objects().map_err(ui_err)?,
        &prefix,
        &query,
        sort,
    ))
}

#[tauri::command]
fn folder_paths(state: State<Desktop>) -> Result<Vec<String>, String> {
    Ok(catalog::folder_paths(&state.db.objects().map_err(ui_err)?))
}

#[tauri::command]
fn library_total(state: State<Desktop>) -> Result<i64, String> {
    let objects = state.db.objects().map_err(ui_err)?;
    Ok(catalog::total_stored(&objects))
}

#[tauri::command]
fn upload_places(state: State<Desktop>, job_id: String) -> Result<Vec<PlaceDto>, String> {
    let Some(store) = desktop_store(&state) else {
        return Ok(Vec::new());
    };
    Ok(store
        .places_for(&job_id)
        .into_iter()
        .map(|place| PlaceDto {
            latitude: place.latitude,
            longitude: place.longitude,
            pieces: place.pieces,
        })
        .collect())
}

fn desktop_store(state: &Desktop) -> Option<Arc<SdkStore>> {
    state
        .store
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clone()
}

fn forget_upload_places(state: &Desktop, job_id: &str) {
    if let Some(store) = desktop_store(state) {
        store.forget_places(job_id);
    }
}

#[derive(Serialize)]
struct PlaceDto {
    latitude: f64,
    longitude: f64,
    pieces: u32,
}

#[tauri::command]
async fn refresh(state: State<'_, Desktop>) -> Result<(), String> {
    state.engine()?.refresh().await.map_err(ui_err)?;
    state.drive.refresh_catalog();
    Ok(())
}

fn refresh_mounted_drive(app: &AppHandle) {
    if let Some(state) = app.try_state::<Desktop>() {
        state.drive.refresh_catalog();
    }
}

#[tauri::command]
fn transfers(state: State<Desktop>) -> Result<Vec<JobDto>, String> {
    Ok(state
        .engine()?
        .jobs()
        .map_err(ui_err)?
        .into_iter()
        .filter(|job| !tessera_model::paths::quiet_transfer(&job.remote_path))
        .map(JobDto::from)
        .collect())
}

#[tauri::command]
fn transfer_action(state: State<Desktop>, id: String, action: String) -> Result<(), String> {
    if id.starts_with("sync-") && action != "dismiss" && action != "clear" {
        return Err("This transfer is part of folder sync. Use Sync to pause or try again.".into());
    }
    let engine = state.engine()?;
    match action.as_str() {
        "pause" => engine.pause(&id),
        "resume" => engine.resume(&id),
        "cancel" => engine.cancel(&id),
        "retry" => engine.retry(&id),
        "dismiss" => {
            engine.dismiss(&id).map_err(ui_err)?;
            forget_upload_places(&state, &id);
            return Ok(());
        }
        "clear" => {
            let finished: Vec<String> = engine
                .jobs()
                .map_err(ui_err)?
                .into_iter()
                .filter(|job| {
                    matches!(
                        job.status,
                        JobStatus::Done | JobStatus::Cancelled | JobStatus::Failed
                    )
                })
                .map(|job| job.id)
                .collect();
            engine.clear_finished().map_err(ui_err)?;
            for id in finished {
                forget_upload_places(&state, &id);
            }
            return Ok(());
        }
        other => return Err(format!("unknown action {other}")),
    }
    .map_err(ui_err)
}

#[tauri::command]
fn host_os() -> &'static str {
    std::env::consts::OS
}

#[tauri::command]
async fn pick_folder_upload(app: AppHandle) -> Result<Vec<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |dir| {
        let _ = tx.send(dir);
    });
    let picked = rx.await.map_err(ui_err)?;
    Ok(picked
        .and_then(|path| path.into_path().ok())
        .map(|path| path.to_string_lossy().to_string())
        .into_iter()
        .collect())
}

#[tauri::command]
async fn pick_upload(app: AppHandle) -> Result<Vec<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_files(move |files| {
        let _ = tx.send(files);
    });
    let picked = rx.await.map_err(ui_err)?;
    Ok(file_list(picked))
}

#[tauri::command]
async fn upload_paths(
    state: State<'_, Desktop>,
    paths: Vec<String>,
    prefix: String,
) -> Result<(), String> {
    let engine = state.engine()?;
    let settings = state.read_settings();
    let mut queued = Vec::new();
    let mut thumbs = Vec::new();
    for path in paths {
        let path = PathBuf::from(&path);
        if !path.is_absolute() || !path.exists() {
            return Err("That file isn't on this computer anymore.".into());
        }
        if path.is_dir() {
            let folder = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("folder");
            for file in tessera_model::walk::walk_files(&path).map_err(ui_err)? {
                let remote = join_remote(&prefix, &format!("{folder}/{}", file.rel));
                queued.push((file.abs.clone(), remote));
                thumbs.push(file.abs);
            }
        } else {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
            queued.push((path.clone(), join_remote(&prefix, name)));
            thumbs.push(path);
        }
    }
    engine.enqueue_uploads(&queued).map_err(ui_err)?;
    for local in thumbs {
        let _ = save_thumb(&state, &local, &settings).await;
    }
    Ok(())
}

#[tauri::command]
async fn download_selection(
    app: AppHandle,
    state: State<'_, Desktop>,
    paths: Vec<String>,
) -> Result<String, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |dir| {
        let _ = tx.send(dir);
    });
    let Some(dir) = rx.await.map_err(ui_err)? else {
        return Ok(String::new());
    };
    let dest = dir.into_path().map_err(ui_err)?;
    let objects = state.db.objects().map_err(ui_err)?;
    let selections = paths
        .into_iter()
        .map(|path| Selection {
            is_folder: !objects
                .iter()
                .any(|object| object.logical_path == path && object.kind == ObjectKind::File),
            remote_path: path,
        })
        .collect::<Vec<_>>();
    let ids = state
        .engine()?
        .enqueue_downloads(&selections, &dest)
        .map_err(ui_err)?;
    if ids.is_empty() {
        return Ok(String::new());
    }
    Ok(dest.to_string_lossy().to_string())
}

#[tauri::command]
async fn create_folder(
    state: State<'_, Desktop>,
    parent: String,
    name: String,
) -> Result<(), String> {
    let name = name.trim().trim_matches('/');
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return Err("Enter a folder name without slashes.".into());
    }
    let logical = if parent.trim_matches('/').is_empty() {
        name.to_string()
    } else {
        format!("{}/{}", parent.trim_matches('/'), name)
    };
    state.engine()?.create_folder(&logical).map_err(ui_err)?;
    Ok(())
}

#[tauri::command]
async fn remove_folder(state: State<'_, Desktop>, path: String) -> Result<(), String> {
    state
        .engine()?
        .remove_folder(&path)
        .await
        .map_err(|err| plain_failure(err, "Couldn't move that folder to Trash. Try again."))
}

#[tauri::command]
async fn trash_paths(
    app: AppHandle,
    state: State<'_, Desktop>,
    paths: Vec<String>,
    folders: Option<Vec<String>>,
) -> Result<BulkReportDto, String> {
    let engine = state.engine()?;
    let app_emit = app.clone();
    let report = engine
        .discard_selection(
            &paths,
            &folders.unwrap_or_default(),
            BulkProgress::on(move |tick| emit_tick(&app_emit, "discard-progress", tick)),
        )
        .await
        .map_err(|err| plain_failure(err, "Couldn't move those items to Trash. Try again."))?;
    Ok(report_dto(report))
}

#[tauri::command]
fn trash_list(state: State<Desktop>) -> Result<Vec<BrowseEntry>, String> {
    let objects = state.db.objects().map_err(ui_err)?;
    Ok(catalog::trash_entries(&objects)
        .into_iter()
        .map(|object| BrowseEntry {
            name: object.logical_path.clone(),
            path: object.logical_path.clone(),
            entry_kind: catalog::EntryKind::File,
            size: object.size,
            updated: object.remote_updated.clone(),
            object_id: Some(object.object_id.clone()),
            sha256: Some(object.sha256.clone()),
            version: object.version,
            local_path: object.local_path.clone(),
            media: media::media_kind(&object.logical_path),
        })
        .collect())
}

#[tauri::command]
async fn trash_restore(state: State<'_, Desktop>, object_id: String) -> Result<(), String> {
    state
        .engine()?
        .restore_trash(&object_id)
        .await
        .map_err(|err| plain_failure(err, "Couldn't restore that file. It is still in Trash."))
}

#[tauri::command]
async fn trash_delete(state: State<'_, Desktop>, object_id: String) -> Result<(), String> {
    let engine = state.engine()?;
    let object = state
        .db
        .object_by_id(&object_id)
        .map_err(ui_err)?
        .ok_or_else(|| "That file is not in Trash.".to_string())?;
    if object.kind != tessera_model::catalog::ObjectKind::Trash {
        return Err("That file is not in Trash.".into());
    }
    engine
        .delete_permanent(&object_id)
        .await
        .map_err(|err| plain_failure(err, "Couldn't delete that file. It is still in Trash."))
}

#[tauri::command]
async fn trash_empty(app: AppHandle, state: State<'_, Desktop>) -> Result<BulkReportDto, String> {
    let engine = state.engine()?;
    let app_emit = app.clone();
    let report = engine
        .empty_trash(BulkProgress::on(move |tick| {
            emit_tick(&app_emit, "trash-emptied", tick)
        }))
        .await
        .map_err(|err| plain_failure(err, "Couldn't empty Trash. Try again."))?;
    Ok(report_dto(report))
}

#[tauri::command]
fn versions(state: State<Desktop>, path: String) -> Result<Vec<ObjectRecord>, String> {
    Ok(catalog::earlier_versions(
        &state.db.objects().map_err(ui_err)?,
        &path,
    ))
}

#[tauri::command]
async fn restore_version(state: State<'_, Desktop>, object_id: String) -> Result<(), String> {
    state
        .engine()?
        .restore_version(&object_id)
        .await
        .map_err(|err| plain_failure(err, "Couldn't restore that version. Try again."))
}

#[tauri::command]
fn move_conflicts(
    state: State<'_, Desktop>,
    paths: Vec<String>,
    dest: String,
) -> Result<Vec<tessera_model::engine::MoveConflict>, String> {
    state
        .engine()?
        .move_conflicts(&paths, &dest)
        .map_err(|err| plain_failure(err, "Couldn't move those items. Try again."))
}

#[tauri::command]
async fn move_into(
    app: AppHandle,
    state: State<'_, Desktop>,
    paths: Vec<String>,
    dest: String,
    mode: String,
) -> Result<BulkReportDto, String> {
    let choice = match mode.as_str() {
        "keep_both" => tessera_model::engine::MoveChoice::KeepBoth,
        "replace" => tessera_model::engine::MoveChoice::Replace,
        _ => {
            return Err("Choose whether to replace the existing item or keep both.".into());
        }
    };
    let engine = state.engine()?;
    let app_emit = app.clone();
    let report = engine
        .move_into(
            &paths,
            &dest,
            choice,
            BulkProgress::on(move |tick| emit_tick(&app_emit, "move-progress", tick)),
        )
        .await
        .map_err(|err| plain_failure(err, "Couldn't move those items. Try again."))?;
    Ok(report_dto(report))
}

#[tauri::command]
async fn rename_path(state: State<'_, Desktop>, from: String, to: String) -> Result<(), String> {
    state.engine()?.move_path(&from, &to).await.map_err(ui_err)
}

#[tauri::command]
async fn play(state: State<'_, Desktop>, object_id: String) -> Result<PlayDto, String> {
    let object = state
        .db
        .object_by_id(&object_id)
        .map_err(ui_err)?
        .ok_or("That file isn't on Tessera anymore.")?;
    state.ensure_stream().await?;
    let store = state
        .store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or("Not signed in")?;
    let source = store.open_source(&object).await.map_err(ui_err)?;
    let kind = media::media_kind(&object.logical_path);
    let stream = state
        .stream
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or("The player isn't ready yet. Try again.")?;
    stream.register(
        object.object_id.clone(),
        source,
        kind,
        object.logical_path.clone(),
    );
    let native = if kind.is_video() {
        stream.prepare(&object.object_id).await.map_err(ui_err)?
    } else {
        true
    };
    maybe_video_thumb(&state, &object, stream.raw_url(&object.object_id)).await;
    let duration_s = stream.duration_seconds(&object.object_id).await;
    Ok(PlayDto {
        url: stream.play_url(&object.object_id),
        native,
        duration_s,
        name: tessera_model::paths::base_name(&object.logical_path).to_string(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThumbQuery {
    sha256: String,
    object_id: String,
    logical_path: String,
    local_path: Option<String>,
    media: String,
}

#[derive(Clone, Serialize)]
struct ThumbHit {
    sha256: String,
    url: Option<String>,
}

fn jpeg_data_url(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// Resolve thumbnails for the rows on screen. Remote JPEG objects and the
/// on-disk cache come first. Missing ones are generated, two at a time.
/// Each finished row is emitted as `thumb-ready` so the grid can paint it
/// without waiting for the slower videos.
#[tauri::command]
async fn ensure_thumbs(
    app: AppHandle,
    state: State<'_, Desktop>,
    items: Vec<ThumbQuery>,
) -> Result<Vec<ThumbHit>, String> {
    let wanted: Vec<ThumbQuery> = items
        .into_iter()
        .filter(|item| {
            !item.sha256.is_empty()
                && matches!(
                    item.media.as_str(),
                    "image" | "video_native" | "video_remux"
                )
        })
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    state.ensure_stream().await?;
    let root = state.root.clone();
    let db = Arc::clone(&state.db);
    let store = state
        .store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let stream = state
        .stream
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let ffmpeg = state
        .ffmpeg
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let settings = state.read_settings();
    let engine = state
        .engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let semaphore = Arc::new(tokio::sync::Semaphore::new(2));
    let mut tasks = tokio::task::JoinSet::new();
    for item in wanted {
        let permit = semaphore.clone();
        let root = root.clone();
        let db = Arc::clone(&db);
        let store = store.clone();
        let stream = stream.clone();
        let ffmpeg = ffmpeg.clone();
        let settings = settings.clone();
        let engine = engine.clone();
        let app = app.clone();
        tasks.spawn(async move {
            let _ticket = permit.acquire_owned().await;
            let path = thumb_one(&root, &db, store, stream, ffmpeg, &settings, engine, &item).await;
            let hit = ThumbHit {
                sha256: item.sha256,
                url: path
                    .as_deref()
                    .and_then(|path| jpeg_data_url(Path::new(path))),
            };
            let _ = app.emit("thumb-ready", &hit);
            hit
        });
    }
    let mut hits = Vec::new();
    while let Some(hit) = tasks.join_next().await {
        if let Ok(hit) = hit {
            hits.push(hit);
        }
    }
    Ok(hits)
}

async fn thumb_one(
    root: &Path,
    db: &Database,
    store: Option<Arc<SdkStore>>,
    stream: Option<Arc<StreamServer>>,
    ffmpeg: Option<PathBuf>,
    settings: &Settings,
    engine: Option<Arc<Engine>>,
    item: &ThumbQuery,
) -> Option<String> {
    let dir = root.join("cache").join("thumbs");
    let _ = fs::create_dir_all(&dir);
    let cached = dir.join(format!("{}.jpg", item.sha256));
    if cached.is_file() {
        return Some(cached.to_string_lossy().to_string());
    }
    let remote = tessera_model::paths::thumb_remote_path(&item.sha256);
    if let (Some(store), Ok(objects)) = (&store, db.objects()) {
        if let Some(object) = objects
            .into_iter()
            .find(|object| object.remote_path == remote)
        {
            let progress = Arc::new(|_done: u64, _total: u64| {});
            let pause = Arc::new(tessera_model::PauseGate::new());
            let cancel = CancellationToken::new();
            if store
                .download(&object, &cached, progress, pause, &cancel)
                .await
                .is_ok()
                && cached.is_file()
            {
                return Some(cached.to_string_lossy().to_string());
            }
        }
    }
    let jpeg = generate_thumb(item, &ffmpeg, &store, stream.as_ref(), db).await?;
    let _ = fs::write(&cached, &jpeg);
    if settings.thumbnails != "local" {
        if let Some(engine) = engine {
            let staged = root
                .join("cache")
                .join(format!("upload-{}.jpg", item.sha256));
            if fs::write(&staged, &jpeg).is_ok() {
                let _ = engine.enqueue_thumb(&staged, &remote);
            }
        }
    }
    Some(cached.to_string_lossy().to_string())
}

async fn generate_thumb(
    item: &ThumbQuery,
    ffmpeg: &Option<PathBuf>,
    store: &Option<Arc<SdkStore>>,
    stream: Option<&Arc<StreamServer>>,
    db: &Database,
) -> Option<Vec<u8>> {
    let local = item
        .local_path
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            db.object_by_id(&item.object_id)
                .ok()
                .flatten()
                .and_then(|object| object.local_path)
                .map(PathBuf::from)
                .filter(|path| path.is_file())
        });
    if let Some(path) = local {
        return if item.media == "image" {
            fs::read(&path)
                .ok()
                .and_then(|bytes| jpeg_from_image(&bytes).ok())
        } else {
            ffmpeg
                .as_ref()
                .and_then(|bin| jpeg_from_video(bin, &path).ok())
        };
    }
    let object = db.object_by_id(&item.object_id).ok().flatten()?;
    if item.media == "image" && object.size > 0 && object.size < 30 * 1024 * 1024 {
        let store = store.as_ref()?;
        let temp = std::env::temp_dir().join(format!("tessera-img-{}", item.sha256));
        let progress = Arc::new(|_done: u64, _total: u64| {});
        let pause = Arc::new(tessera_model::PauseGate::new());
        let cancel = CancellationToken::new();
        store
            .download(&object, &temp, progress, pause, &cancel)
            .await
            .ok()?;
        let jpeg = fs::read(&temp)
            .ok()
            .and_then(|bytes| jpeg_from_image(&bytes).ok());
        let _ = fs::remove_file(&temp);
        return jpeg;
    }
    if item.media != "image" {
        let store = store.as_ref()?;
        let stream = stream?;
        let ffmpeg = ffmpeg.as_ref()?;
        let source = store.open_source(&object).await.ok()?;
        let id = format!("thumb-{}", item.sha256);
        stream.register(
            id.clone(),
            source,
            media::media_kind(&item.logical_path),
            item.logical_path.clone(),
        );
        let _ = stream.prepare(&id).await;
        let url = stream.raw_url(&id);
        let dir = std::env::temp_dir().join(format!("tessera-vthumb-{}", item.sha256));
        let _ = fs::create_dir_all(&dir);
        let output = dir.join("frame.jpg");
        let ok = tessera_model::process::tokio_command(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-ss",
                "0.5",
                "-i",
                &url,
                "-frames:v",
                "1",
                "-vf",
                "scale=320:-2",
            ])
            .arg(&output)
            .status()
            .await
            .map(|status| status.success())
            .unwrap_or(false);
        if !ok || !output.is_file() {
            return None;
        }
        return fs::read(&output)
            .ok()
            .and_then(|bytes| jpeg_from_image(&bytes).ok().or(Some(bytes)));
    }
    None
}

fn ui_err(err: impl std::fmt::Display) -> String {
    let raw = err.to_string();
    let plain = plain_window_error(&raw);
    if plain != raw {
        tessera_model::note_auth_failure(&raw);
    }
    plain
}

#[tauri::command]
async fn save_diagnostics(app: AppHandle) -> Result<String, String> {
    let mut text = tessera_storage::transfer_notes();
    let sign_in = auth_diagnostics();
    if !sign_in.is_empty() {
        text.push('\n');
        text.push_str(&sign_in);
    }
    let log = tessera_model::read_log_text();
    if !log.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&log);
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_file_name("tessera-notes.txt")
        .save_file(move |path| {
            let _ = tx.send(path);
        });
    let Some(path) = rx.await.map_err(ui_err)? else {
        return Ok(String::new());
    };
    let path = path.into_path().map_err(ui_err)?;
    fs::write(&path, text).map_err(ui_err)?;
    Ok("Saved the problem report.".into())
}

#[tauri::command]
fn settings_get(state: State<Desktop>) -> Settings {
    state.read_settings()
}

#[tauri::command]
fn settings_set(
    app: AppHandle,
    state: State<Desktop>,
    settings: Settings,
) -> Result<Settings, String> {
    fs::write(
        state.root.join("settings.json"),
        serde_json::to_vec_pretty(&settings).map_err(ui_err)?,
    )
    .map_err(ui_err)?;
    if let Some(engine) = state
        .engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        engine.set_parallel(settings.parallel);
    }
    apply_autostart(&app, settings.start_at_login);
    Ok(settings)
}

fn apply_autostart(app: &AppHandle, enabled: bool) {
    use tauri_plugin_autostart::ManagerExt;
    let manager = app.autolaunch();
    if enabled {
        let _ = manager.enable();
    } else {
        let _ = manager.disable();
    }
}

#[tauri::command]
async fn pick_sync_folder(app: AppHandle) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |dir| {
        let _ = tx.send(dir);
    });
    let picked = rx.await.map_err(ui_err)?;
    Ok(picked
        .and_then(|path| path.into_path().ok())
        .map(|path| path.to_string_lossy().to_string()))
}

#[tauri::command]
fn sync_status(state: State<Desktop>) -> Result<Vec<tessera_model::SyncRootStatus>, String> {
    Ok(state.sync.statuses())
}

#[tauri::command]
fn sync_conflicts(state: State<Desktop>) -> Result<Vec<tessera_model::SyncConflict>, String> {
    Ok(state.sync.conflicts())
}

#[tauri::command]
fn sync_add(
    state: State<Desktop>,
    local_path: String,
    remote_prefix: String,
    mode: String,
) -> Result<tessera_model::SyncRoot, String> {
    state.sync.add_root(local_path, remote_prefix, mode)
}

#[tauri::command]
fn sync_remove(state: State<Desktop>, id: String) -> Result<(), String> {
    state.sync.remove_root(&id)
}

#[tauri::command]
fn sync_pause(state: State<Desktop>, id: String, paused: bool) -> Result<(), String> {
    state.sync.set_paused(&id, paused)
}

#[tauri::command]
async fn sync_now(state: State<'_, Desktop>, id: Option<String>) -> Result<(), String> {
    state.sync.sync_now_from_user(id.as_deref()).await
}

#[tauri::command]
fn sync_dismiss_conflict(
    state: State<Desktop>,
    root_id: String,
    original: String,
) -> Result<(), String> {
    state.sync.dismiss_conflict(&root_id, &original)
}

#[tauri::command]
fn sync_open_folder(app: AppHandle, state: State<Desktop>, id: String) -> Result<(), String> {
    let roots = state.sync.list_roots()?;
    let path = roots
        .into_iter()
        .find(|root| root.id == id)
        .map(|root| root.local_path)
        .ok_or_else(|| "That folder is no longer being kept in sync.".to_string())?;
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|_| "Couldn't open that folder.".to_string())
}

#[derive(Serialize)]
struct DriveStatusDto {
    phase: String,
    mountpoint: String,
    cache_used: u64,
    cache_limit: u64,
    needs_approval: bool,
    open_label: String,
}

fn drive_phase_label(phase: DrivePhase, paused: bool) -> String {
    if paused {
        return "Paused".into();
    }
    match phase {
        DrivePhase::Off => "Off".into(),
        DrivePhase::Connecting => "Connecting".into(),
        DrivePhase::Connected => "Connected".into(),
        DrivePhase::Paused => "Paused".into(),
        DrivePhase::ReadOnly => "Read-only".into(),
    }
}

fn drive_dto(status: tessera_vfs::DriveStatus, paused: bool) -> DriveStatusDto {
    DriveStatusDto {
        phase: drive_phase_label(status.phase, paused),
        mountpoint: status.mountpoint.to_string_lossy().into_owned(),
        cache_used: status.cache_used,
        cache_limit: status.cache_limit,
        needs_approval: status.needs_approval,
        open_label: status.open_label,
    }
}

/// Clear the local catalog when the signed-in account is not the previous owner.
/// A missing owner after an upgrade is treated as unknown if files or sync folders remain.
pub(crate) fn should_clear_local_account_data(
    previous: Option<&str>,
    next: &str,
    has_local_data: bool,
) -> bool {
    match previous {
        Some(id) => id != next,
        None => has_local_data,
    }
}

fn drive_plain(err: tessera_vfs::VfsError) -> String {
    match err {
        tessera_vfs::VfsError::LowBalance => {
            "You can still open files. Saving changes waits until you add funds.".into()
        }
        tessera_vfs::VfsError::ReadOnly => "Tessera Drive is read-only right now.".into(),
        tessera_vfs::VfsError::Message(text) if plain_drive_message(&text) => text,
        _ => "Couldn't update Tessera Drive. Try again.".into(),
    }
}

fn plain_drive_message(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();
    if lower.contains("os error")
        || lower.contains("errno")
        || lower.contains("fusermount")
        || lower.contains("libfuse")
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        return false;
    }
    trimmed.chars().next().is_some_and(|c| c.is_uppercase())
        && (trimmed.ends_with('.') || trimmed.ends_with('!') || trimmed.ends_with('?'))
}

#[tauri::command]
async fn drive_status(state: State<'_, Desktop>) -> Result<DriveStatusDto, String> {
    let drive = Arc::clone(&state.drive);
    let status = tauri::async_runtime::spawn_blocking(move || drive.status())
        .await
        .map_err(|_| "Couldn't read Tessera Drive. Try again.".to_string())?;
    Ok(drive_dto(status, false))
}

#[tauri::command]
async fn drive_enable(state: State<'_, Desktop>) -> Result<DriveStatusDto, String> {
    let drive = Arc::clone(&state.drive);
    let device = machine_name();
    let status = tauri::async_runtime::spawn_blocking(move || drive.enable(&device))
        .await
        .map_err(|_| "Couldn't update Tessera Drive. Try again.".to_string())?
        .map_err(drive_plain)?;
    Ok(drive_dto(status, false))
}

#[tauri::command]
async fn drive_disable(state: State<'_, Desktop>) -> Result<DriveStatusDto, String> {
    let drive = Arc::clone(&state.drive);
    let status = tauri::async_runtime::spawn_blocking(move || drive.disable())
        .await
        .map_err(|_| "Couldn't update Tessera Drive. Try again.".to_string())?
        .map_err(drive_plain)?;
    Ok(drive_dto(status, false))
}

#[tauri::command]
fn drive_set_cache_limit(state: State<Desktop>, bytes: u64) -> Result<DriveStatusDto, String> {
    state.drive.set_cache_limit(bytes);
    Ok(drive_dto(state.drive.status(), false))
}

#[tauri::command]
async fn drive_clear_cache(state: State<'_, Desktop>) -> Result<DriveStatusDto, String> {
    let drive = Arc::clone(&state.drive);
    let status = tauri::async_runtime::spawn_blocking(move || {
        drive.clear_cache()?;
        Ok::<_, tessera_vfs::VfsError>(drive.status())
    })
    .await
    .map_err(|_| "Couldn't update Tessera Drive. Try again.".to_string())?
    .map_err(drive_plain)?;
    Ok(drive_dto(status, false))
}

#[tauri::command]
fn drive_open(app: AppHandle, state: State<Desktop>) -> Result<(), String> {
    let path = state.drive.open_path();
    app.opener()
        .open_path(path.to_string_lossy().to_string(), None::<&str>)
        .map_err(|_| "Couldn't open Tessera Drive.".to_string())
}

#[tauri::command]
async fn open_topup(app: AppHandle, state: State<'_, Desktop>) -> Result<(), String> {
    // https://tessera.storage/topup is the documentation page.
    // The payment form is on https://tessera.storage/account.
    // POST /auth/dashboard-link returns a one-time sign-in URL for that page.
    open_dashboard(app, state).await
}

#[tauri::command]
async fn open_dashboard(app: AppHandle, state: State<'_, Desktop>) -> Result<(), String> {
    let billing = state
        .billing
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let link = billing.dashboard_link().await.map_err(ui_err)?;
    let url = if link.starts_with("https://tessera.storage/") {
        link
    } else {
        ACCOUNT_PAGE.to_string()
    };
    app.opener().open_url(url, None::<&str>).map_err(ui_err)
}

fn join_remote(prefix: &str, rel: &str) -> String {
    let rel = rel.trim_matches('/');
    if prefix.is_empty() {
        rel.to_string()
    } else {
        format!("{}/{}", prefix.trim_matches('/'), rel)
    }
}

fn file_list(picked: Option<Vec<tauri_plugin_dialog::FilePath>>) -> Vec<String> {
    picked
        .unwrap_or_default()
        .into_iter()
        .filter_map(|path| path.into_path().ok())
        .map(|path| path.to_string_lossy().to_string())
        .collect()
}

async fn save_thumb(state: &Desktop, local: &Path, settings: &Settings) -> Result<(), String> {
    let kind = media::media_kind(&local.to_string_lossy());
    if !kind.is_image() && !kind.is_video() {
        return Ok(());
    }
    let hashed = tessera_model::metadata::hash_for_upload(local).map_err(ui_err)?;
    let jpeg = if kind.is_image() {
        jpeg_from_image(&fs::read(local).map_err(ui_err)?).map_err(ui_err)?
    } else if let Some(ffmpeg) = state
        .ffmpeg
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        jpeg_from_video(&ffmpeg, local)?
    } else {
        return Ok(());
    };
    store_jpeg(state, &hashed.sha256, &jpeg, settings).await
}

async fn maybe_video_thumb(state: &Desktop, object: &ObjectRecord, raw_url: String) {
    if media::media_kind(&object.logical_path) != MediaKind::VideoNative
        && media::media_kind(&object.logical_path) != MediaKind::VideoRemux
    {
        return;
    }
    let Some(ffmpeg) = state
        .ffmpeg
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    else {
        return;
    };
    let settings = state.read_settings();
    let remote = tessera_model::paths::thumb_remote_path(&object.sha256);
    if settings.thumbnails == "remote"
        && state
            .db
            .objects()
            .ok()
            .is_some_and(|rows| rows.iter().any(|row| row.remote_path == remote))
    {
        return;
    }
    let dir = state.root.join("cache").join("thumb-src");
    let _ = fs::create_dir_all(&dir);
    let output = dir.join(format!("{}.jpg", &object.sha256));
    let ffmpeg_clone = ffmpeg.clone();
    let url = raw_url.clone();
    let out = output.clone();
    let ok = tokio::task::spawn_blocking(move || {
        tessera_model::process::command(ffmpeg_clone)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-ss",
                "0.5",
                "-i",
                &url,
                "-frames:v",
                "1",
                "-vf",
                "scale=320:-2",
            ])
            .arg(&out)
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false);
    if ok {
        if let Ok(bytes) = fs::read(&output) {
            let _ = store_jpeg(state, &object.sha256, &bytes, &settings).await;
        }
    }
}

async fn store_jpeg(
    state: &Desktop,
    sha: &str,
    jpeg: &[u8],
    settings: &Settings,
) -> Result<(), String> {
    let remote = tessera_model::paths::thumb_remote_path(sha);
    if settings.thumbnails == "local" {
        let path = state.root.join("cache").join("thumbs");
        fs::create_dir_all(&path).map_err(ui_err)?;
        fs::write(path.join(format!("{sha}.jpg")), jpeg).map_err(ui_err)?;
        return Ok(());
    }
    let temp = state.root.join("cache").join(format!("upload-{sha}.jpg"));
    fs::write(&temp, jpeg).map_err(ui_err)?;
    state
        .engine()?
        .enqueue_thumb(&temp, &remote)
        .map_err(ui_err)?;
    Ok(())
}

fn machine_name() -> String {
    hostname::get()
        .map(|name| name.to_string_lossy().chars().take(32).collect())
        .unwrap_or_else(|_| "desktop".into())
}

/// Sidecar file stem. The package must not install a file named `ffmpeg`.
const SIDECAR_STEM: &str = "tessera-ffmpeg";

fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("TESSERA_FFMPEG") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    for dir in sidecar_dirs() {
        if let Some(path) = sidecar_in_dir(&dir) {
            return Some(path);
        }
    }
    Some(PathBuf::from(if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    }))
}

fn sidecar_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            // Tauri keeps the `binaries/` prefix from the resource glob, so the
            // sidecar is `<resource-dir>/binaries/tessera-ffmpeg-<target>`.
            for base in [
                exe_dir.to_path_buf(),
                exe_dir.join("../Resources"),
                exe_dir.join("../lib/Tessera"),
                PathBuf::from("/usr/lib/Tessera"),
            ] {
                dirs.push(base.join("binaries"));
                dirs.push(base);
            }
            if let Ok(appdir) = std::env::var("APPDIR") {
                let base = PathBuf::from(appdir).join("usr/lib/Tessera");
                dirs.push(base.join("binaries"));
                dirs.push(base);
            }
        }
    }
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("binaries"));
    dirs
}

fn sidecar_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "ffmpeg" || name == "ffmpeg.exe" || name == "ffprobe" || name == "ffprobe.exe" {
            continue;
        }
        if name.starts_with(SIDECAR_STEM) {
            matches.push((name, path));
        }
    }
    let target = env!("TESSERA_TARGET");
    if let Some((_, path)) = matches.iter().find(|(name, _)| name.contains(target)) {
        return Some(path.clone());
    }
    matches.sort_by(|left, right| left.0.cmp(&right.0));
    matches.into_iter().next().map(|(_, path)| path)
}

impl From<TransferGate> for GateDto {
    fn from(gate: TransferGate) -> Self {
        Self {
            can_upload: gate.can_upload,
            can_download: gate.can_download,
            top_up_required: gate.top_up_required,
            summary: gate.summary,
            uploads_line: gate.uploads_line,
        }
    }
}

impl From<TransferJob> for JobDto {
    fn from(job: TransferJob) -> Self {
        Self {
            id: job.id,
            direction: job.direction.as_str().into(),
            remote_path: job.remote_path,
            bytes_done: job.bytes_done,
            bytes_total: job.bytes_total,
            status: job.status.as_str().into(),
            error: job.error,
        }
    }
}

pub fn run() {
    if std::env::args().any(|arg| arg == "--self-test" || arg == "--version") {
        println!("tessera-desktop {}", env!("CARGO_PKG_VERSION"));
        if let Some(path) = find_ffmpeg() {
            println!("ffmpeg {}", path.display());
        }
        std::process::exit(0);
    }
    #[cfg(unix)]
    install_shutdown_signals();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .setup(|app| {
            let desktop =
                Desktop::open().map_err(|err| -> Box<dyn std::error::Error> { err.into() })?;
            let settings = desktop.read_settings();
            apply_autostart(app.handle(), settings.start_at_login);
            if let Some(icon) = app.default_window_icon().cloned() {
                let _ = tauri::tray::TrayIconBuilder::new()
                    .icon(icon)
                    .tooltip("Tessera")
                    .on_tray_icon_event(|tray, event| {
                        if let tauri::tray::TrayIconEvent::Click {
                            button: tauri::tray::MouseButton::Left,
                            button_state: tauri::tray::MouseButtonState::Up,
                            ..
                        } = event
                        {
                            if let Some(window) = tray.app_handle().get_webview_window("main") {
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                        }
                    })
                    .build(app);
            }
            let _ = APP.set(app.handle().clone());
            app.manage(desktop);
            app_menu::install(app.handle())?;
            // Linux keeps the native title bar. A custom drag region does not
            // move, resize, or close the window reliably under GNOME on Wayland.
            Ok(())
        })
        .on_menu_event(|app, event| {
            app_menu::on_event(app, event.id().as_ref());
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let keep = window
                    .app_handle()
                    .try_state::<Desktop>()
                    .map(|state| state.read_settings().keep_running)
                    .unwrap_or(false);
                if keep {
                    api.prevent_close();
                    let _ = window.hide();
                } else if let Some(state) = window.app_handle().try_state::<Desktop>() {
                    state.shutdown_background();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            session_state,
            begin_signup,
            cancel_signup,
            confirm_signup,
            login,
            logout,
            account,
            update_username,
            browse,
            folder_paths,
            library_total,
            upload_places,
            refresh,
            transfers,
            transfer_action,
            host_os,
            pick_upload,
            pick_folder_upload,
            upload_paths,
            download_selection,
            create_folder,
            remove_folder,
            trash_paths,
            trash_list,
            trash_restore,
            trash_delete,
            trash_empty,
            versions,
            restore_version,
            rename_path,
            move_conflicts,
            move_into,
            play,
            ensure_thumbs,
            settings_get,
            settings_set,
            pick_sync_folder,
            sync_status,
            sync_conflicts,
            sync_add,
            sync_remove,
            sync_pause,
            sync_now,
            sync_dismiss_conflict,
            sync_open_folder,
            drive_status,
            drive_enable,
            drive_disable,
            drive_set_cache_limit,
            drive_clear_cache,
            drive_open,
            save_diagnostics,
            open_topup,
            open_dashboard,
            app_info,
            check_update,
            open_release,
            optimize_preview,
            optimize_run,
            optimize_cancel
        ])
        .build(tauri::generate_context!())
        .expect("error while running Tessera")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(state) = app.try_state::<Desktop>() {
                    state.shutdown_background();
                }
            }
        });
}

#[cfg(unix)]
fn install_shutdown_signals() {
    let mut signals = match signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
    ]) {
        Ok(signals) => signals,
        Err(_) => return,
    };
    std::thread::spawn(move || {
        if signals.forever().next().is_some() {
            if let Some(app) = APP.get() {
                if let Some(state) = app.try_state::<Desktop>() {
                    state.shutdown_background();
                }
            }
            std::process::exit(0);
        }
    });
}

#[cfg(test)]
mod account_isolation_tests {
    use super::should_clear_local_account_data;

    #[test]
    fn unknown_owner_with_local_files_is_cleared_on_sign_in() {
        assert!(should_clear_local_account_data(None, "acct-b", true));
        assert!(!should_clear_local_account_data(None, "acct-b", false));
        assert!(should_clear_local_account_data(
            Some("acct-a"),
            "acct-b",
            true
        ));
        assert!(!should_clear_local_account_data(
            Some("acct-a"),
            "acct-a",
            true
        ));
    }
}

#[cfg(test)]
mod username_tests {
    use super::cached_username;

    #[test]
    fn a_saved_name_is_cached_and_the_account_id_is_not() {
        assert_eq!(cached_username("  Ada  ", "acct-1").as_deref(), Some("Ada"));
        assert_eq!(cached_username("acct-1", "acct-1"), None);
        assert_eq!(cached_username("   ", "acct-1"), None);
    }
}

#[cfg(test)]
mod drive_plain_tests {
    use super::drive_plain;
    use tessera_vfs::VfsError;

    #[test]
    fn missing_linux_fuse_reaches_the_window() {
        let message = "This computer needs the Linux drive helper before Tessera Drive can appear in Files. Files, Sync, Trash, Account, and Optimize storage still work.";
        assert_eq!(drive_plain(VfsError::Message(message.into())), message);
    }

    #[test]
    fn raw_fuse_errors_stay_hidden() {
        let shown = drive_plain(VfsError::Message(
            "fusermount3: No such file or directory (os error 2)".into(),
        ));
        assert_eq!(shown, "Couldn't update Tessera Drive. Try again.");
        assert!(!shown.to_lowercase().contains("fusermount"));
        assert!(!shown.to_lowercase().contains("os error"));
        assert!(!shown.to_lowercase().contains("fuse"));
    }
}

#[cfg(test)]
mod sidecar_tests {
    use super::sidecar_in_dir;
    use std::fs;

    #[test]
    fn sidecar_ignores_a_generic_ffmpeg_name() {
        let dir = std::env::temp_dir().join(format!("tessera-sidecar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("ffmpeg"), b"system").unwrap();
        fs::write(dir.join("ffprobe"), b"system").unwrap();
        assert!(sidecar_in_dir(&dir).is_none());
        fs::write(
            dir.join("tessera-ffmpeg-x86_64-unknown-linux-gnu"),
            b"bundled",
        )
        .unwrap();
        let found = sidecar_in_dir(&dir).unwrap();
        assert!(found
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("tessera-ffmpeg"));
        let _ = fs::remove_dir_all(&dir);
    }
}
