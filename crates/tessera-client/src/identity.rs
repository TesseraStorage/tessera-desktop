//! Signup and phrase login. The HTTP calls and the indexer approval match
//! `tessera signup` and `tessera login "<12 words>"`.

use rand::RngCore;
use tessera_billing::{approve_connect, BillingClient, BillingError};
use tessera_model::{
    auth_failure_is_transient, note_auth_failure, retry_auth, AuthDeadline, BUSY_MESSAGE,
};
use tessera_storage::{validate_recovery_phrase, AppKey, AppMetadata, Builder, Hash256};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

const INDEXER_DEFAULT: &str = "https://index.tessera.storage";

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("{0}")]
    Billing(#[from] BillingError),
    #[error("{0}")]
    Sdk(String),
    #[error("the recovery phrase does not match this account")]
    PhraseMismatch,
    #[error("{0}")]
    Message(String),
}

pub struct SessionSecrets {
    pub account_id: String,
    pub app_id: String,
    pub api_key: String,
    pub app_key: [u8; 32],
    pub warning: Option<String>,
}

impl Drop for SessionSecrets {
    fn drop(&mut self) {
        self.app_key.zeroize();
        self.api_key.zeroize();
    }
}

pub fn indexer_url() -> String {
    std::env::var("TESSERA_INDEXER_URL").unwrap_or_else(|_| INDEXER_DEFAULT.to_string())
}

pub async fn signup(
    billing: &mut BillingClient,
    name: &str,
    phrase: &str,
) -> Result<SessionSecrets, ClientError> {
    let created = ensure_deadline(billing);
    let result = signup_inner(billing, name, phrase).await;
    if created {
        billing.clear_deadline();
    }
    result
}

async fn signup_inner(
    billing: &mut BillingClient,
    name: &str,
    phrase: &str,
) -> Result<SessionSecrets, ClientError> {
    check_phrase(phrase)?;
    let (account_id, api_key) = billing.create_agent(name, "").await?;
    billing.set_agent_key(api_key.clone());
    match billing.recovery_credential().await {
        Err(err) if err.is_identity_not_found() => {}
        Ok(_) => {
            return Err(ClientError::Message(
                "This account is already set up. Sign in with the recovery phrase."
                    .into(),
            ))
        }
        Err(err) => return Err(err.into()),
    }
    let connect_key = billing.credentials().await?;
    let app_id = random_app_id();
    let (app_id, app_key) = register(billing, phrase, &app_id, &connect_key, None).await?;
    activate_like_cli(billing).await?;
    let warning = match billing
        .register_recovery_key(phrase, &account_id, now_ts())
        .await
    {
        Ok(()) => None,
        Err(err) => {
            note_auth_failure(&err.to_string());
            Some(format!(
                "Account {account_id} was created. Signing in on another computer with the recovery phrase is not ready yet."
            ))
        }
    };
    Ok(SessionSecrets {
        account_id,
        app_id,
        api_key,
        app_key,
        warning,
    })
}

pub async fn login_with_phrase(
    billing: &mut BillingClient,
    phrase: &str,
) -> Result<SessionSecrets, ClientError> {
    let created = ensure_deadline(billing);
    let result = login_inner(billing, phrase).await;
    if created {
        billing.clear_deadline();
    }
    result
}

async fn login_inner(
    billing: &mut BillingClient,
    phrase: &str,
) -> Result<SessionSecrets, ClientError> {
    check_phrase(phrase)?;
    let recovered = billing.recover(phrase, now_ts()).await?;
    billing.set_agent_key(recovered.api_key.clone());
    let material = billing.recovery_credential().await?;
    if material.app_id.is_empty() {
        return Err(ClientError::Message(
            "Couldn't finish signing in. Try again.".into(),
        ));
    }
    let expected = if material.public_key.is_empty() {
        None
    } else {
        Some(material.public_key)
    };
    let (app_id, app_key) = register(
        billing,
        phrase,
        &material.app_id,
        &material.connect_key,
        expected,
    )
    .await?;
    activate_like_cli(billing).await?;
    let _ = billing
        .register_recovery_key(phrase, &recovered.account_id, now_ts())
        .await;
    Ok(SessionSecrets {
        account_id: recovered.account_id,
        app_id,
        api_key: recovered.api_key,
        app_key,
        warning: None,
    })
}

