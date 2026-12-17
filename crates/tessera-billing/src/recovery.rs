//! Phrase recovery key. Same derivation as `tessera-cli` `seedlogin.go`:
//! ed25519 seed = BLAKE2b-256("tessera recovery key v1\\0" || normalized phrase).
//! The phrase never leaves this machine. The server only sees the public key
//! and a signature over a timestamped message.

use blake2::Blake2b;
use digest::consts::U32;
use digest::Digest;
use ed25519_dalek::{Signer, SigningKey};

const DOMAIN: &[u8] = b"tessera recovery key v1\0";

pub fn normalize_phrase(phrase: &str) -> String {
    phrase
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn signing_key(phrase: &str) -> SigningKey {
    let mut hasher = Blake2b::<U32>::new();
    hasher.update(DOMAIN);
    hasher.update(normalize_phrase(phrase).as_bytes());
    let digest = hasher.finalize();
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&digest);
    SigningKey::from_bytes(&seed)
}

pub fn public_hex(phrase: &str) -> String {
    hex::encode(signing_key(phrase).verifying_key().to_bytes())
}

pub fn sign_hex(phrase: &str, message: &str) -> String {
    hex::encode(signing_key(phrase).sign(message.as_bytes()).to_bytes())
}

pub fn recover_message(public_hex: &str, timestamp: i64) -> String {
    format!("tessera-recover:v1:{public_hex}:{timestamp}")
}

pub fn register_message(account_id: &str, public_hex: &str, timestamp: i64) -> String {
    format!("tessera-recovery-key-register:v1:{account_id}:{public_hex}:{timestamp}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHRASE: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn matches_the_cli_golden_vectors() {
        let pk = public_hex(PHRASE);
        assert_eq!(
            pk,
            "f79b6ffa513d58f012567fd21a641dc670a9cd4389d74ecf784f25a17dbc8bcc"
        );
        let ts = 1_700_000_000;
        assert_eq!(
            sign_hex(PHRASE, &recover_message(&pk, ts)),
            "59ec950e5020b8822869d4231019822d469aa12222aac1dadc954c8d7d506f1a4d61d09da69539895d0ff078695af28f3f134f914726083bf5171138225fed0b"
        );
        assert_eq!(
            sign_hex(PHRASE, &register_message("acct_1", &pk, ts)),
            "9e425d065d84ccddad98ceba8e408ea5a9917371a8b9a95ce71ef030b0606290cd608e67451a16a5692e68e22593297fe97e409729fa5867bad68ab6daf84e03"
        );
    }
}
