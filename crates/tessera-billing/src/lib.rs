//! HTTP client for `https://tessera.storage/api/v1`.
//!
//! The calls match `tessera-cli` `billing.go` and `seedlogin.go`: `POST /agents`
//! (with the ALTCHA header), `GET /account`, `POST /credentials`,
//! `POST /credentials/recovery`, `POST /credentials/activate`,
//! `POST /credentials/recovery-key`, `POST /auth/recover`,
//! `POST /auth/dashboard-link`, `GET /agents/me`, and `PATCH /agents/me`.
//! Agent keys are sent as `Authorization: Bearer`. `GET` and `PATCH /agents/me`
//! accept that same key.
//! This client does not use the browser session cookie.

mod altcha;
mod recovery;

use std::future::Future;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, ORIGIN};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use tessera_model::{attempt_timeout, retry_auth, AuthDeadline, AUTH_ATTEMPT_TIMEOUT};

pub use recovery::{normalize_phrase, public_hex, recover_message, register_message, sign_hex};

pub const DEFAULT_BILLING_URL: &str = "https://tessera.storage/api/v1";
pub const TOPUP_URL: &str = "https://tessera.storage/topup";
pub const ACCOUNT_PAGE: &str = "https://tessera.storage/account";

#[derive(Debug, Clone, thiserror::Error)]
pub enum BillingError {
    #[error("{code} (HTTP {status})")]
    Status {
        status: u16,
        code: String,
        body: String,
    },
    #[error("billing API request failed: {0}")]
    Transport(String),
    #[error("decode billing API response: {0}")]
    Decode(String),
}

impl BillingError {
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Status { code, .. } if !code.is_empty() => Some(code),
            _ => None,
        }
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn is_identity_not_found(&self) -> bool {
        self.status() == Some(404) && self.code() == Some("identity_not_found")
    }

    /// Connect failures, timeouts, and 502/503/504. A rejected sign-in is not temporary.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Transport(_) => true,
            Self::Status { status, .. } => matches!(*status, 408 | 429 | 502 | 503 | 504),
            Self::Decode(_) => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecoveryMaterial {
    pub app_id: String,
    pub public_key: String,
    pub connect_key: String,
}

#[derive(Debug, Clone)]
pub struct RecoveredAccount {
    pub account_id: String,
    pub api_key: String,
}

#[derive(Clone)]
pub struct BillingClient {
    base: String,
    agent_key: String,
    http: reqwest::Client,
    /// Shared across the steps of one sign-in so they stop together.
    action_deadline: Option<AuthDeadline>,
}

