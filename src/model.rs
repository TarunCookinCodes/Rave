use serde::{Deserialize, Serialize};

pub const INTERNAL_URL_PREFIX: &str = "rave://";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub search_engine: String,
    #[serde(default)]
    pub custom_engines: Vec<CustomEngine>,
    #[serde(default)]
    pub flags: Flags,
    pub bookmark_bar_visible: bool,
    pub restore_tabs: bool,
    pub shields_enabled: bool,
    pub adblock_enabled: bool,
    pub strip_tracking_params: bool,
    pub allow_media_permissions: bool,
    pub memory_saver: bool,
    pub migration_banner_dismissed: bool,
    /// "system" | "light" | "dark"
    pub theme: String,
    /// Per-site zoom levels (host -> zoom), remembered when the remember_zoom flag is on.
    #[serde(default)]
    pub zoom_sites: std::collections::HashMap<String, f64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            search_engine: "brave".to_string(),
            custom_engines: Vec::new(),
            flags: Flags::default(),
            bookmark_bar_visible: false,
            restore_tabs: true,
            shields_enabled: true,
            adblock_enabled: true,
            strip_tracking_params: true,
            allow_media_permissions: false,
            memory_saver: true,
            migration_banner_dismissed: false,
            theme: "system".to_string(),
            zoom_sites: std::collections::HashMap::new(),
        }
    }
}

impl Settings {
    /// Clamp flags, drop invalid custom engines and fall back to the default engine.
    pub fn sanitize(&mut self) {
        self.flags.sanitize();
        self.custom_engines.retain(|c| !c.id.trim().is_empty() && valid_engine_url(&c.url));
        if self.custom_engines.len() > 50 {
            self.custom_engines.truncate(50);
        }
        if !engine_known(&self.search_engine, &self.custom_engines) {
            self.search_engine = DEFAULT_ENGINE.to_string();
        }
        if !matches!(self.theme.as_str(), "light" | "dark" | "system") {
            self.theme = "system".to_string();
        }
    }
}

/// Experimental toggles, like the flags on a Chromium flags page.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Flags {
    /// Split HTTP(S) downloads into parallel Range parts.
    pub parallel_downloads: bool,
    /// Maximum number of parts per download (1 to 32).
    pub download_parts: u32,
    /// Smooth transitions and motion in the Rave interface.
    pub smooth_animations: bool,
    /// Minutes an inactive tab waits before Memory Saver puts it to sleep.
    pub memory_saver_minutes: u32,
    /// Load real site icons from the DuckDuckGo icon service.
    pub favicon_service: bool,
    /// Ask for a second confirmation (press close again) before a web tab closes.
    pub confirm_close: bool,
    /// Remember the zoom level set per website and restore it next time.
    pub remember_zoom: bool,
}

impl Default for Flags {
    fn default() -> Self {
        Self {
            parallel_downloads: true,
            download_parts: 32,
            smooth_animations: true,
            memory_saver_minutes: 1,
            favicon_service: true,
            confirm_close: false,
            remember_zoom: true,
        }
    }
}

impl Flags {
    pub fn sanitize(&mut self) {
        self.download_parts = self.download_parts.clamp(1, 32);
                    self.memory_saver_minutes = match self.memory_saver_minutes {
                1 | 5 | 15 | 30 => self.memory_saver_minutes,
                _ => 1,
            };
    }
}

/// A search engine the user added. `url` holds `%s` where the query goes.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CustomEngine {
    pub id: String,
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug)]
pub struct Engine {
    pub id: String,
    pub name: String,
    /// URL template. `{q}` or `%s` is replaced with the encoded query.
    pub template: String,
}

pub const DEFAULT_ENGINE: &str = "brave";