pub async fn connect_sdk(
    app_id_hex: &str,
    app_key: &[u8; 32],
) -> Result<tessera_storage::Sdk, ClientError> {
    connect_sdk_until(app_id_hex, app_key, &indexer_url(), &AuthDeadline::login()).await
}

pub async fn connect_sdk_until(
    app_id_hex: &str,
    app_key: &[u8; 32],
    indexer: &str,
    deadline: &AuthDeadline,
) -> Result<tessera_storage::Sdk, ClientError> {
    let app_id_hex = app_id_hex.to_string();
    let app_key = *app_key;
    let indexer = indexer.to_string();
    retry_auth(
        deadline,
        move || {
            let app_id_hex = app_id_hex.clone();
            let indexer = indexer.clone();
            async move { connect_once(&app_id_hex, &app_key, &indexer).await }
        },
        client_transient,
        || ClientError::Message(BUSY_MESSAGE.into()),
    )
    .await
}

async fn connect_once(
    app_id_hex: &str,
    app_key: &[u8; 32],
    indexer: &str,
) -> Result<tessera_storage::Sdk, ClientError> {
    let app_id = parse_hash(app_id_hex)?;
    let builder =
        Builder::new(indexer, metadata(app_id)).map_err(|err| ClientError::Sdk(err.to_string()))?;
    let key = AppKey::import(*app_key);
    // `connected` signs GET /auth/check on this call. A retry calls it again.
    match builder
        .connected(&key)
        .await
        .map_err(|err| ClientError::Sdk(err.to_string()))?
    {
        Some(sdk) => Ok(sdk),
        None => Err(ClientError::Message(
            "the saved key was rejected; sign in with the recovery phrase".into(),
        )),
    }
}

async fn register(
    billing: &BillingClient,
    phrase: &str,
    app_id_hex: &str,
    connect_key: &str,
    expected_public: Option<String>,
) -> Result<(String, [u8; 32]), ClientError> {
    let phrase = phrase.to_string();
    let app_id_hex = app_id_hex.to_string();
    let connect_key = connect_key.to_string();
    let deadline = billing.deadline_for_sign_in();
    retry_auth(
        &deadline,
        move || {
            let phrase = phrase.clone();
            let app_id_hex = app_id_hex.clone();
            let connect_key = connect_key.clone();
            let expected_public = expected_public.clone();
            async move {
                register_once(
                    &phrase,
                    &app_id_hex,
                    &connect_key,
                    expected_public.as_deref(),
                )
                .await
            }
        },
        client_transient,
        || ClientError::Message(BUSY_MESSAGE.into()),
    )
    .await
}

async fn register_once(
    phrase: &str,
    app_id_hex: &str,
    connect_key: &str,
    expected_public: Option<&str>,
) -> Result<(String, [u8; 32]), ClientError> {
    let app_id = parse_hash(app_id_hex)?;
    let builder = Builder::new(indexer_url(), metadata(app_id))
        .map_err(|err| ClientError::Sdk(err.to_string()))?;
    let builder = builder
        .request_connection()
        .await
        .map_err(|err| ClientError::Sdk(err.to_string()))?;
    let url = builder.response_url().to_string();
    approve_connect(&url, connect_key).await?;
    let builder = builder
        .wait_for_approval()
        .await
        .map_err(|err| ClientError::Sdk(err.to_string()))?;
    let sdk = builder.register(phrase).await.map_err(|err| {
        let text = err.to_string();
        if expected_public.is_some() && text.to_lowercase().contains("used") {
            ClientError::PhraseMismatch
        } else {
            ClientError::Sdk(text)
        }
    })?;
    let app_key = sdk.app_key().export();
    if let Some(expected) = expected_public {
        if !public_keys_match(expected, &sdk.app_key().public_key()) {
            return Err(ClientError::PhraseMismatch);
        }
    }
    // Drop the temporary SDK. The caller connects again from the exported key.
    drop(sdk);
    let _ = CancellationToken::new();
    Ok((app_id_hex.to_string(), app_key))
}

fn metadata(id: Hash256) -> AppMetadata {
    AppMetadata {
        id,
        name: "Tessera Desktop",
        description: "Tessera desktop client",
        service_url: "https://tessera.storage",
        logo_url: None,
        callback_url: None,
    }
}