impl BillingClient {
    pub fn new(base: impl Into<String>) -> Self {
        let base = base.into().trim_end_matches('/').to_string();
        Self {
            base,
            agent_key: String::new(),
            http: reqwest::Client::builder()
                .timeout(AUTH_ATTEMPT_TIMEOUT)
                .user_agent(concat!("tessera-desktop/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("reqwest client"),
            action_deadline: None,
        }
    }

    pub fn bind_deadline(&mut self, deadline: AuthDeadline) {
        self.action_deadline = Some(deadline);
    }

    pub fn has_deadline(&self) -> bool {
        self.action_deadline.is_some()
    }

    pub fn clear_deadline(&mut self) {
        self.action_deadline = None;
    }

    pub fn deadline_for_sign_in(&self) -> AuthDeadline {
        self.deadline()
    }

    fn deadline(&self) -> AuthDeadline {
        self.action_deadline
            .clone()
            .unwrap_or_else(AuthDeadline::login)
    }

    pub fn from_env() -> Self {
        let base = std::env::var("TESSERA_BILLING_URL")
            .unwrap_or_else(|_| DEFAULT_BILLING_URL.to_string());
        Self::new(base)
    }

    pub fn set_agent_key(&mut self, key: impl Into<String>) {
        self.agent_key = key.into();
    }

    pub fn agent_key(&self) -> &str {
        &self.agent_key
    }

    pub async fn create_agent(
        &self,
        name: &str,
        contact_email: &str,
    ) -> Result<(String, String), BillingError> {
        let mut body = serde_json::Map::new();
        if !name.is_empty() {
            body.insert("name".into(), json!(name));
        }
        if !contact_email.is_empty() {
            body.insert("contact_email".into(), json!(contact_email));
        }
        let altcha = self.altcha_header().await;
        let value = self
            .request(
                Method::POST,
                "/agents",
                Some(Value::Object(body)),
                false,
                altcha.as_deref(),
            )
            .await?;
        let account_id = string_field(&value, "account_id")?;
        let api_key = string_field(&value, "api_key")?;
        Ok((account_id, api_key))
    }

    /// The signed-in account row, including `display_name`.
    /// The same bearer key as [`Self::account`] is sent.
    /// Replace the signed-in profile name. The body is `{"display_name": ...}`.
    pub async fn update_display_name(&self, display_name: &str) -> Result<Value, BillingError> {
        let base = self.clone();
        let display_name = display_name.to_string();
        self.retry_op(move || {
            let client = base.clone();
            let display_name = display_name.clone();
            async move {
                client
                    .request(
                        Method::PATCH,
                        "/agents/me",
                        Some(json!({ "display_name": display_name })),
                        true,
                        None,
                    )
                    .await
            }
        })
        .await
    }

    pub async fn agent_profile(&self) -> Result<Value, BillingError> {
        let base = self.clone();
        self.retry_op(move || {
            let client = base.clone();
            async move {
                client
                    .request(Method::GET, "/agents/me", None, true, None)
                    .await
            }
        })
        .await
    }

    pub async fn account(&self) -> Result<Value, BillingError> {
        let base = self.clone();
        self.retry_op(move || {
            let client = base.clone();
            async move { client.account_once().await }
        })
        .await
    }

    /// One account read, for a transfer that should not wait out a full sign-in budget.
    pub async fn account_once(&self) -> Result<Value, BillingError> {
        self.request(Method::GET, "/account", None, true, None)
            .await
    }

    pub async fn credentials(&self) -> Result<String, BillingError> {
        let base = self.clone();
        let value = self
            .retry_op(move || {
                let client = base.clone();
                async move {
                    client
                        .request(Method::POST, "/credentials", Some(json!({})), true, None)
                        .await
                }
            })
            .await?;
        string_field(&value, "connect_key")
    }

    pub async fn recovery_credential(&self) -> Result<RecoveryMaterial, BillingError> {
        let base = self.clone();
        let value = self
            .retry_op(move || {
                let client = base.clone();
                async move {
                    client
                        .request(
                            Method::POST,
                            "/credentials/recovery",
                            Some(json!({})),
                            true,
                            None,
                        )
                        .await
                }
            })
            .await?;
        Ok(RecoveryMaterial {
            app_id: value
                .get("app_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            public_key: value
                .get("public_key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            connect_key: string_field(&value, "connect_key")?,
        })
    }

    pub async fn activate(&self) -> Result<(), BillingError> {
        let base = self.clone();
        self.retry_op(move || {
            let client = base.clone();
            async move {
                client
                    .request(Method::POST, "/credentials/activate", None, true, None)
                    .await
            }
        })
        .await?;
        Ok(())
    }

    pub async fn register_recovery_key(
        &self,
        phrase: &str,
        account_id: &str,
        timestamp: i64,
    ) -> Result<(), BillingError> {
        let pk = public_hex(phrase);
        let signature = sign_hex(phrase, &register_message(account_id, &pk, timestamp));
        self.request(
            Method::POST,
            "/credentials/recovery-key",
            Some(json!({ "recovery_public_key": pk, "timestamp": timestamp, "signature": signature })),
            true,
            None,
        )
        .await?;
        Ok(())
    }

    pub async fn recover(
        &self,
        phrase: &str,
        _timestamp: i64,
    ) -> Result<RecoveredAccount, BillingError> {
        // Each try signs again. A time-limited signature from the first try
        // would be stale after a 45 second timeout.
        let phrase = phrase.to_string();
        let base = self.clone();
        let value = self
            .retry_op(move || {
                let phrase = phrase.clone();
                let client = base.clone();
                async move {
                    let timestamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let pk = public_hex(&phrase);
                    let signature = sign_hex(&phrase, &recover_message(&pk, timestamp));
                    client
                        .request(
                            Method::POST,
                            "/auth/recover",
                            Some(json!({
                                "recovery_public_key": pk,
                                "timestamp": timestamp,
                                "signature": signature
                            })),
                            false,
                            None,
                        )
                        .await
                }
            })
            .await?;
        Ok(RecoveredAccount {
            account_id: string_field(&value, "account_id")?,
            api_key: string_field(&value, "api_key")?,
        })
    }

    pub async fn dashboard_link(&self) -> Result<String, BillingError> {
        let base = self.clone();
        let value = self
            .retry_op(move || {
                let client = base.clone();
                async move {
                    client
                        .request(Method::POST, "/auth/dashboard-link", None, true, None)
                        .await
                }
            })
            .await?;
        string_field(&value, "url")
    }

    async fn retry_op<T, F, Fut>(&self, op: F) -> Result<T, BillingError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, BillingError>>,
    {
        let deadline = self.deadline();
        retry_auth(&deadline, op, BillingError::is_transient, || {
            BillingError::Transport("operation timed out".into())
        })
        .await
    }

    async fn altcha_header(&self) -> Option<String> {
        let url = format!("{}/auth/altcha-challenge", self.base);
        let response = self.http.get(url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let challenge: altcha::Challenge = response.json().await.ok()?;
        altcha::solve(&challenge).ok()
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        auth: bool,
        altcha: Option<&str>,
    ) -> Result<Value, BillingError> {
        let url = format!("{}{path}", self.base);
        let mut builder = self
            .http
            .request(method, &url)
            .header("accept", "application/json");
        if let Some(body) = &body {
            builder = builder.header(CONTENT_TYPE, "application/json").json(body);
        }
        if auth {
            if self.agent_key.is_empty() {
                return Err(BillingError::Status {
                    status: 401,
                    code: "no_credentials".into(),
                    body: String::new(),
                });
            }
            builder = builder.header(AUTHORIZATION, format!("Bearer {}", self.agent_key));
        }
        if let Some(token) = altcha {
            builder = builder.header("X-Altcha", token);
        }
        if let Some(origin) = origin_of(&self.base) {
            builder = builder.header(ORIGIN, origin);
        }
        let response = builder
            .timeout(attempt_timeout(&self.deadline()))
            .send()
            .await
            .map_err(|err| BillingError::Transport(err.to_string()))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|err| BillingError::Transport(err.to_string()))?;
        if !status.is_success() {
            return Err(parse_error(status, &bytes));
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|err| BillingError::Decode(err.to_string()))
    }
}

/// Headless approval of an indexer connection request. Same request as
/// `tessera-cli` `approveConnectURL`: POST `{"approve":true}` with the connect
/// key as the Basic auth password and an empty username.
pub async fn approve_connect(url: &str, connect_key: &str) -> Result<(), BillingError> {
    let http = reqwest::Client::builder()
        .timeout(AUTH_ATTEMPT_TIMEOUT)
        .build()
        .map_err(|err| BillingError::Transport(err.to_string()))?;
    let response = http
        .post(url)
        .basic_auth("", Some(connect_key))
        .header(CONTENT_TYPE, "application/json")
        .body(r#"{"approve":true}"#)
        .send()
        .await
        .map_err(|err| BillingError::Transport(err.to_string()))?;
    let status = response.status();
    if status.is_success() {
        Ok(())
    } else {
        let body = response.text().await.unwrap_or_default();
        Err(BillingError::Status {
            status: status.as_u16(),
            code: format!("approve_http_{}", status.as_u16()),
            body,
        })
    }
}

fn origin_of(base: &str) -> Option<String> {
    let url = reqwest::Url::parse(base).ok()?;
    Some(format!("{}://{}", url.scheme(), url.host_str()?))
}

/// Name shown as Username. An empty name, or the account id stored when no
/// name was chosen, is not a real name.
pub fn choose_username(
    profile_display_name: Option<&str>,
    account_name: Option<&str>,
    account_ids: &[&str],
    local_name: &str,
) -> String {
    if let Some(name) = profile_display_name.and_then(|name| real_display_name(name, account_ids)) {
        return name;
    }
    if let Some(name) = real_display_name(local_name, account_ids) {
        return name;
    }
    account_name
        .and_then(|name| real_display_name(name, account_ids))
        .unwrap_or_default()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayNameError {
    Empty,
    TooLong,
    Unsupported,
}

impl std::fmt::Display for DisplayNameError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "Enter a username.",
            Self::TooLong => "Use 64 characters or fewer.",
            Self::Unsupported => "That username can't include a line break or a hidden character.",
        })
    }
}

/// Trim a username and reject an empty name, a name over 64 characters, or a line break.
pub fn normalize_display_name(raw: &str) -> Result<String, DisplayNameError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(DisplayNameError::Empty);
    }
    if name.chars().count() > 64 {
        return Err(DisplayNameError::TooLong);
    }
    if name
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return Err(DisplayNameError::Unsupported);
    }
    Ok(name.to_string())
}

