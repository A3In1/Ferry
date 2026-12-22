//! Check for Updates (Windows and Linux): asks GitHub for the newest published release and, when it's newer
//! than this build, offers its release page. Nothing is downloaded or installed here; the person picks the
//! file (installer, MSI, AppImage, .deb or Flatpak) that matches how they installed Ferry. The Mac app does the
//! same through Sparkle (`mac/Sources/Ferry/Updates.swift`).

use std::time::Duration;

use serde::Serialize;

/// `releases/latest` skips drafts and prereleases.
pub const RELEASES_PAGE: &str = "https://github.com/A3In1/ferry/releases";
const LATEST_API: &str = "https://api.github.com/repos/A3In1/ferry/releases/latest";

/// This build's version (desktop/Cargo.toml, kept equal to every other app's by scripts/check-version.sh).
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// How often the automatic check runs, and how long after start the first one waits.
pub const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
pub const FIRST_CHECK_AFTER: Duration = Duration::from_secs(60);

/// What a check found, for the window and the tray.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateInfo {
    pub current: String,
    /// The newest published version; `None` when nothing has been released yet.
    pub latest: Option<String>,
    /// `latest` is newer than `current`.
    pub newer: bool,
    /// The page to open for it: the release's own page, or the releases list.
    pub url: String,
}

/// `1.2.3` or `v1.2.3`; prereleases and anything else give `None`.
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim();
    let s = s.strip_prefix('v').unwrap_or(s);
    let mut parts = s.split('.');
    let mut next = || -> Option<u64> {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 9 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        p.parse().ok()
    };
    let v = (next()?, next()?, next()?);
    parts.next().is_none().then_some(v)
}

/// The release page to open, only when it really is one of this repository's releases.
fn release_page(url: Option<&str>) -> String {
    let prefix = format!("{RELEASES_PAGE}/");
    match url {
        Some(u)
            if u.len() < 300
                && u.to_ascii_lowercase()
                    .starts_with(&prefix.to_ascii_lowercase())
                && !u.contains(['?', '#', '\\', ' ', '@'])
                && !u.contains("..") =>
        {
            u.to_string()
        }
        _ => RELEASES_PAGE.to_string(),
    }
}

/// Reads GitHub's answer for `releases/latest`; `None` (HTTP 404) means nothing is published yet.
pub fn evaluate(current: &str, release: Option<&serde_json::Value>) -> UpdateInfo {
    let none = UpdateInfo {
        current: current.to_string(),
        latest: None,
        newer: false,
        url: RELEASES_PAGE.to_string(),
    };
    let Some(r) = release else { return none };
    if r["draft"].as_bool() == Some(true) || r["prerelease"].as_bool() == Some(true) {
        return none;
    }
    let Some(latest) = r["tag_name"].as_str().and_then(parse_version) else {
        return none;
    };
    let newer = parse_version(current).is_some_and(|c| latest > c);
    UpdateInfo {
        current: current.to_string(),
        latest: Some(format!("{}.{}.{}", latest.0, latest.1, latest.2)),
        newer,
        url: release_page(r["html_url"].as_str()),
    }
}

/// The words for the dialog: (title, message, whether there's something to open).
pub fn describe(info: &UpdateInfo) -> (String, String, bool) {
    match &info.latest {
        Some(v) if info.newer => (
            format!("Ferry {v} is available"),
            format!(
                "You have Ferry {}. Open the release page to download the new version for this computer.",
                info.current
            ),
            true,
        ),
        Some(_) => (
            "Ferry is up to date".into(),
            format!("Ferry {} is the newest version.", info.current),
            false,
        ),
        None => (
            "No updates yet".into(),
            format!(
                "There's no published release of Ferry yet. You have Ferry {}.",
                info.current
            ),
            false,
        ),
    }
}

