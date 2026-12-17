//! Account readiness. Same fields the CLI reads from `GET /account`.
//!
//! Wording follows the CLI: the zero-balance allowance is technical validation
//! (one upload of up to 40 MiB and one download), not a trial.

use serde_json::Value;

use crate::paths::SLAB_BYTES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferGate {
    pub can_upload: bool,
    pub can_download: bool,
    pub top_up_required: bool,
    pub free_trial: bool,
    pub balance_usd: String,
    pub summary: String,
    pub uploads_line: String,
    /// When set, an upload larger than this many bytes is refused before it starts.
    pub oversize_limit: Option<u64>,
}

impl Default for TransferGate {
    fn default() -> Self {
        Self {
            can_upload: true,
            can_download: true,
            top_up_required: false,
            free_trial: false,
            balance_usd: String::new(),
            summary: String::new(),
            uploads_line: String::new(),
            oversize_limit: None,
        }
    }
}

impl TransferGate {
    pub fn needs_banner(&self) -> bool {
        self.top_up_required || !self.can_upload || !self.can_download
    }

    pub fn upload_block_reason(&self, size: u64) -> Option<String> {
        if let Some(limit) = self.oversize_limit {
            if size > limit {
                return Some(format!(
                    "Technical validation allows one upload of up to 40 MiB. This file is {}. Top up at https://tessera.storage/topup to upload larger files.",
                    format_bytes(size)
                ));
            }
        }
        if !self.can_upload {
            return Some(if self.uploads_line.is_empty() {
                "Uploads are blocked until you top up. https://tessera.storage/topup".into()
            } else {
                self.uploads_line.clone()
            });
        }
        None
    }

    pub fn download_block_reason(&self) -> Option<String> {
        if self.can_download {
            None
        } else {
            Some(
                "Downloads are blocked until you top up. Add funds at https://tessera.storage/topup."
                    .into(),
            )
        }
    }
}