/// A sentence for a failed username save. It never includes a status code or a web address.
pub fn username_rejection(err: &BillingError) -> String {
    match err {
        BillingError::Transport(_) => {
            "Couldn't reach Tessera. Check your internet connection and try again.".into()
        }
        BillingError::Decode(_) => "Couldn't save that username. Try again.".into(),
        BillingError::Status { status, .. } => match *status {
            422 => "That username isn't valid. Try a different one.".into(),
            401 => "Sign in again to change your username.".into(),
            403 => "This account is closed.".into(),
            408 | 429 | 502 | 503 | 504 => {
                "Tessera is busy right now. Please try again in a minute.".into()
            }
            _ => "Couldn't save that username. Try again.".into(),
        },
    }
}

/// The name to show after this computer saved a username.
/// `previous` is the name shown before that save. A profile read that still
/// has `previous` keeps the saved name. A different new profile name wins.
/// The bool is true when `previous` should be forgotten.
pub fn username_after_edit(
    profile_display_name: Option<&str>,
    remembered: &str,
    previous: &str,
    account_ids: &[&str],
) -> (String, bool) {
    let Some(saved) = real_display_name(remembered, account_ids) else {
        return (
            choose_username(profile_display_name, None, account_ids, remembered),
            true,
        );
    };
    match profile_display_name.and_then(|name| real_display_name(name, account_ids)) {
        Some(name) if name == saved => (saved, true),
        Some(name) if name == previous => (saved, false),
        None => (saved, false),
        Some(other) => (other, true),
    }
}

