//! Version check against the public GitHub releases of this app.
//!
//! The repository name lives in one place. A newer tag opens the release
//! page. This does not download or install the update.

use serde::Serialize;

/// Future public repository. Direct builds and GitHub builds both read its latest release.
pub const RELEASE_REPO: &str = "TesseraStorage/tessera-desktop";

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// `true` for direct and GitHub builds. The App Store feature turns the check off.
pub fn updates_enabled() -> bool {
    !cfg!(feature = "app-store")
}

pub fn release_page() -> String {
    format!("https://github.com/{RELEASE_REPO}/releases/latest")
}

/// `v1.2.0`, `1.2.0`, and `1.2.0-beta` all compare as 1.2.0.
pub fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let raw = raw.trim().trim_start_matches('v');
    let raw = raw.split(['-', '+']).next().unwrap_or(raw);
    let mut parts = raw.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(current: &str, latest: &str) -> bool {
    match (parse_version(current), parse_version(latest)) {
        (Some(current), Some(latest)) => latest > current,
        _ => false,
    }
}

#[derive(Serialize)]
pub struct AppInfo {
    pub version: &'static str,
    pub updates: bool,
}

#[derive(Serialize)]
pub struct UpdateOffer {
    pub enabled: bool,
    pub current: String,
    pub latest: String,
    pub available: bool,
}

pub fn offer(current: &str, latest: &str) -> UpdateOffer {
    UpdateOffer {
        enabled: true,
        current: current.to_string(),
        latest: latest.trim().trim_start_matches('v').to_string(),
        available: is_newer(current, latest),
    }
}

pub const CHECK_LATER: &str = "Couldn't check for updates right now. Try again later.";

/// `None` means GitHub has no release (404). Any other failure is `Err`.
pub fn interpret_release(status: u16, tag: Option<&str>) -> Result<Option<String>, String> {
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(CHECK_LATER.to_string());
    }
    match tag.map(str::trim).filter(|value| !value.is_empty()) {
        Some(tag) => Ok(Some(tag.to_string())),
        None => Err(CHECK_LATER.to_string()),
    }
}

/// No tag means this copy is current. A real failure stays an error for the button.
pub fn offer_from_release(current: &str, tag: Option<&str>) -> UpdateOffer {
    match tag {
        Some(tag) => offer(current, tag),
        None => UpdateOffer {
            enabled: true,
            current: current.to_string(),
            latest: current.to_string(),
            available: false,
        },
    }
}

pub async fn latest_release_tag() -> Result<Option<String>, String> {
    let url = format!("https://api.github.com/repos/{RELEASE_REPO}/releases/latest");
    let client = reqwest::Client::builder()
        .user_agent(format!("tessera-desktop/{}", current_version()))
        .build()
        .map_err(|_| CHECK_LATER.to_string())?;
    let response = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| CHECK_LATER.to_string())?;
    let status = response.status().as_u16();
    if status == 404 {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(CHECK_LATER.to_string());
    }
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|_| CHECK_LATER.to_string())?;
    interpret_release(
        status,
        body.get("tag_name").and_then(|value| value.as_str()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_higher_release_is_newer() {
        assert!(is_newer("1.0.0", "v1.2.0"));
        assert!(is_newer("1.0.0", "1.0.1"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("1.2.0", "v1.0.0"));
        assert!(!is_newer("1.0.0", "not-a-version"));
    }

    #[test]
    fn the_repo_name_is_the_desktop_repository() {
        assert_eq!(RELEASE_REPO, "TesseraStorage/tessera-desktop");
        assert!(release_page().contains(RELEASE_REPO));
    }

    #[test]
    fn no_release_is_current_and_a_bad_answer_is_an_error() {
        assert_eq!(interpret_release(404, None).unwrap(), None);
        let current = offer_from_release("1.0.0", None);
        assert!(current.enabled);
        assert!(!current.available);
        assert_eq!(current.latest, "1.0.0");
        assert!(interpret_release(500, None).is_err());
        assert!(interpret_release(200, None).is_err());
        assert_eq!(interpret_release(200, Some("v1.2.0")).unwrap().as_deref(), Some("v1.2.0"));
        assert!(!offer_from_release("1.0.0", Some("v1.0.0")).available);
        assert_eq!(CHECK_LATER, "Couldn't check for updates right now. Try again later.");
    }
}