/// Asks GitHub. Errors are for the person ("Couldn't check for updates: …").
pub async fn check() -> Result<UpdateInfo, String> {
    // reqwest comes without a crypto provider of its own: use the core's (ring), installed as the process
    // default once. Err just means one is installed already.
    let _ = (*ferry_core::tls_provider()).clone().install_default();
    let client = reqwest::Client::builder()
        .user_agent(concat!("Ferry/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("couldn't start the check ({e})"))?;
    let resp = client
        .get(LATEST_API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| "GitHub couldn't be reached. Check the internet connection.".to_string())?;
    match resp.status().as_u16() {
        404 => return Ok(evaluate(CURRENT, None)),
        200 => {}
        403 | 429 => return Err("GitHub is limiting checks right now. Try again later.".into()),
        s => return Err(format!("GitHub answered with an error (HTTP {s}).")),
    }
    // a release's JSON is a few KB per asset; refuse anything absurd
    let body = resp
        .bytes()
        .await
        .map_err(|_| "the answer from GitHub was cut off".to_string())?;
    if body.len() > 4 << 20 {
        return Err("the answer from GitHub was too large".into());
    }
    let json: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|_| "GitHub's answer couldn't be read".to_string())?;
    Ok(evaluate(CURRENT, Some(&json)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions() {
        assert_eq!(parse_version("1.0.0"), Some((1, 0, 0)));
        assert_eq!(parse_version("v12.3.40"), Some((12, 3, 40)));
        assert_eq!(parse_version(" v1.2.3 "), Some((1, 2, 3)));
        for bad in [
            "",
            "1.0",
            "1.0.0.1",
            "v1.0.0-beta",
            "1.0.x",
            "+1.0.0",
            "1..0",
            "9999999999.0.0",
        ] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
    }

    #[test]
    fn newer_release() {
        let r = json!({"tag_name": "v1.1.0", "html_url": "https://github.com/A3In1/ferry/releases/tag/v1.1.0",
            "draft": false, "prerelease": false});
        let i = evaluate("1.0.0", Some(&r));
        assert!(i.newer);
        assert_eq!(i.latest.as_deref(), Some("1.1.0"));
        assert_eq!(i.url, "https://github.com/A3In1/ferry/releases/tag/v1.1.0");
        let (title, _, open) = describe(&i);
        assert_eq!(title, "Ferry 1.1.0 is available");
        assert!(open);
    }

    #[test]
    fn same_or_older_is_up_to_date() {
        for tag in ["v1.0.0", "v0.9.9"] {
            let r = json!({"tag_name": tag, "html_url": "https://github.com/A3In1/ferry/releases/tag/x"});
            let i = evaluate("1.0.0", Some(&r));
            assert!(!i.newer, "{tag}");
            assert_eq!(describe(&i).0, "Ferry is up to date");
        }
        // 1.10.0 is newer than 1.9.0 (numbers, not text)
        let r = json!({"tag_name": "v1.10.0"});
        assert!(evaluate("1.9.0", Some(&r)).newer);
    }

    #[test]
    fn nothing_released_yet() {
        let i = evaluate("1.0.0", None);
        assert_eq!(i.latest, None);
        assert!(!i.newer);
        assert_eq!(i.url, RELEASES_PAGE);
        assert_eq!(describe(&i).0, "No updates yet");
    }

    #[test]
    fn drafts_prereleases_and_odd_tags_are_ignored() {
        for r in [
            json!({"tag_name": "v9.0.0", "draft": true}),
            json!({"tag_name": "v9.0.0", "prerelease": true}),
            json!({"tag_name": "nightly"}),
            json!({}),
        ] {
            assert!(!evaluate("1.0.0", Some(&r)).newer, "{r}");
        }
    }

    #[test]
    fn only_this_repositorys_release_pages_are_opened() {
        let page =
            |u: &str| evaluate("1.0.0", Some(&json!({"tag_name": "v2.0.0", "html_url": u}))).url;
        assert_eq!(
            page("https://github.com/a3in1/Ferry/releases/tag/v2.0.0"),
            "https://github.com/a3in1/Ferry/releases/tag/v2.0.0"
        );
        for bad in [
            "https://evil.example/A3In1/ferry/releases/tag/v2.0.0",
            "https://github.com/A3In1/ferry-fork/releases/tag/v2.0.0",
            "https://github.com/A3In1/ferry/releases/../../other/x",
            "http://github.com/A3In1/ferry/releases/tag/v2.0.0",
            "https://github.com/A3In1/ferry/releases/tag/v2?x=https://evil.example",
            "javascript:alert(1)",
        ] {
            assert_eq!(page(bad), RELEASES_PAGE, "{bad}");
        }
        assert_eq!(
            evaluate("1.0.0", Some(&json!({"tag_name": "v2.0.0"}))).url,
            RELEASES_PAGE
        );
    }
}
