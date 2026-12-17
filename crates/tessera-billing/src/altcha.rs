//! ALTCHA proof of work, the same construction as `tessera-cli` `altcha.go`.

use base64::Engine;
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Challenge {
    pub algorithm: String,
    pub challenge: String,
    pub maxnumber: i64,
    pub salt: String,
    pub signature: String,
}

pub fn solve(challenge: &Challenge) -> Result<String, String> {
    if challenge.algorithm != "SHA-256" {
        return Err(format!(
            "unsupported proof-of-work algorithm {}",
            challenge.algorithm
        ));
    }
    let want = hex::decode(&challenge.challenge)
        .map_err(|_| "malformed proof-of-work challenge".to_string())?;
    if want.len() != 32
        || challenge.salt.is_empty()
        || challenge.signature.is_empty()
        || challenge.maxnumber <= 0
    {
        return Err("malformed proof-of-work challenge".into());
    }
    for n in 0..=challenge.maxnumber {
        let mut hasher = Sha256::new();
        hasher.update(challenge.salt.as_bytes());
        hasher.update(n.to_string().as_bytes());
        if hasher.finalize().as_slice() == want.as_slice() {
            let payload = json!({
                "algorithm": challenge.algorithm,
                "challenge": challenge.challenge,
                "number": n,
                "salt": challenge.salt,
                "signature": challenge.signature,
            });
            return Ok(base64::engine::general_purpose::STANDARD.encode(payload.to_string()));
        }
    }
    Err("proof-of-work challenge has no solution".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_same_number_the_cli_would() {
        let salt = "desk";
        let n = 17u64;
        let mut hasher = Sha256::new();
        hasher.update(salt.as_bytes());
        hasher.update(n.to_string().as_bytes());
        let challenge = Challenge {
            algorithm: "SHA-256".into(),
            challenge: hex::encode(hasher.finalize()),
            maxnumber: 50,
            salt: salt.into(),
            signature: "sig".into(),
        };
        let solved = solve(&challenge).unwrap();
        let raw = base64::engine::general_purpose::STANDARD
            .decode(solved)
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(value["number"], 17);
    }
}