/// Built-in engines: (id, name, URL template).
pub const BUILTIN_ENGINES: [(&str, &str, &str); 7] = [
    ("brave", "Brave Search", "https://search.brave.com/search?q={q}"),
    ("exa", "Exa", "https://exa.ai/search?q={q}"),
    ("google", "Google", "https://www.google.com/search?q={q}"),
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q={q}"),
    ("bing", "Bing", "https://www.bing.com/search?q={q}"),
    ("startpage", "Startpage", "https://www.startpage.com/sp/search?query={q}"),
    ("ecosia", "Ecosia", "https://www.ecosia.org/search?q={q}"),
];

pub fn valid_engine_url(url: &str) -> bool {
    let u = url.trim();
    if !(u.starts_with("http://") || u.starts_with("https://")) {
        return false;
    }
    if u.chars().any(|c| c.is_whitespace()) {
        return false;
    }
    if !u.contains("%s") && !u.contains("{q}") {
        return false;
    }
    url::Url::parse(&u.replace("%s", "test").replace("{q}", "test"))
        .map(|p| p.host_str().is_some())
        .unwrap_or(false)
}

impl Engine {
    pub fn search_url(&self, query: &str) -> String {
        let q = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
        if self.template.contains("{q}") {
            self.template.replace("{q}", &q)
        } else if self.template.contains("%s") {
            self.template.replace("%s", &q)
        } else {
            let mut base = self.template.clone();
            if !base.contains('?') {
                base.push('?');
            } else if !base.ends_with('?') && !base.ends_with('&') {
                base.push('&');
            }
            base.push_str("q=");
            base.push_str(&q);
            base
        }
    }
}

pub fn engine_known(id: &str, custom: &[CustomEngine]) -> bool {
    BUILTIN_ENGINES.iter().any(|(bid, _, _)| *bid == id) || custom.iter().any(|c| c.id == id)
}

