//! Ad blocking powered by Brave's adblock-rust engine.
//!
//! The engine checks network requests (called from the WebView2 request handler) and
//! builds per-page cosmetic scripts (CSS hide rules and scriptlets) that are injected
//! after each page load.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::RwLock;
use std::time::SystemTime;

use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use adblock::Engine;

const LISTS: [(&str, &str); 2] = [
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt"),
    ("easyprivacy.txt", "https://easylist.to/easylist/easyprivacy.txt"),
];
const FALLBACK_RULES: &str = include_str!("adblock_fallback.txt");
const MAX_AGE_SECS: u64 = 60 * 60 * 24 * 5;
const MIN_LIST_BYTES: usize = 8 * 1024;

pub struct Adblock {
    dir: PathBuf,
    engine: RwLock<Option<Engine>>,
    stale: bool,
    /// Number of filter lists that back the engine. Cached: the old code re-read the
    /// multi-megabyte list files on every UI state push.
    list_count: AtomicUsize,
    /// Per-URL cosmetic script cache (bounded) so reloads and back/forward are instant.
    cosmetic_cache: RwLock<HashMap<String, Option<String>>>,
}

impl Adblock {
    pub fn new(root: &Path) -> Adblock {
        let dir = root.join("lists");
        let _ = fs::create_dir_all(&dir);
        let mut this = Adblock {
            dir,
            engine: RwLock::new(None),
            stale: false,
            list_count: AtomicUsize::new(0),
            cosmetic_cache: RwLock::new(HashMap::new()),
        };

        let cached = this.load_from_disk();
        this.list_count.store(cached.len(), Ordering::Relaxed);
        let stale = this.cache_is_stale() || cached.len() < LISTS.len();
        if cached.is_empty() {
            // Built-in small list: blocking works on the very first run, even offline.
            *this.engine.write().unwrap() = Some(build_engine(FALLBACK_RULES));
        } else {
            *this.engine.write().unwrap() = Some(build_engine(&cached.join("\n")));
        }

        this.stale = stale;
        this
    }

    /// True when filter lists are missing or older than the refresh window.
    pub fn is_stale(&self) -> bool {
        self.stale
    }

    /// Download the latest filter lists in the background and swap in the new engine.
    pub fn spawn_refresh(self: &std::sync::Arc<Self>) {
        let this = self.clone();
        let dir = this.dir.clone();
        std::thread::spawn(move || {
            if let Some(engine) = download_and_build(&dir) {
                if let Ok(mut guard) = this.engine.write() {
                    *guard = Some(engine);
                    if let Ok(mut cache) = this.cosmetic_cache.write() {
                        cache.clear();
                    }
                    let count = LISTS
                        .iter()
                        .filter(|(name, _)| {
                            fs::metadata(dir.join(name))
                                .map(|m| m.len() as usize >= MIN_LIST_BYTES)
                                .unwrap_or(false)
                        })
                        .count();
                    this.list_count.store(count, Ordering::Relaxed);
                }
            }
        });
    }

    fn load_from_disk(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (name, _) in LISTS {
            if let Ok(bytes) = fs::read(self.dir.join(name)) {
                if bytes.len() >= MIN_LIST_BYTES {
                    out.push(String::from_utf8_lossy(&bytes).into_owned());
                }
            }
        }
        out
    }

    fn cache_is_stale(&self) -> bool {
        let now = SystemTime::now();
        for (name, _) in LISTS {
            let path = self.dir.join(name);
            let Ok(meta) = fs::metadata(&path) else {
                return true;
            };
            let Ok(modified) = meta.modified() else {
                return true;
            };
            match now.duration_since(modified) {
                Ok(age) if age.as_secs() <= MAX_AGE_SECS => {}
                _ => return true,
            }
        }
        false
    }

    /// Number of filter lists that currently back the engine (cached, no disk reads).
    pub fn list_count(&self) -> usize {
        self.list_count.load(Ordering::Relaxed)
    }

    /// Returns true if `url` must be blocked for a page whose URL is `first_party`.
    pub fn should_block(&self, url: &str, first_party: Option<&str>, method: &str) -> bool {
        if !has_web_scheme(url) {
            return false;
        }
        let Ok(guard) = self.engine.read() else {
            return false;
        };
        let Some(engine) = guard.as_ref() else {
            return false;
        };
        let Some(req) = build_request(url, first_party.unwrap_or(""), method) else {
            return false;
        };
        engine.check_network_request(&req).should_block()
    }

    /// Builds the cosmetic filtering script for a page (hide rules + scriptlets).
    pub fn cosmetic_script(&self, page_url: &str) -> Option<String> {
        if !page_url.starts_with("http://") && !page_url.starts_with("https://") {
            return None;
        }
        if let Ok(cache) = self.cosmetic_cache.read() {
            if let Some(hit) = cache.get(page_url) {
                return hit.clone();
            }
        }
        let built = self.build_cosmetic_script(page_url);
        if let Ok(mut cache) = self.cosmetic_cache.write() {
            if cache.len() >= 128 {
                cache.clear();
            }
            cache.insert(page_url.to_string(), built.clone());
        }
        built
    }

