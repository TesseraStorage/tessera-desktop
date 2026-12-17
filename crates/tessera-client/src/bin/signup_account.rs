//! Create one live account and print only its id.
//! The recovery phrase is written to the path in TESSERA_SECRET_FILE (mode 0600)
//! and is never printed.

use std::io::Write;
use tessera_billing::BillingClient;
use tessera_client::{signup, ClientError};
use tessera_storage::generate_recovery_phrase;

#[tokio::main]
async fn main() {
    let phrase = std::env::var("TESSERA_PHRASE").unwrap_or_else(|_| generate_recovery_phrase());
    let secret_path =
        std::env::var("TESSERA_SECRET_FILE").unwrap_or_else(|_| "tessera-signup-secret.txt".into());
    let mut billing = BillingClient::from_env();
    match signup(&mut billing, "tessera-desktop-e2e", &phrase).await {
        Ok(session) => {
            if let Err(err) = write_secret(&secret_path, &session.account_id, &phrase) {
                eprintln!("could not store the recovery phrase: {err}");
                std::process::exit(1);
            }
            println!("{}", session.account_id);
            if let Some(warning) = &session.warning {
                eprintln!("{warning}");
            }
        }
        Err(ClientError::Billing(err)) => {
            eprintln!("signup failed: {err}");
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("signup failed: {err}");
            std::process::exit(1);
        }
    }
}

fn write_secret(path: &str, account_id: &str, phrase: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    writeln!(file, "account_id={account_id}")?;
    writeln!(file, "recovery_phrase={phrase}")?;
    file.flush()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}
