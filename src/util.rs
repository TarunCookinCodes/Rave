use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

static PROCESS_START: OnceLock<Instant> = OnceLock::new();

/// Call once at the top of main so benchmarks can report milliseconds since launch.
pub fn mark_process_start() {
    let _ = PROCESS_START.set(Instant::now());
}

pub fn ms_since_start() -> u128 {
    PROCESS_START.get().map(|t| t.elapsed().as_millis()).unwrap_or(0)
}

/// Append a timestamped line to %TEMP%\rave_debug.log for diagnosing
/// unexpected exits. Best-effort; never panics, never blocks startup.
pub fn dbg_log(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("rave_debug.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{now}] pid={} +{}ms {msg}", std::process::id(), ms_since_start());
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Chromium timestamps are microseconds since 1601-01-01 UTC.
pub fn chrome_time_to_unix(chrome_us: i64) -> i64 {
    const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
    if chrome_us <= 0 {
        return 0;
    }
    (chrome_us / 1_000_000 - EPOCH_DIFF_SECS).max(0)
}

/// Windows FILETIME (100ns since 1601) to Unix seconds.
pub fn filetime_to_unix(ft: i64) -> i64 {
    if ft <= 0 {
        return 0;
    }
    (ft / 10_000_000 - 11_644_473_600).max(0)
}

pub fn fnv1a64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub fn letter_for(title: &str, url: &str) -> String {
    let text = if title.trim().is_empty() { url } else { title };
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            return ch.to_uppercase().collect();
        }
    }
    "R".to_string()
}

pub fn hue_for(key: &str) -> u32 {
    // Keep away from a dull gray range and spread values around the wheel.
    (fnv1a64(key) % 360) as u32
}

pub fn host_label(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => {
            if u.scheme() == "rave" {
                return "Rave".to_string();
            }
            let host = u.host_str().unwrap_or("");
            let host = host.strip_prefix("www.").unwrap_or(host);
            if host.is_empty() {
                url.to_string()
            } else {
                host.to_string()
            }
        }
        Err(_) => url.to_string(),
    }
}

pub fn title_placeholder(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) if u.scheme() == "http" || u.scheme() == "https" => {
            let host = u.host_str().unwrap_or("page").to_string();
            host.strip_prefix("www.").unwrap_or(&host).to_string()
        }
        Ok(u) if u.scheme() == "rave" => internal_title(u.host_str().unwrap_or("newtab")).to_string(),
        _ => "New Tab".to_string(),
    }
}

pub fn internal_title(view: &str) -> &'static str {
    match view {
        "history" => "History",
        "bookmarks" => "Bookmarks",
        "downloads" => "Downloads",
        "passwords" => "Passwords",
        "extensions" => "Extensions",
        "privacy" => "Privacy",
        "terms" => "Terms",
        "flags" => "Flags",
        "settings" => "Settings",
        "about" => "About Rave",
        "welcome" => "Welcome to Rave",
        _ => "New Tab",
    }
}

pub fn is_internal_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("rave://")?;
    let view = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let view = match view.as_str() {
        "history" | "bookmarks" | "downloads" | "passwords" | "extensions" | "privacy" | "terms"
        |         "flags" | "settings" | "about" | "welcome" | "newtab" | "new-tab" => {
            if view == "new-tab" {
                "newtab".to_string()
            } else {
                view
            }
        }
        _ => return None,
    };
    Some(view)
}

pub fn internal_url(view: &str) -> String {
    format!("rave://{}", view)
}

pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        "download".to_string()
    } else {
        trimmed.chars().take(180).collect()
    }
}

pub fn short_path(path: &str, max: usize) -> String {
    let count = path.chars().count();
    if count <= max {
        return path.to_string();
    }
    let keep = max.saturating_sub(1);
    let tail: String = path.chars().skip(count - keep).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_epoch_conversion() {
        // 2024-01-01T00:00:00Z = 13348540800000000 us since 1601
        assert_eq!(chrome_time_to_unix(13_348_540_800_000_000), 1_704_067_200);
        assert_eq!(chrome_time_to_unix(0), 0);
    }

    #[test]
    fn internal_urls() {
        assert_eq!(is_internal_url("rave://history").as_deref(), Some("history"));
        assert_eq!(is_internal_url("rave://history?q=rust").as_deref(), Some("history"));
        assert_eq!(is_internal_url("rave://new-tab").as_deref(), Some("newtab"));
        assert_eq!(is_internal_url("https://example.com"), None);
    }
}
