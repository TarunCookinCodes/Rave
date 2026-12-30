//! Ad blocking powered by Brave's adblock-rust engine.
//!
//! The engine checks network requests (called from the WebView2 request handler) and
//! builds per-page cosmetic scripts (CSS hide rules and scriptlets) that are injected
//! after each page load.

use std::fs;
use std::path::{Path, PathBuf};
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
}

impl Adblock {
    pub fn new(root: &Path) -> Adblock {
        let dir = root.join("lists");
        let _ = fs::create_dir_all(&dir);
        let mut this = Adblock {
            dir,
            engine: RwLock::new(None),
            stale: false,
        };

        let cached = this.load_from_disk();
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

    /// Number of filter lists that currently back the engine.
    pub fn list_count(&self) -> usize {
        self.load_from_disk().len()
    }

    /// Returns true if `url` must be blocked for a page whose URL is `first_party`.
    pub fn should_block(&self, url: &str, first_party: Option<&str>, method: &str) -> bool {
        let lower = url.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("ws://") || lower.starts_with("wss://")) {
            return false;
        }
        let Ok(guard) = self.engine.read() else {
            return false;
        };
        let Some(engine) = guard.as_ref() else {
            return false;
        };
        let source = first_party.unwrap_or("");
        let Ok(req) = Request::new(url, source, "other", method) else {
            return false;
        };
        engine.check_network_request(&req).should_block()
    }

    /// Builds the cosmetic filtering script for a page (hide rules + scriptlets).
    pub fn cosmetic_script(&self, page_url: &str) -> Option<String> {
        if !page_url.starts_with("http://") && !page_url.starts_with("https://") {
            return None;
        }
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

