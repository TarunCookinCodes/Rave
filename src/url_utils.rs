use crate::model::Engine;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedInput {
    Internal(String),
    Url(String),
}

/// Turn whatever the user typed into an internal page, a URL, or a search.
pub fn resolve_input(
    raw: &str,
    engine: &Engine,
    strip_tracking: bool,
) -> Option<ResolvedInput> {
    let input = raw.trim();
    if input.is_empty() {
        return None;
    }

    // Internal Rave pages (also accept a few harmless aliases).
    if let Some(rest) = input.strip_prefix("rave://") {
        let view = rest.split(['/', '?', '#']).next().unwrap_or("").to_ascii_lowercase();
        let known = match view.as_str() {
            "newtab" | "new-tab" | "" => Some("newtab"),
            "history" => Some("history"),
            "bookmarks" => Some("bookmarks"),
            "downloads" => Some("downloads"),
            "passwords" => Some("passwords"),
            "extensions" => Some("extensions"),
            "privacy" => Some("privacy"),
            "terms" => Some("terms"),
            "flags" => Some("flags"),
            "settings" => Some("settings"),
            "about" => Some("about"),
            _ => None,
        };
        if let Some(v) = known {
            return Some(ResolvedInput::Internal(v.to_string()));
        }
    }

    // about:blank is allowed as a plain browser page.
    if input.eq_ignore_ascii_case("about:blank") {
        return Some(ResolvedInput::Url("about:blank".to_string()));
    }

    // Explicit http(s) URL.
    if let Some(scheme_end) = input.find("://") {
        let scheme = input[..scheme_end].to_ascii_lowercase();
        if scheme == "http" || scheme == "https" {
            if let Ok(mut u) = Url::parse(input) {
                if u.host_str().is_some() {
                    if strip_tracking {
                        let cleaned = strip_tracking_params(u.as_str());
                        if let Ok(parsed) = Url::parse(&cleaned) {
                            u = parsed;
                        }
                    }
                    return Some(ResolvedInput::Url(u.to_string()));
                }
            }
            return None;
        }
        // Any other scheme (javascript:, file:, chrome:, ...) is not accepted from the omnibox.
        return Some(ResolvedInput::Url(format!(
            "{}",
            engine.search_url(input)
        )));
    }

    // Looks like a hostname/address, possibly with a path and/or port.
    if looks_like_host(input) {
        let candidate = if is_local_address(input) {
            format!("http://{input}")
        } else {
            format!("https://{input}")
        };
        if let Ok(mut u) = Url::parse(&candidate) {
            if u.host_str().is_some() {
                if strip_tracking {
                    let cleaned = strip_tracking_params(u.as_str());
                    if let Ok(parsed) = Url::parse(&cleaned) {
                        u = parsed;
                    }
                }
                return Some(ResolvedInput::Url(u.to_string()));
            }
        }
    }

    Some(ResolvedInput::Url(engine.search_url(input)))
}

fn looks_like_host(input: &str) -> bool {
    if input.chars().any(|c| c.is_whitespace()) {
        return false;
    }
    if input.starts_with("localhost") || input.starts_with("127.") || input.starts_with("[::1]") {
        return true;
    }
    // Require a plausible host part before any path/query/port.
    let authority = input.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.split('@').next_back().unwrap_or(authority);
    let host_no_port = if host.starts_with('[') {
        host.split(']').next().unwrap_or(host).trim_start_matches('[')
    } else {
        host.split(':').next().unwrap_or(host)
    };
    if host_no_port.is_empty() {
        return false;
    }
    // IPv4 or dotted hostname. Restrict labels to reasonable characters.
    host_no_port.contains('.')
        && host_no_port
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
        && !host_no_port.starts_with('.')
        && !host_no_port.ends_with('.')
}

fn is_local_address(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    lower.starts_with("localhost")
        || lower.starts_with("127.")
        || lower.starts_with("[::1]")
        || lower.starts_with("192.168.")
        || lower.starts_with("10.")
        || lower.starts_with("0.0.0.0")
}

