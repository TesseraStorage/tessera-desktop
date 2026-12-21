//! Sign-in state on this machine. The phrase is held only until signup
//! finishes or the user logs out. It is never written by this type.

use zeroize::Zeroize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    SignedOut,
    Confirming { words: Vec<String> },
    SignedIn { account_id: String, app_id: String },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("A recovery phrase has 12 words. Check how many you typed.")]
    WordCount(usize),
    #[error("The confirmation doesn't match the recovery phrase.")]
    Mismatch,
    #[error("There's no recovery phrase waiting to be confirmed.")]
    NothingToConfirm,
}

pub struct Session {
    phase: Phase,
    phrase: Option<String>,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    pub fn new() -> Self {
        Self {
            phase: Phase::SignedOut,
            phrase: None,
        }
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn begin_signup(&mut self, phrase: &str) -> Result<(), AuthError> {
        let phrase = normalize_phrase(phrase);
        let words: Vec<String> = phrase.split(' ').map(str::to_string).collect();
        if words.len() != 12 || words.iter().any(|w| w.is_empty()) {
            return Err(AuthError::WordCount(words.len()));
        }
        self.clear_phrase();
        self.phrase = Some(phrase);
        self.phase = Phase::Confirming { words };
        Ok(())
    }

    pub fn confirm(&mut self, typed: &str) -> Result<(), AuthError> {
        let Some(phrase) = &self.phrase else {
            return Err(AuthError::NothingToConfirm);
        };
        if normalize_phrase(typed) != *phrase {
            return Err(AuthError::Mismatch);
        }
        Ok(())
    }

    /// Phrase for the one network call that registers it. Still stored until
    /// [`mark_signed_in`] or [`logout`], so a failed request can be retried.
    pub fn phrase(&self) -> Option<&str> {
        self.phrase.as_deref()
    }

    pub fn mark_signed_in(&mut self, account_id: impl Into<String>, app_id: impl Into<String>) {
        self.clear_phrase();
        self.phase = Phase::SignedIn {
            account_id: account_id.into(),
            app_id: app_id.into(),
        };
    }

    pub fn cancel_signup(&mut self) {
        self.clear_phrase();
        self.phase = Phase::SignedOut;
    }

    pub fn logout(&mut self) {
        self.clear_phrase();
        self.phase = Phase::SignedOut;
    }

    fn clear_phrase(&mut self) {
        if let Some(phrase) = self.phrase.as_mut() {
            phrase.zeroize();
        }
        self.phrase = None;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.clear_phrase();
    }
}

pub fn normalize_phrase(phrase: &str) -> String {
    phrase
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHRASE: &str = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima";

    #[test]
    fn confirm_requires_the_same_words() {
        let mut session = Session::new();
        session.begin_signup(&format!("  {PHRASE}  ")).unwrap();
        assert!(matches!(session.phase(), Phase::Confirming { words } if words.len() == 12));
        assert_eq!(session.confirm("alpha bravo"), Err(AuthError::Mismatch));
        assert!(session.phrase().is_some());
        session.confirm(&PHRASE.to_uppercase()).unwrap();
        session.mark_signed_in("acct", "app");
        assert!(session.phrase().is_none());
        assert!(
            matches!(session.phase(), Phase::SignedIn { account_id, .. } if account_id == "acct")
        );
    }

    #[test]
    fn logout_clears_signed_in_state_and_phrase() {
        let mut session = Session::new();
        session.begin_signup(PHRASE).unwrap();
        session.logout();
        assert!(session.phrase().is_none());
        assert_eq!(session.phase(), &Phase::SignedOut);

        session.mark_signed_in("acct", "app");
        session.logout();
        assert_eq!(session.phase(), &Phase::SignedOut);
    }

    #[test]
    fn rejects_short_phrase() {
        let mut session = Session::new();
        assert!(matches!(
            session.begin_signup("only three words"),
            Err(AuthError::WordCount(3))
        ));
    }
}
