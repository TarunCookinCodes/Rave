//! Update checks: fetch a small JSON feed and compare its version with this build.
//!
//! Feed formats supported:
//!  1. Rave feed:  { "version": "0.2.0", "url": "https://host/Rave.exe", "notes": "..." }
//!  2. GitHub release API: { "tag_name": "v0.2.0", "assets": [ { "browser_download_url": "...", "name": "Rave.exe" } ], "body": "..." }
//!
//! The feed URL comes from the RAVE_UPDATE_URL environment variable, or from
//! UPDATE_FEED_URL below. When neither is set, update checks stay off.

use serde::Serialize;
use serde_json::Value;

/// Put your release feed here, for example:
///   "https://raw.githubusercontent.com/<you>/<repo>/main/updates.json"
/// or the GitHub API for your releases:
///   "https://api.github.com/repos/<you>/<repo>/releases/latest"
pub const UPDATE_FEED_URL: &str = "";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub url: String,
    #[serde(default)]
    pub notes: String,
}

/// Where to fetch the update feed from, if update checks are configured.
pub fn feed_url() -> Option<String> {
    if let Ok(v) = std::env::var("RAVE_UPDATE_URL") {
        let v = v.trim().to_string();
        if !v.is_empty() {
            return Some(v);
        }
    }
    let v = UPDATE_FEED_URL.trim();
    if v.is_empty() {
        None
    } else {
        Some(v.to_string())
    }
}

fn read_feed_bytes(url: &str) -> Result<Vec<u8>, String> {
    if let Some(path) = url.strip_prefix("file://") {
        return std::fs::read(path).map_err(|e| format!("could not read the update feed: {e}"));
    }
    crate::platform::http_get(url, 15_000).map_err(|e| format!("could not reach the update feed: {e}"))
}

/// Fetch the feed and return the newer version, if there is one.
pub fn check(url: &str, current_version: &str) -> Result<Option<UpdateInfo>, String> {
    let bytes = read_feed_bytes(url)?;
    let text = String::from_utf8_lossy(&bytes);
    let v: Value = serde_json::from_str(&text).map_err(|_| "the update feed is not valid JSON".to_string())?;
    parse_feed(&v, current_version)
}

pub fn parse_feed(v: &Value, current_version: &str) -> Result<Option<UpdateInfo>, String> {
    let (version, url, notes) = if let Some(ver) = v.get("version").and_then(|x| x.as_str()) {
        let url = v
            .get("url")
            .or_else(|| v.get("download"))
            .or_else(|| v.get("page"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let notes = v.get("notes").and_then(|x| x.as_str()).unwrap_or("").to_string();
        (ver.to_string(), url, notes)
    } else if let Some(tag) = v.get("tag_name").and_then(|x| x.as_str()) {
        let version = tag.trim().trim_start_matches(['v', 'V']).to_string();
        let mut url = String::new();
        if let Some(arr) = v.get("assets").and_then(|x| x.as_array()) {
            for a in arr {
                let Some(u) = a.get("browser_download_url").and_then(|x| x.as_str()) else {
                    continue;
                };
                let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("").to_ascii_lowercase();
                if name.ends_with(".exe") {
                    url = u.to_string();
                    break;
                }
                if url.is_empty() && (name.ends_with(".zip") || name.ends_with(".msi")) {
                    url = u.to_string();
                }
            }
        }
        if url.is_empty() {
            url = v.get("html_url").and_then(|x| x.as_str()).unwrap_or("").to_string();
        }
        let notes = v.get("body").and_then(|x| x.as_str()).unwrap_or("").to_string();
        (version, url, notes)
    } else {
        return Err("the update feed has no version".to_string());
    };
    if version.trim().is_empty() {
        return Err("the update feed has no version".to_string());
    }
    if !is_newer(&version, current_version) {
        return Ok(None);
    }
    Ok(Some(UpdateInfo { version, url, notes }))
}

fn version_parts(v: &str) -> Vec<u64> {
    let mut parts: Vec<u64> = v
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .take(4)
        .map(|p| p.parse::<u64>().unwrap_or(0))
        .collect();
    parts.resize(4, 0);
    parts
}

/// True when `remote` is a later version than `current` (for example 0.2.0 > 0.1.9).
pub fn is_newer(remote: &str, current: &str) -> bool {
    version_parts(remote) > version_parts(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(!is_newer("", "0.1.0"));
    }

    #[test]
    fn reads_rave_feed_and_github_release() {
        let feed = serde_json::json!({ "version": "0.2.0", "url": "https://x.test/Rave.exe", "notes": "Faster" });
        let got = parse_feed(&feed, "0.1.0").unwrap().unwrap();
        assert_eq!(got.version, "0.2.0");
        assert_eq!(got.url, "https://x.test/Rave.exe");
        assert!(parse_feed(&feed, "0.2.0").unwrap().is_none());

        let gh = serde_json::json!({
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/x/rave/releases/tag/v0.3.0",
            "body": "New stuff",
            "assets": [
                { "name": "notes.txt", "browser_download_url": "https://x.test/notes.txt" },
                { "name": "Rave.exe", "browser_download_url": "https://x.test/Rave.exe" }
            ]
        });
        let got = parse_feed(&gh, "0.1.0").unwrap().unwrap();
        assert_eq!(got.version, "0.3.0");
        assert_eq!(got.url, "https://x.test/Rave.exe");
        assert_eq!(got.notes, "New stuff");
    }
}