/// `POST /credentials/activate` returns 409 `already_registered` once the
/// identity is linked. The CLI treats that as success on the next login.
async fn activate_like_cli(billing: &BillingClient) -> Result<(), ClientError> {
    match billing.activate().await {
        Ok(()) => Ok(()),
        Err(err) if err.code() == Some("already_registered") => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn check_phrase(phrase: &str) -> Result<(), ClientError> {
    let words = tessera_billing::normalize_phrase(phrase);
    if words.split(' ').count() != 12 {
        return Err(ClientError::Message(
            "A recovery phrase has 12 words. Check how many you typed.".into(),
        ));
    }
    validate_recovery_phrase(&words).map_err(|err| ClientError::Message(err.to_string()))
}

fn random_app_id() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn parse_hash(hex_str: &str) -> Result<Hash256, ClientError> {
    let bytes = hex::decode(hex_str.trim()).map_err(|_| ClientError::Message("Couldn't finish signing in. Try again.".into()))?;
    if bytes.len() != 32 {
        return Err(ClientError::Message("Couldn't finish signing in. Try again.".into()));
    }
    let mut array = [0u8; 32];
    array.copy_from_slice(&bytes);
    Ok(Hash256::new(array))
}

fn public_keys_match(expected: &str, actual: &tessera_storage::PublicKey) -> bool {
    let actual_hex = hex::encode(actual.as_ref());
    let expected = expected.trim();
    let expected = expected.strip_prefix("ed25519:").unwrap_or(expected);
    expected.eq_ignore_ascii_case(&actual_hex)
}

fn ensure_deadline(billing: &mut BillingClient) -> bool {
    if billing.has_deadline() {
        false
    } else {
        billing.bind_deadline(AuthDeadline::login());
        true
    }
}

fn client_transient(err: &ClientError) -> bool {
    match err {
        ClientError::PhraseMismatch | ClientError::Message(_) => false,
        ClientError::Billing(err) => err.is_transient(),
        ClientError::Sdk(text) => auth_failure_is_transient(text),
    }
}

fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::extract::Query;
    use axum::routing::get;
    use axum::{http::StatusCode, Router};
    use tessera_model::AuthPace;

    #[tokio::test]
    async fn a_wrong_phrase_is_not_retried() {
        let mut calls = 0;
        let err = retry_auth(
            &AuthDeadline::login(),
            || {
                calls += 1;
                async { Err::<(), _>(ClientError::PhraseMismatch) }
            },
            client_transient,
            || ClientError::Message(BUSY_MESSAGE.into()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ClientError::PhraseMismatch));
        assert_eq!(calls, 1);
        assert_eq!(
            tessera_model::plain_window_error(&err.to_string()),
            tessera_model::REJECTED_MESSAGE
        );
    }

    #[tokio::test]
    async fn auth_check_retries_a_gateway_error_and_signs_again() {
        let hits = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen = hits.clone();
        let app = Router::new().route(
            "/auth/check",
            get(move |Query(query): Query<HashMap<String, String>>| {
                let seen = seen.clone();
                async move {
                    let sv = query.get("sv").cloned().unwrap_or_default();
                    let ss = query.get("ss").cloned().unwrap_or_default();
                    assert!(
                        query.contains_key("sc"),
                        "credential is part of the signed url"
                    );
                    assert!(!sv.is_empty() && !ss.is_empty());
                    let mut guard = seen.lock().unwrap();
                    guard.push((sv, ss));
                    let n = guard.len();
                    drop(guard);
                    if n < 3 {
                        StatusCode::BAD_GATEWAY
                    } else {
                        StatusCode::NO_CONTENT
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let deadline = AuthDeadline::with_pace(AuthPace::spaced(vec![
            Duration::from_millis(1100),
            Duration::from_millis(1100),
            Duration::from_millis(1100),
        ]));
        let app_id = hex::encode([9u8; 32]);
        let key = [4u8; 32];
        connect_sdk_until(
            &app_id,
            &key,
            &format!("http://127.0.0.1:{port}/"),
            &deadline,
        )
        .await
        .expect("third check succeeds");

        let guard = hits.lock().unwrap();
        assert_eq!(guard.len(), 3, "two gateway errors then one success");
        assert_ne!(guard[0].0, guard[1].0, "valid-until is signed again");
        assert_ne!(guard[1].0, guard[2].0);
        assert_ne!(
            guard[0].1, guard[1].1,
            "the signature changes with the time"
        );
        assert_ne!(guard[1].1, guard[2].1);
    }
}