    fn build_cosmetic_script(&self, page_url: &str) -> Option<String> {
        let Ok(guard) = self.engine.read() else {
            return None;
        };
        let engine = guard.as_ref()?;
        let res = engine.url_cosmetic_resources(page_url);

        let mut css = String::new();
        if !res.hide_selectors.is_empty() {
            let mut selectors: Vec<&str> = res.hide_selectors.iter().map(|s| s.as_str()).collect();
            selectors.sort_unstable();
            css.push_str(&selectors.join(","));
            css.push_str("{display:none !important}");
        }

        let mut out = String::from("(function(){try{");
        if !css.is_empty() {
            let css_json = serde_json::to_string(&css).ok()?;
            out.push_str(
                "var css=",
            );
            out.push_str(&css_json);
            out.push_str(
                ";var s=document.getElementById('rave-adblock-css')||document.createElement('style');s.id='rave-adblock-css';s.textContent=css;(document.head||document.documentElement).appendChild(s);",
            );
        }
        if !res.injected_script.is_empty() {
            out.push_str("try{");
            out.push_str(&res.injected_script);
            out.push_str("}catch(e){}");
        }
        out.push_str("}catch(e){}})();");
        if css.is_empty() && res.injected_script.is_empty() {
            return None;
        }
        Some(out)
    }
}

thread_local! {
    /// Last Referer seen on this thread plus its parsed host name and registrable
    /// domain. One page sends many requests with the same referer; parsing it once
    /// per page instead of once per request is the big saving in this hot path.
    static SOURCE_CACHE: std::cell::RefCell<(String, Option<(String, String)>)> =
        std::cell::RefCell::new((String::new(), None));
}

/// Builds the adblock-rust request with the same fields `Request::new` would produce,
/// without parsing the URL twice or re-parsing the (unchanged) referer.
fn build_request(url: &str, source: &str, method: &str) -> Option<Request> {
    let parsed = adblock::url_parser::parse_url(url)?;
    if source.is_empty() {
        return Some(Request::new_preparsed(&parsed.url, parsed.hostname(), "", "other", true, method));
    }
    SOURCE_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.0 != source {
            cache.0.clear();
            cache.0.push_str(source);
            cache.1 = adblock::url_parser::parse_url(source)
                .map(|s| (s.hostname().to_string(), s.domain().to_string()));
        }
        let (host, domain) = cache.1.as_ref()?;
        Some(Request::new_preparsed(
            &parsed.url,
            parsed.hostname(),
            host.as_str(),
            "other",
            domain != parsed.domain(),
            method,
        ))
    })
}

/// True for http://, https://, ws:// and wss:// URLs, checked byte-wise so no
/// lower-cased copy of the URL is allocated on every request.
fn has_web_scheme(url: &str) -> bool {
    let b = url.as_bytes();
    (b.len() > 7 && b[..7].eq_ignore_ascii_case(b"http://"))
        || (b.len() > 8 && b[..8].eq_ignore_ascii_case(b"https://"))
        || (b.len() > 5 && b[..5].eq_ignore_ascii_case(b"ws://"))
        || (b.len() > 6 && b[..6].eq_ignore_ascii_case(b"wss://"))
}

fn build_engine(rules: &str) -> Engine {
    let mut set = FilterSet::new(false);
    set.add_filter_list(rules.to_string(), ParseOptions::default());
    Engine::new_with_filter_set(set)
}

fn download_and_build(dir: &Path) -> Option<Engine> {
    let mut parts: Vec<String> = Vec::new();
    for (name, url) in LISTS {
        if let Ok(bytes) = crate::platform::http_get(url, 30_000) {
            if bytes.len() >= MIN_LIST_BYTES {
                if let Ok(text) = String::from_utf8(bytes.clone()) {
                    let _ = fs::write(dir.join(name), text.as_bytes());
                    parts.push(text);
                    continue;
                }
            }
        }
        // Fall back to an existing cached copy for this list.
        if let Ok(cached) = fs::read(dir.join(name)) {
            if cached.len() >= MIN_LIST_BYTES {
                parts.push(String::from_utf8_lossy(&cached).into_owned());
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(build_engine(&parts.join("\n")))
}


#[cfg(test)]
mod bench {
    use super::*;
    use std::time::Instant;

    /// Run with: cargo test --release bench_should_block -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_should_block() {
        let root = std::env::var("RAVE_BENCH_ROOT").unwrap_or_else(|_| ".".to_string());
        let ab = Adblock::new(Path::new(&root));
        let referer = "https://www.news-site.com/world/article-12345?utm_source=x";
        let cases: [(&str, &str); 8] = [
            ("https://www.news-site.com/world/article-12345", "GET"),
            ("https://www.news-site.com/assets/app.4f2c.js", "GET"),
            ("https://cdn.news-site.com/img/photo-1.jpg", "GET"),
            ("https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js", "GET"),
            ("https://doubleclick.net/ads/banner", "GET"),
            ("https://static.example.org/style.css?v=2", "GET"),
            ("https://api.github.com/repos/x/y", "GET"),
            ("https://www.google-analytics.com/collect?v=1", "GET"),
        ];
        for _ in 0..200 {
            for (u, m) in cases {
                ab.should_block(u, Some(referer), m);
            }
        }
        let n = 4000usize;
        let calls = (n * cases.len()) as f64;
        let t = Instant::now();
        let mut blocked = 0usize;
        for _ in 0..n {
            for (u, m) in cases {
                if ab.should_block(u, Some(referer), m) {
                    blocked += 1;
                }
            }
        }
        let el = t.elapsed();
        println!(
            "RESULT should_block: {:.0} ns/call ({:.1} ms total), blocked={} list_count={}",
            el.as_nanos() as f64 / calls,
            el.as_secs_f64() * 1000.0,
            blocked,
            ab.list_count()
        );
        let mut build_ms = 0f64;
        for _ in 0..10 {
            let t2 = Instant::now();
            let a = Adblock::new(Path::new(&root));
            build_ms += t2.elapsed().as_secs_f64() * 1000.0;
            std::hint::black_box(&a);
        }
        println!("RESULT Adblock::new: {:.1} ms avg", build_ms / 10.0);
    }
}