/// Look up an engine by id. Unknown ids fall back to the default engine.
pub fn resolve_engine(id: &str, custom: &[CustomEngine]) -> Engine {
    for (bid, name, tmpl) in BUILTIN_ENGINES {
        if bid == id {
            return Engine {
                id: bid.to_string(),
                name: name.to_string(),
                template: tmpl.to_string(),
            };
        }
    }
    for c in custom {
        if c.id == id {
            return Engine {
                id: c.id.clone(),
                name: c.name.clone(),
                template: c.url.clone(),
            };
        }
    }
    let (bid, name, tmpl) = BUILTIN_ENGINES[0];
    Engine {
        id: bid.to_string(),
        name: name.to_string(),
        template: tmpl.to_string(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub folder: String,
    #[serde(default)]
    pub in_bar: bool,
    pub added_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visit_count: i64,
    /// Unix seconds (UTC).
    pub last_visit: i64,
    #[serde(default = "default_source")]
    pub source: String,
}

fn default_source() -> String {
    "rave".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credential {
    pub id: u64,
    pub origin: String,
    pub username: String,
    pub password: String,
    pub created_at: i64,
}

impl Credential {
    pub fn info(&self) -> CredentialInfo {
        CredentialInfo {
            id: self.id,
            origin: self.origin.clone(),
            username: self.username.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CredentialInfo {
    pub id: u64,
    pub origin: String,
    pub username: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadEntry {
    pub id: u64,
    pub url: String,
    pub filename: String,
    pub path: String,
    pub status: String,
    pub started_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MigrationCounts {
    pub bookmarks: usize,
    pub history: usize,
    pub logins: usize,
    pub logins_failed: usize,
    pub cookies: usize,
    pub cookies_failed: usize,
    pub cookies_skipped: usize,
    pub cookies_pending: bool,
    pub autofill_entries: usize,
    pub search_engines: usize,
    #[serde(default)]
    pub extensions: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MigrationReport {
    pub source: String,
    pub profile: String,
    pub timestamp: i64,
    pub counts: MigrationCounts,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ImportedCookie {
    pub host_key: String,
    pub name: String,
    pub value: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: i32,
    /// Unix seconds; None for a session cookie.
    pub expires: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct ImportedPrefs {
    pub bookmark_bar_visible: Option<bool>,
    pub restore_tabs: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct ImportBundle {
    pub report: MigrationReport,
    pub bookmarks: Vec<Bookmark>,
    pub history: Vec<HistoryEntry>,
    pub credentials: Vec<Credential>,
    pub cookies: Vec<ImportedCookie>,
    pub autofill_entries: usize,
    pub search_engines: usize,
    pub prefs: ImportedPrefs,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionTab {
    pub url: String,
    #[serde(default)]
    pub title: String,
    /// Per-tab zoom level (1.0 = 100%). Persisted so restored tabs keep their zoom.
    #[serde(default = "default_zoom")]
    pub zoom: f64,
}

fn default_zoom() -> f64 {
    1.0
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SessionFile {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ClosedTab {
    pub url: String,
    pub title: String,
    pub closed_at: i64,
    /// Tab-bar position the tab had when it was closed; reopen restores it there
    /// when that position still exists. Missing in older state files.
    #[serde(default)]
    pub pos: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TabUi {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub internal: Option<String>,
    pub loading: bool,
    pub incognito: bool,
    pub can_back: bool,
    pub can_forward: bool,
    pub active: bool,
    pub letter: String,
    pub hue: u32,
    #[serde(default)]
    pub sleeping: bool,
    /// Current page zoom (1.0 = 100%); shown as a badge on the tab when != 1.
    #[serde(default)]
    pub zoom: f64,
    /// Requests the ad blocker rejected for this tab so far this page load.
    #[serde(default)]
    pub blocked: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExtensionInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub permissions: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TopSiteUi {
    pub title: String,
    pub url: String,
    pub host: String,
    pub letter: String,
    pub hue: u32,
    pub visit_count: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct UiState {
    pub tabs: Vec<TabUi>,
    pub active_tab_id: u64,
    pub view: Option<String>,
    pub is_web: bool,
    pub active_url: String,
    pub active_title: String,
    pub active_incognito: bool,
    pub can_back: bool,
    pub can_forward: bool,
    pub loading: bool,
    pub settings: Settings,
    pub bookmarks: Vec<Bookmark>,
    pub bar_bookmarks: Vec<Bookmark>,
    pub top_sites: Vec<TopSiteUi>,
    pub migration: Option<MigrationReport>,
    pub downloads: Vec<DownloadEntry>,
    pub passwords: Vec<CredentialInfo>,
    pub history_count: usize,
    pub is_maximized: bool,
    pub is_fullscreen: bool,
    pub platform: &'static str,
    pub version: &'static str,
    pub webview_major: u32,
    pub webview_version: String,
    pub restart_required: bool,
    pub importing: bool,
    pub incognito_count: usize,
    pub import_error: Option<String>,
    pub extensions: Vec<ExtensionInfo>,
    pub adblock_lists: usize,
    /// Host name of the active web tab, or empty for Rave pages.
    pub current_host: String,
    /// True when the ad blocker is active for `current_host`.
    pub adblock_site_on: bool,
    /// Hosts where the user turned the ad blocker off.
    pub adblock_off_sites: Vec<String>,
    /// A newer Rave version announced by the update feed, if any.
    pub update_available: Option<crate::update::UpdateInfo>,
    /// Requests the ad blocker has blocked on the active page this load.
    #[serde(default)]
    pub active_blocked: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct Suggestion {
    pub kind: String,
    pub title: String,
    pub subtitle: String,
    pub url: String,
    pub letter: String,
    pub hue: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct HistoryItem {
    pub url: String,
    pub title: String,
    pub host: String,
    pub last_visit: i64,
    pub visit_count: i64,
    pub source: String,
    pub letter: String,
    pub hue: u32,
}

/// One or more exclusion rectangles for the chrome WebView's Win32 window region.
/// Coordinates are CSS pixels relative to the chrome WebView viewport.
#[derive(Clone, Copy, Debug)]
pub struct OverlayRect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}