fn real_display_name(candidate: &str, account_ids: &[&str]) -> Option<String> {
    let name = candidate.trim();
    if name.is_empty() {
        return None;
    }
    let placeholder = account_ids.iter().any(|id| {
        let id = id.trim();
        !id.is_empty() && name.eq_ignore_ascii_case(id)
    });
    if placeholder {
        None
    } else {
        Some(name.to_string())
    }
}

fn string_field(value: &Value, key: &str) -> Result<String, BillingError> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| BillingError::Decode(format!("response is missing {key}")))
}

fn parse_error(status: StatusCode, body: &[u8]) -> BillingError {
    let text = String::from_utf8_lossy(body).trim().to_string();
    let mut code = String::new();
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        if let Some(detail) = value.get("detail") {
            if let Some(object) = detail.as_object() {
                if let Some(error) = object.get("error").and_then(|v| v.as_str()) {
                    code = error.to_string();
                }
            } else if let Some(error) = detail.as_str() {
                code = error.to_string();
            }
        }
        if code.is_empty() {
            if let Some(error) = value.get("error").and_then(|v| v.as_str()) {
                code = error.to_string();
            }
        }
    }
    if code.is_empty() {
        code = text.chars().take(200).collect();
    }
    BillingError::Status {
        status: status.as_u16(),
        code,
        body: text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::routing::{get, patch, post};
    use axum::{Json, Router};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Default, Clone)]
    struct Seen {
        altcha: Arc<Mutex<bool>>,
        auth: Arc<Mutex<String>>,
    }

    async fn challenge() -> Json<Value> {
        let salt = "desk";
        let mut hasher = sha2::Sha256::new();
        use sha2::Digest;
        hasher.update(salt.as_bytes());
        hasher.update(b"3");
        Json(json!({
            "algorithm": "SHA-256",
            "challenge": hex::encode(hasher.finalize()),
            "maxnumber": 10,
            "salt": salt,
            "signature": "sig",
        }))
    }

    async fn agents(
        State(seen): State<Seen>,
        headers: axum::http::HeaderMap,
        body: Json<Value>,
    ) -> Json<Value> {
        *seen.altcha.lock().unwrap() = headers.get("x-altcha").is_some();
        assert_eq!(body["name"], "desk");
        Json(json!({"account_id": "acct_test", "api_key": "tsk_test"}))
    }

    async fn account(State(seen): State<Seen>, headers: axum::http::HeaderMap) -> Json<Value> {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        *seen.auth.lock().unwrap() = auth;
        Json(json!({"billing_id": "acct_test", "balance_usd": "0.00", "status": "active"}))
    }

    async fn missing() -> (StatusCode, Json<Value>) {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": {"error": "identity_not_found"}})),
        )
    }

    #[tokio::test]
    async fn signup_and_account_match_the_cli_shapes() {
        let seen = Seen::default();
        let app = Router::new()
            .route("/auth/altcha-challenge", get(challenge))
            .route("/agents", post(agents))
            .route("/account", get(account))
            .route("/credentials/recovery", post(missing))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut client = BillingClient::new(format!("http://127.0.0.1:{port}"));
        let (account_id, api_key) = client.create_agent("desk", "").await.unwrap();
        assert_eq!(account_id, "acct_test");
        assert_eq!(api_key, "tsk_test");
        assert!(*seen.altcha.lock().unwrap());
        client.set_agent_key(api_key);
        let account = client.account().await.unwrap();
        assert_eq!(account["balance_usd"], "0.00");
        assert_eq!(seen.auth.lock().unwrap().as_str(), "Bearer tsk_test");
        let err = client.recovery_credential().await.unwrap_err();
        assert!(err.is_identity_not_found());
    }

    #[tokio::test]
    async fn a_rejected_sign_in_is_not_retried() {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = hits.clone();
        let app = Router::new().route(
            "/auth/recover",
            post(move || {
                let seen = seen.clone();
                async move {
                    seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"detail": {"error": "invalid_signature"}})),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = BillingClient::new(format!("http://127.0.0.1:{port}"));
        let err = client.recover("desk test", 0).await.unwrap_err();
        assert_eq!(err.status(), Some(401));
        assert!(!err.is_transient());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        let plain = tessera_model::plain_window_error(&err.to_string());
        assert_eq!(plain, tessera_model::REJECTED_MESSAGE);
        assert!(!plain.contains("401"));
        assert!(!plain.contains("HTTP"));
    }

    #[tokio::test]
    async fn recover_retries_a_bad_gateway_and_signs_again() {
        let hits = Arc::new(Mutex::new(Vec::<(i64, String)>::new()));
        let seen = hits.clone();
        let app = Router::new().route(
            "/auth/recover",
            post(move |body: Json<Value>| {
                let seen = seen.clone();
                async move {
                    let timestamp = body["timestamp"].as_i64().unwrap_or(0);
                    let signature = body["signature"].as_str().unwrap_or("").to_string();
                    let mut guard = seen.lock().unwrap();
                    guard.push((timestamp, signature));
                    let n = guard.len();
                    drop(guard);
                    if n < 3 {
                        (
                            StatusCode::BAD_GATEWAY,
                            Json(json!({"error": "bad gateway"})),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({"account_id": "acct_test", "api_key": "tsk_test"})),
                        )
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut client = BillingClient::new(format!("http://127.0.0.1:{port}"));
        client.bind_deadline(tessera_model::AuthDeadline::with_pace(
            tessera_model::AuthPace::spaced(vec![
                Duration::from_millis(1100),
                Duration::from_millis(1100),
                Duration::from_millis(1100),
            ]),
        ));
        let recovered = client.recover("desk test", 0).await.unwrap();
        assert_eq!(recovered.account_id, "acct_test");
        let guard = hits.lock().unwrap();
        assert_eq!(guard.len(), 3, "a 502 is tried again");
        assert_ne!(guard[0].0, guard[1].0, "the timestamp is signed again");
        assert_ne!(guard[1].0, guard[2].0);
        assert_ne!(
            guard[0].1, guard[1].1,
            "the signature changes with the timestamp"
        );
    }

    #[test]
    fn username_ignores_a_blank_name_and_the_account_id() {
        let ids = ["AGNT-abc123", "acct_test"];
        assert_eq!(choose_username(Some("Ada"), None, &ids, "Local"), "Ada");
        assert_eq!(choose_username(Some("  AGNT-abc123  "), None, &ids, ""), "");
        assert_eq!(
            choose_username(Some("agnt-abc123"), None, &ids, "Ada"),
            "Ada"
        );
        assert_eq!(choose_username(Some(""), Some("  "), &ids, "   "), "");
        assert_eq!(
            choose_username(None, Some("From account"), &ids, "Local"),
            "Local"
        );
        assert_eq!(
            choose_username(None, Some("From account"), &ids, ""),
            "From account"
        );
        assert_eq!(choose_username(None, None, &ids, "  Local  "), "Local");
    }

    #[test]
    fn a_failed_profile_read_keeps_the_known_username() {
        let ids = ["AGNT-abc123"];
        assert_eq!(
            choose_username(None, None, &ids, "Tessera Corp"),
            "Tessera Corp"
        );
        assert_eq!(
            choose_username(Some("AGNT-abc123"), None, &ids, "Tessera Corp"),
            "Tessera Corp"
        );
        assert_eq!(
            choose_username(Some("agnt-abc123"), Some(""), &ids, "Tessera Corp"),
            "Tessera Corp"
        );
        assert_eq!(
            choose_username(Some("Newer Name"), None, &ids, "Tessera Corp"),
            "Newer Name"
        );
    }

    #[tokio::test]
    async fn agent_profile_uses_the_same_bearer_key_as_account() {
        let seen = Seen::default();
        let app = Router::new()
            .route(
                "/agents/me",
                get({
                    let seen = seen.clone();
                    move |headers: axum::http::HeaderMap| {
                        let seen = seen.clone();
                        async move {
                            let auth = headers
                                .get("authorization")
                                .and_then(|value| value.to_str().ok())
                                .unwrap_or("")
                                .to_string();
                            *seen.auth.lock().unwrap() = auth;
                            Json(json!({
                                "billing_id": "AGNT-abc123",
                                "display_name": "Ada"
                            }))
                        }
                    }
                }),
            )
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut client = BillingClient::new(format!("http://127.0.0.1:{port}"));
        client.set_agent_key("tsk_test");
        let profile = client.agent_profile().await.unwrap();
        assert_eq!(profile["display_name"], "Ada");
        assert_eq!(seen.auth.lock().unwrap().as_str(), "Bearer tsk_test");
    }

    #[test]
    fn display_name_rules_match_the_profile_update() {
        assert_eq!(normalize_display_name("  Ada  ").unwrap(), "Ada");
        assert_eq!(
            normalize_display_name("   ").unwrap_err(),
            DisplayNameError::Empty
        );
        assert_eq!(
            normalize_display_name(&"a".repeat(65)).unwrap_err(),
            DisplayNameError::TooLong
        );
        assert_eq!(
            normalize_display_name(&"a".repeat(64))
                .unwrap()
                .chars()
                .count(),
            64
        );
        assert_eq!(
            normalize_display_name("Ada\nCorp").unwrap_err(),
            DisplayNameError::Unsupported
        );
        assert_eq!(
            normalize_display_name("Ada\u{2028}Corp").unwrap_err(),
            DisplayNameError::Unsupported
        );
        let rejected = BillingError::Status {
            status: 422,
            code: "invalid".into(),
            body: String::new(),
        };
        let message = username_rejection(&rejected);
        assert!(!message.to_lowercase().contains("http"));
        assert!(!message.contains("422"));
        assert_eq!(message, "That username isn't valid. Try a different one.");
        assert_eq!(
            username_rejection(&BillingError::Decode("missing display_name".into())),
            "Couldn't save that username. Try again."
        );
        assert_eq!(
            DisplayNameError::Unsupported.to_string(),
            "That username can't include a line break or a hidden character."
        );
        assert_eq!(
            username_rejection(&BillingError::Status {
                status: 401,
                code: "unauthorized".into(),
                body: String::new(),
            }),
            "Sign in again to change your username."
        );
        assert_eq!(
            username_rejection(&BillingError::Status {
                status: 403,
                code: "account_closed".into(),
                body: String::new(),
            }),
            "This account is closed."
        );
        let offline = username_rejection(&BillingError::Transport("connection refused".into()));
        assert!(!offline.contains("connection refused"));
    }

    #[test]
    fn a_saved_username_stays_until_the_profile_catches_up() {
        let ids = ["acct-1"];
        assert_eq!(
            username_after_edit(Some("Harbor"), "North", "Harbor", &ids),
            ("North".into(), false)
        );
        assert_eq!(
            username_after_edit(Some("North"), "North", "Harbor", &ids),
            ("North".into(), true)
        );
        assert_eq!(
            username_after_edit(Some("West"), "North", "Harbor", &ids),
            ("West".into(), true)
        );
        assert_eq!(
            username_after_edit(None, "North", "Harbor", &ids),
            ("North".into(), false)
        );
        assert_eq!(
            username_after_edit(Some("acct-1"), "North", "Harbor", &ids),
            ("North".into(), false)
        );
    }

    #[tokio::test]
    async fn update_display_name_sends_the_bearer_key_and_the_new_name() {
        let seen = Seen::default();
        let body = Arc::new(Mutex::new(String::new()));
        let recorded = body.clone();
        let app = Router::new()
            .route(
                "/agents/me",
                patch({
                    let seen = seen.clone();
                    move |headers: axum::http::HeaderMap, payload: Json<Value>| {
                        let seen = seen.clone();
                        let recorded = recorded.clone();
                        async move {
                            let auth = headers
                                .get("authorization")
                                .and_then(|value| value.to_str().ok())
                                .unwrap_or("")
                                .to_string();
                            *seen.auth.lock().unwrap() = auth;
                            *recorded.lock().unwrap() =
                                payload["display_name"].as_str().unwrap_or("").to_string();
                            Json(json!({
                                "billing_id": "AGNT-abc123",
                                "display_name": payload["display_name"].as_str().unwrap_or("")
                            }))
                        }
                    }
                }),
            )
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut client = BillingClient::new(format!("http://127.0.0.1:{port}"));
        client.set_agent_key("tsk_saved");
        let profile = client.update_display_name("Tessera Corp").await.unwrap();
        assert_eq!(profile["display_name"], "Tessera Corp");
        assert_eq!(seen.auth.lock().unwrap().as_str(), "Bearer tsk_saved");
        assert_eq!(body.lock().unwrap().as_str(), "Tessera Corp");
    }
}