pub fn gate_from_account(account: &Value) -> TransferGate {
    let readiness = account.get("readiness").and_then(|v| v.as_object());
    let state = readiness
        .and_then(|o| o.get("state"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let can_upload = readiness
        .and_then(|o| o.get("can_upload"))
        .and_then(|v| v.as_bool())
        .unwrap_or(matches!(
            state,
            "funded" | "free_trial" | "free_trial_active"
        ));
    let top_up = readiness
        .and_then(|o| o.get("top_up_required"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let free_trial = readiness
        .and_then(|o| o.get("free_trial"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || matches!(state, "free_trial" | "free_trial_active");
    let download_used = readiness
        .and_then(|o| o.get("trial_download_used"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let can_download = if let Some(flag) = readiness
        .and_then(|o| o.get("can_download"))
        .and_then(|v| v.as_bool())
    {
        flag
    } else if state == "free_trial_active" {
        true
    } else if state == "free_trial" && can_upload {
        true
    } else if download_used || top_up {
        false
    } else {
        can_upload || state == "funded" || state.is_empty()
    };

    let balance = balance_string(account);
    let zero = credit_is_zero(&balance);
    let mut gate = TransferGate {
        can_upload,
        can_download,
        top_up_required: top_up,
        free_trial,
        balance_usd: balance,
        summary: String::new(),
        uploads_line: String::new(),
        oversize_limit: None,
    };

    if free_trial && state == "free_trial" && can_upload {
        gate.summary = "Technical validation: one upload of up to 40 MiB and one download. Balance stays $0.00.".into();
        gate.uploads_line = "Uploads: allowed now, no top-up needed".into();
        if zero {
            gate.oversize_limit = Some(SLAB_BYTES);
        }
    } else if state == "free_trial_active" {
        // Upload is spent. The one validation download is still open even when
        // the server also sets top_up_required for further uploads.
        gate.summary = "Technical validation: upload used; your one download is still available. Balance stays $0.00. Top up to upload again.".into();
        gate.uploads_line =
            "Uploads: blocked until you top up. https://tessera.storage/topup".into();
        gate.can_upload = false;
        if !download_used {
            gate.can_download = true;
        }
    } else if top_up || !can_upload || !can_download {
        if free_trial {
            gate.summary =
                "Technical validation used (one upload and one download). Top up to continue."
                    .into();
        } else {
            gate.summary = "Your balance is too low for this transfer. Top up to continue.".into();
        }
        gate.uploads_line =
            "Uploads: blocked until you top up. https://tessera.storage/topup".into();
        if !can_download {
            gate.can_download = false;
        }
        if top_up {
            gate.can_upload = false;
            gate.can_download = false;
        }
    }
    gate
}

fn balance_string(account: &Value) -> String {
    match account.get("balance_usd") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

pub fn credit_is_zero(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    let negative = s.starts_with('-');
    let s = s.trim_start_matches(['+', '-']);
    let mut parts = s.split('.');
    let whole = parts.next().unwrap_or("0");
    let frac = parts.next().unwrap_or("");
    if parts.next().is_some() {
        return false;
    }
    let whole_zero = whole.is_empty() || whole.chars().all(|c| c == '0');
    let frac_zero = frac.chars().all(|c| c == '0');
    whole_zero && frac_zero && !negative
}

pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Four digits after the decimal for on-screen amounts. Rounding uses the
/// decimal text itself, half away from zero, so a long balance does not pick
/// up a binary floating-point error. The stored balance string is unchanged.
pub fn format_usd(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "—".into();
    }
    let trimmed = trimmed.strip_prefix('$').unwrap_or(trimmed).trim();
    match round_half_away(trimmed, 4) {
        Some(rounded) if rounded.starts_with('-') => format!("-${}", &rounded[1..]),
        Some(rounded) => format!("${rounded}"),
        None => {
            let negative = trimmed.starts_with('-');
            let body = trimmed.trim_start_matches(['+', '-']);
            if negative {
                format!("-${body}")
            } else {
                format!("${body}")
            }
        }
    }
}

/// Balance text for display. A JSON number and a JSON string both go through
/// [`format_usd`]. Gate decisions keep the unrounded text from [`balance_string`].
pub fn format_account_balance(account: &Value) -> String {
    format_usd(&balance_string(account))
}

fn round_half_away(raw: &str, places: usize) -> Option<String> {
    let negative = raw.starts_with('-');
    let raw = raw.trim_start_matches(['+', '-']).trim();
    if raw.is_empty() {
        return None;
    }
    let mut parts = raw.split('.');
    let whole = parts.next()?;
    let frac = parts.next().unwrap_or("");
    if parts.next().is_some() || whole.is_empty() {
        return None;
    }
    if !whole.chars().all(|c| c.is_ascii_digit()) || !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let whole = whole.trim_start_matches('0');
    let mut whole_digits: Vec<u8> = if whole.is_empty() {
        vec![b'0']
    } else {
        whole.as_bytes().to_vec()
    };
    let mut frac_digits: Vec<u8> = frac.as_bytes().to_vec();
    let round_up = frac_digits.len() > places && frac_digits[places] >= b'5';
    if frac_digits.len() > places {
        frac_digits.truncate(places);
    }
    while frac_digits.len() < places {
        frac_digits.push(b'0');
    }
    if round_up {
        let mut carry = 1u8;
        for digit in frac_digits.iter_mut().rev() {
            if carry == 0 {
                break;
            }
            let value = (*digit - b'0') + carry;
            if value >= 10 {
                *digit = b'0';
                carry = 1;
            } else {
                *digit = b'0' + value;
                carry = 0;
            }
        }
        if carry == 1 {
            for digit in whole_digits.iter_mut().rev() {
                if carry == 0 {
                    break;
                }
                let value = (*digit - b'0') + carry;
                if value >= 10 {
                    *digit = b'0';
                    carry = 1;
                } else {
                    *digit = b'0' + value;
                    carry = 0;
                }
            }
            if carry == 1 {
                whole_digits.insert(0, b'1');
            }
        }
    }
    let whole_s = String::from_utf8(whole_digits).ok()?;
    let frac_s = String::from_utf8(frac_digits).ok()?;
    let zero = whole_s.bytes().all(|c| c == b'0') && frac_s.bytes().all(|c| c == b'0');
    if negative && !zero {
        Some(format!("-{whole_s}.{frac_s}"))
    } else {
        Some(format!("{whole_s}.{frac_s}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn acct(state: &str, can_upload: bool, top_up: bool, extra: Value) -> Value {
        let mut readiness = json!({
            "state": state,
            "can_upload": can_upload,
            "top_up_required": top_up,
            "free_trial": state.starts_with("free_trial"),
        });
        if let (Some(obj), Some(extra)) = (readiness.as_object_mut(), extra.as_object()) {
            for (k, v) in extra {
                obj.insert(k.clone(), v.clone());
            }
        }
        json!({ "balance_usd": "0.00", "readiness": readiness, "billing_id": "acct_test" })
    }

    #[test]
    fn validation_allows_one_upload_and_one_download() {
        let gate = gate_from_account(&acct("free_trial", true, false, json!({})));
        assert!(gate.can_upload && gate.can_download);
        assert!(!gate.needs_banner());
        assert_eq!(gate.oversize_limit, Some(SLAB_BYTES));
        assert!(gate.upload_block_reason(SLAB_BYTES).is_none());
        assert!(gate
            .upload_block_reason(SLAB_BYTES + 1)
            .unwrap()
            .contains("40 MiB"));
    }

    #[test]
    fn upload_used_download_still_open() {
        let gate = gate_from_account(&acct("free_trial_active", false, true, json!({})));
        assert!(!gate.can_upload);
        assert!(gate.can_download);
        assert!(gate.needs_banner());
        assert!(gate.summary.contains("one download"));
        assert!(gate.download_block_reason().is_none());
    }

    #[test]
    fn top_up_blocks_both() {
        let gate = gate_from_account(&acct(
            "top_up_required",
            false,
            true,
            json!({
                "trial_download_used": true
            }),
        ));
        assert!(!gate.can_upload && !gate.can_download);
        assert!(gate.needs_banner());
        assert!(gate.download_block_reason().unwrap().contains("top up"));
        assert!(gate.summary.to_lowercase().contains("top up"));
        assert!(!gate.summary.to_lowercase().contains("free trial"));
    }

    #[test]
    fn funded_account_has_no_banner() {
        let gate = gate_from_account(&json!({
            "balance_usd": "12.50",
            "readiness": { "state": "funded", "can_upload": true, "top_up_required": false }
        }));
        assert!(gate.can_upload && gate.can_download);
        assert!(!gate.needs_banner());
        assert!(gate.oversize_limit.is_none());
    }

    #[test]
    fn zero_balance_parse() {
        assert!(credit_is_zero("0"));
        assert!(credit_is_zero("0.00"));
        assert!(!credit_is_zero("0.01"));
        assert!(!credit_is_zero("-1.00"));
        assert!(!credit_is_zero(""));
    }

    #[test]
    fn balance_display_uses_four_decimal_places_and_keeps_the_exact_value() {
        let raw = "9.9973261311999999999685";
        assert_eq!(format_usd(raw), "$9.9973");
        assert_eq!(format_usd("12.5"), "$12.5000");
        assert_eq!(format_usd("0"), "$0.0000");
        assert_eq!(format_usd("0.00"), "$0.0000");
        assert_eq!(format_usd("1.00005"), "$1.0001");
        assert_eq!(format_usd("1.00004999"), "$1.0000");
        assert_eq!(format_usd("9.99996"), "$10.0000");
        assert_eq!(format_usd("-1.23456"), "-$1.2346");
        assert_eq!(format_usd("-0.00001"), "$0.0000");
        assert_eq!(format_usd(""), "—");
        let account = json!({
            "balance_usd": raw,
            "readiness": { "state": "funded", "can_upload": true, "top_up_required": false }
        });
        let gate = gate_from_account(&account);
        assert_eq!(gate.balance_usd, raw);
        assert_eq!(format_account_balance(&account), "$9.9973");
        let numeric = json!({ "balance_usd": 12.5 });
        assert_eq!(format_account_balance(&numeric), "$12.5000");
    }
}