/// Remove common marketing/tracking query parameters while preserving everything else.
pub fn strip_tracking_params(raw: &str) -> String {
    let Ok(mut u) = Url::parse(raw) else {
        return raw.to_string();
    };
    if u.scheme() != "http" && u.scheme() != "https" {
        return raw.to_string();
    }
    let original: Vec<(String, String)> = u
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if original.is_empty() {
        return raw.to_string();
    }
    let kept: Vec<(String, String)> = original
        .iter()
        .filter(|(k, _)| !is_tracking_param(k))
        .cloned()
        .collect();
    if kept.len() == original.len() {
        return raw.to_string();
    }
    {
        let mut pairs = u.query_pairs_mut();
        pairs.clear();
        for (k, v) in &kept {
            pairs.append_pair(k, v);
        }
    }
    if kept.is_empty() {
        u.set_query(None);
    }
    u.to_string()
}

pub fn is_tracking_param(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    if n.starts_with("utm_") {
        return true;
    }
    matches!(
        n.as_str(),
        "fbclid"
            | "gclid"
            | "dclid"
            | "gbraid"
            | "wbraid"
            | "msclkid"
            | "mc_cid"
            | "mc_eid"
            | "igshid"
            | "yclid"
            | "twclid"
            | "ttclid"
            | "li_fat_id"
            | "mkt_tok"
            | "_hsenc"
            | "_hsmi"
            | "_ga"
            | "_gl"
            | "vero_id"
            | "oly_anon_id"
            | "oly_enc_id"
            | "rb_clickid"
            | "s_cid"
            | "wickedid"
    )
}

/// Scheme + host (+ non-default port) for http(s) URLs, e.g. `https://accounts.google.com`.
pub fn origin_of(raw: &str) -> Option<String> {
    let u = Url::parse(raw).ok()?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return None;
    }
    Some(u.origin().ascii_serialization())
}

pub fn host_of(raw: &str) -> String {
    Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.strip_prefix("www.").unwrap_or(h).to_string()))
        .unwrap_or_default()
}

pub fn is_web_url(raw: &str) -> bool {
    matches!(Url::parse(raw).map(|u| u.scheme().to_string()).as_deref(), Ok("http") | Ok("https") | Ok("about"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_hosts_and_searches() {
        let e = crate::model::resolve_engine("brave", &[]);
        assert_eq!(
            resolve_input("example.com/path?utm_source=x&a=1", &e, true),
            Some(ResolvedInput::Url("https://example.com/path?a=1".to_string()))
        );
        assert_eq!(
            resolve_input("localhost:3000", &e, true),
            Some(ResolvedInput::Url("http://localhost:3000/".to_string()))
        );
        assert!(matches!(
            resolve_input("rust browser", &e, true),
            Some(ResolvedInput::Url(u)) if u.starts_with("https://search.brave.com/search?q=rust+browser")
        ));
        assert_eq!(
            resolve_input("rave://settings", &e, true),
            Some(ResolvedInput::Internal("settings".to_string()))
        );
        assert!(matches!(
            resolve_input("github.com/rust-lang/rust", &e, true),
            Some(ResolvedInput::Url(u)) if u == "https://github.com/rust-lang/rust"
        ));
    }

    #[test]
    fn tracking_params_are_removed() {
        let out = strip_tracking_params("https://shop.test/p?utm_source=mail&id=7&gclid=abc&utm_medium=x");
        assert_eq!(out, "https://shop.test/p?id=7");
        assert_eq!(
            strip_tracking_params("https://shop.test/p?utm_source=mail"),
            "https://shop.test/p"
        );
        assert_eq!(
            strip_tracking_params("https://shop.test/p?id=7"),
            "https://shop.test/p?id=7"
        );
        // OAuth parameters must survive.
        let oauth = "https://auth.test/cb?code=xyz&state=abc&utm_source=login";
        assert_eq!(strip_tracking_params(oauth), "https://auth.test/cb?code=xyz&state=abc");
    }

    #[test]
    fn origins() {
        assert_eq!(
            origin_of("https://accounts.google.com/v3/signin/challenge/pwd").as_deref(),
            Some("https://accounts.google.com")
        );
        assert_eq!(
            origin_of("http://localhost:3000/login").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(origin_of("rave://settings"), None);
    }
}
