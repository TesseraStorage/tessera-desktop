//! How long a sign-in may wait, and how it tries again.
//!
//! One request can sit for [`AUTH_ATTEMPT_TIMEOUT`]. A connect failure, a
//! timeout, or a 502, 503, or 504 is tried again. The pauses between those
//! tries add up to about half a minute when the failure is immediate. The
//! whole sign-in still ends inside [`AUTH_BUDGET`], which is under two minutes.

use std::collections::VecDeque;
use std::fmt::Display;
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::store::failure_label;

pub const AUTH_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(45);
pub const AUTH_BUDGET: Duration = Duration::from_secs(110);
pub const AUTH_MAX_ATTEMPTS: u32 = 4;

const MIN_NEXT_ATTEMPT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct AuthPace {
    pub budget: Duration,
    pub max_attempts: u32,
    pub backoffs: Vec<Duration>,
}

impl AuthPace {
    pub fn login() -> Self {
        Self {
            budget: AUTH_BUDGET,
            max_attempts: AUTH_MAX_ATTEMPTS,
            backoffs: vec![
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(20),
            ],
        }
    }

    pub fn spaced(backoffs: Vec<Duration>) -> Self {
        Self {
            budget: AUTH_BUDGET,
            max_attempts: AUTH_MAX_ATTEMPTS,
            backoffs,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AuthDeadline {
    start: Instant,
    pace: AuthPace,
}

impl AuthDeadline {
    pub fn login() -> Self {
        Self::with_pace(AuthPace::login())
    }

    pub fn with_pace(pace: AuthPace) -> Self {
        Self {
            start: Instant::now(),
            pace,
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    pub fn remaining(&self) -> Duration {
        self.pace.budget.saturating_sub(self.elapsed())
    }

    pub fn pace(&self) -> &AuthPace {
        &self.pace
    }
}

/// Pause before another try after `failed_index` (0 for the first failure).
/// `None` means the sign-in should stop and show the error.
pub fn pause_before_next(
    failed_index: u32,
    elapsed: Duration,
    pace: &AuthPace,
) -> Option<Duration> {
    if failed_index + 1 >= pace.max_attempts {
        return None;
    }
    let pause = pace
        .backoffs
        .get(failed_index as usize)
        .copied()
        .unwrap_or(Duration::from_secs(5));
    let remaining = pace.budget.saturating_sub(elapsed);
    if remaining < pause.saturating_add(MIN_NEXT_ATTEMPT) {
        return None;
    }
    Some(pause)
}

pub fn attempt_timeout(deadline: &AuthDeadline) -> Duration {
    let remaining = deadline.remaining();
    if remaining < Duration::from_millis(200) {
        return Duration::from_millis(200);
    }
    AUTH_ATTEMPT_TIMEOUT.min(remaining)
}

/// Runs `op` again while the error is temporary and the sign-in budget remains.
/// Each call to `op` is a new attempt, so a time-limited signature is made again.
pub async fn retry_auth<T, E, F, Fut, Tr, Busy>(
    deadline: &AuthDeadline,
    mut op: F,
    mut transient: Tr,
    mut on_budget: Busy,
) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    Tr: FnMut(&E) -> bool,
    Busy: FnMut() -> E,
    E: Display,
{
    let mut last = None;
    for attempt in 0..deadline.pace().max_attempts {
        if deadline.remaining() < Duration::from_millis(200) {
            break;
        }
        let remaining = deadline.remaining();
        match tokio::time::timeout(remaining, op()).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(err)) if transient(&err) => {
                note_auth_failure(&err.to_string());
                last = Some(err);
            }
            Ok(Err(err)) => return Err(err),
            Err(_) => {
                note_auth_failure("operation timed out");
                last = Some(on_budget());
                break;
            }
        }
        match pause_before_next(attempt, deadline.elapsed(), deadline.pace()) {
            Some(pause) => tokio::time::sleep(pause).await,
            None => break,
        }
    }
    Err(last.unwrap_or_else(&mut on_budget))
}

/// A line safe to print or save. It never includes the request URL.
pub fn auth_diagnostic_line(raw: &str) -> String {
    format!("Sign-in: {}.", failure_label(raw))
}

const NOTE_CAP: usize = 50;
static NOTES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

pub fn note_auth_failure(raw: &str) {
    let line = format!(
        "{} {}",
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        auth_diagnostic_line(raw)
    );
    eprintln!("tessera: {line}");
    let mut notes = NOTES.lock().unwrap_or_else(|err| err.into_inner());
    if notes.len() >= NOTE_CAP {
        notes.pop_front();
    }
    notes.push_back(line);
}

pub fn auth_diagnostics() -> String {
    let notes = NOTES.lock().unwrap_or_else(|err| err.into_inner());
    if notes.is_empty() {
        return String::new();
    }
    let mut text = String::from("Sign-in notes\n");
    for line in notes.iter() {
        text.push_str(line);
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_budget_is_under_two_minutes_and_retries_a_few_times() {
        assert_eq!(AUTH_ATTEMPT_TIMEOUT, Duration::from_secs(45));
        assert!(AUTH_BUDGET < Duration::from_secs(120));
        assert!(AUTH_BUDGET >= Duration::from_secs(90));
        let pace = AuthPace::login();
        assert_eq!(pace.max_attempts, 4);
        let pauses: Duration = pace.backoffs.iter().copied().sum();
        assert!(pauses >= Duration::from_secs(30) && pauses <= Duration::from_secs(45));
        assert_eq!(
            pause_before_next(0, Duration::ZERO, &pace),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            pause_before_next(1, Duration::from_secs(50), &pace),
            Some(Duration::from_secs(10))
        );
        // Two full 45s waits plus the first pause leave too little for another try.
        assert_eq!(pause_before_next(1, Duration::from_secs(95), &pace), None);
        assert_eq!(pause_before_next(3, Duration::ZERO, &pace), None);
    }

    #[test]
    fn a_diagnostic_line_drops_the_signed_url() {
        let raw = "client error: http error: error sending request for url (https://index.tessera.storage/auth/check?sv=1&sc=secret&ss=sig): operation timed out";
        let line = auth_diagnostic_line(raw);
        assert!(line.contains("Sign-in"));
        assert!(!line.contains("https://"));
        assert!(!line.contains("sc="));
        assert!(!line.contains("secret"));
        assert!(!line.contains("client error"));
        assert_eq!(
            crate::store::plain_window_error(raw),
            crate::store::BUSY_MESSAGE
        );
    }

    #[tokio::test]
    async fn a_temporary_failure_is_tried_again_and_a_rejection_is_not() {
        let deadline = AuthDeadline::with_pace(AuthPace::spaced(vec![
            Duration::ZERO,
            Duration::ZERO,
            Duration::ZERO,
        ]));
        let mut calls = 0;
        let value = retry_auth(
            &deadline,
            || {
                calls += 1;
                let n = calls;
                async move {
                    if n < 3 {
                        Err("502 bad gateway")
                    } else {
                        Ok("ok")
                    }
                }
            },
            |err: &&str| err.contains("502"),
            || "operation timed out",
        )
        .await
        .unwrap();
        assert_eq!(value, "ok");
        assert_eq!(calls, 3);

        let mut rejected = 0;
        let err = retry_auth(
            &deadline,
            || {
                rejected += 1;
                async { Err::<(), _>("401") }
            },
            |err: &&str| err.contains("502"),
            || "operation timed out",
        )
        .await
        .unwrap_err();
        assert_eq!(err, "401");
        assert_eq!(rejected, 1);
    }
}
