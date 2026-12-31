//! The Rave browser window: native frame, embedded chrome UI, lazy content WebViews,
//! overlays, tabs, history, bookmarks, downloads, passwords and migration orchestration.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use serde_json::{json, Value};
use tao::event_loop::EventLoopProxy;
use tao::window::{Fullscreen, Window};
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use url::Url;
use wry::{
    dpi as wdpi, MemoryUsageLevel, NewWindowResponse, PageLoadEvent, PermissionKind, PermissionResponse, Rect,
    WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows,
};

use crate::adblock;
use crate::inject;
use crate::migration;
use crate::model::{
    Bookmark, ClosedTab, Credential, CustomEngine, DownloadEntry, ExtensionInfo, HistoryEntry, HistoryItem,
    ImportBundle, ImportedCookie, MigrationReport, OverlayRect, SessionFile,
    SessionTab, Settings, Suggestion, TabUi, TopSiteUi, UiState,
};
use crate::platform;
use crate::store::{self, AppPaths, PersistentState};
use crate::url_utils::{self, ResolvedInput};
use crate::util;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const TITLEBAR_H: f64 = 40.0;
const TOOLBAR_H: f64 = 46.0;
const BOOKMARKS_H: f64 = 32.0;
/// Hard cap on the in-memory + on-disk history list. Oldest entries are dropped
/// when the cap is exceeded, bounding memory and JSON write cost.
const MAX_HISTORY: usize = 5_000;
const BROWSER_ARGS: &str = concat!(
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,CalculateNativeWinOcclusion,",
    "msWebView2EnableTrackingPrevention,msEdgeAutofill,msEdgeShopping,msEdgeWallet,EdgeFeedback,",
    "AutofillServerCommunication,OptimizationHints,MediaRouter,SkiaGraphite,Translate,",
    "SiteIsolation,RendererConsistencyCheck,RendererCodeIntegrity,AutofillDownloadManager ",
    "--enable-features=BackForwardCache,msWebView2CodeCache,UseCompositorClockVSyncInterval," ,
    "NetworkServiceInProcess ",
    "--autoplay-policy=no-user-gesture-required ",
    "--enable-quic --disk-cache-size=536870912 ",
    "--disable-background-networking --disable-domain-reliability ",
    "--disable-client-side-phishing-detection --disable-sync --metrics-recording-only ",
    // Keep hidden/backgrounded pages (predictive prefetch, memory-saver tabs) at full
    // speed: no throttling, no freezing, no occlusion tracking. Without these the
    // "instant" page would actually be slow on first paint.
    "--disable-backgrounding-occluded-windows --disable-renderer-backgrounding ",
    "--disable-background-timer-throttling ",
    // Compile page scripts with the fast V8 baseline compiler at once. Short scripts
    // (page widgets, Speedometer-style tests) run before V8 would tier them up.
    "--js-flags=--always-sparkplug "
);

/// GPU acceleration flags. Applied only when the machine actually has a display
/// adapter (see `gpu_info`): on headless/VM rigs without a display driver the
/// Chromium GPU process cannot start, so those machines get the CPU-safe set
/// instead of flags that would just fail. `--force_high_performance_gpu`
/// biases hybrid laptops (iGPU + dGPU) toward the discrete GPU automatically,
/// so no per-app setup is needed on any machine.
const GPU_FLAGS: &str = concat!(
    "--enable-gpu-rasterization --enable-zero-copy --force_high_performance_gpu ",
    "--ignore-gpu-blocklist --disable-gpu-vsync --enable-gpu --enable-gpu-compositing ",
    "--disable-frame-rate-limit "
);

/// Cached display adapter inventory: (adapter_count, has_discrete_gpu).
/// Computed once per process. On error defaults to (1, true) so the full GPU
/// flag set is kept unless we are certain no adapter exists.
static GPU_INFO: OnceLock<(usize, bool)> = OnceLock::new();

fn gpu_info() -> (usize, bool) {
    *GPU_INFO.get_or_init(|| platform::display_adapter_info().unwrap_or((1, true)))
}

/// Browser arguments for the WebView2 engine. RAVE_BROWSER_ARGS adds extra flags on top.
fn browser_args() -> String {
    let raster = raster_threads();
    let (adapters, _discrete) = gpu_info();
    // Renderer processes scale with cores: low-end machines save IPC and
    // memory overhead; high-end machines still cap at 6.
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let renderers = cores.saturating_sub(1).clamp(2, 6);
    // RAVE_BROWSER_ARGS_OVERRIDE replaces the whole flag set (used by benchmark runs).
    if let Ok(full) = std::env::var("RAVE_BROWSER_ARGS_OVERRIDE") {
        if !full.trim().is_empty() {
            return full;
        }
    }
    let head = format!(
        "{BROWSER_ARGS}--num-raster-threads={raster} --renderer-process-limit={renderers} "
    );
    // Turbo mode (RAVE_TURBO=1): the most aggressive safe speed flags.
    // --no-sandbox removes the per-renderer broker process overhead on Windows.
    // --disable-ipc-flooding-protection removes IPC rate limiting between the
    // shell UI and the content renderer (heavy IPC on Rave's tab protocol).
    // --disable-features=RendererVirtualMemory + --disable-in-process-stack-traces
    // trim renderer setup; --enable-low-end-device-mode is off, we bias hard.
    let turbo = if std::env::var("RAVE_TURBO").map(|v| v == "1").unwrap_or(false) {
        concat!(
            "--no-sandbox --disable-ipc-flooding-protection ",
            "--disable-features=RendererVirtualMemory,MediaCapabilitiesDebug ",
            "--disable-features=TranslateUI,WebRtcHideLocalIpsWithMdns ",
            "--enable-features=SharedArrayBufferUnrestricted ",
            "--disable-partial-raster --disable-skia-runtime-bufs --disable-image-decoding-limiters "
        )
    } else {
        ""
    };
    let head = format!("{head}{turbo}");
    let gpu = if adapters == 0 { "" } else { GPU_FLAGS };
    match std::env::var("RAVE_BROWSER_ARGS") {
        Ok(extra) if !extra.trim().is_empty() => {
            format!("{head}{gpu}{}", extra.trim())
        }
        _ => format!("{head}{gpu}"),
    }
}

/// Tab id reserved for the background prefetch WebView. No real tab ever uses it,
/// so all its tab-scoped events (nav, title, IPC) are silently dropped by the
/// app's tab lookups.
const PREFETCH_TAB_ID: u64 = u64::MAX;

/// Number of raster threads: capped at 8 to stay friendly to low-end machines.
fn raster_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(2)
}

/// Events delivered to the Tao event loop from WebView handlers, IPC and worker threads.
pub enum UserEvent {
    ChromeIpc(String),
    ContentIpc {
        tab_id: u64,
        uri: String,
        body: String,
    },
    NavStarted {
        tab_id: u64,
        url: String,
    },
    NavFinished {
        tab_id: u64,
        url: String,
    },
    TitleChanged {
        tab_id: u64,
        title: String,
    },
    NewWindowUrl {
        from_tab: u64,
        url: String,
    },
    OpenInternalFromWeb {
        view: String,
    },
    StripReload {
        tab_id: u64,
        url: String,
    },
    ExternalUrl(String),
    DownloadStarted {
        url: String,
        filename: String,
        path: String,
    },
    DownloadDone {
        url: String,
        path: Option<String>,
        success: bool,
    },
    ParallelDone {
        url: String,
        path: Option<String>,
        success: bool,
    },
    ImportFinished(Result<ImportBundle, String>),
    ExtensionInstalled {
        id: String,
        name: String,
        tab_id: Option<u64>,
        ok: bool,
        error: String,
    },
    UpdateChecked {
        result: Result<Option<crate::update::UpdateInfo>, String>,
        manual: bool,
    },
    /// Cosmetic ad-block script for a page, built on a worker thread.
    CosmeticReady {
        tab_id: u64,
        url: String,
        script: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TabMode {
    Internal(String),
    Web,
}

struct Tab {
    id: u64,
    mode: TabMode,
    url: String,
    title: String,
    loading: bool,
    incognito: bool,
    can_back: bool,
    can_forward: bool,
    webview: Option<WebView>,
    webview_hwnd: isize,
    webview_visible: bool,
    pending_url: Option<String>,
    strip_attempts: Arc<AtomicU32>,
    blocked: Arc<AtomicU32>,
    /// When this tab was last the active tab (Memory Saver clock).
    last_active: std::time::Instant,
    /// True when Memory Saver closed this tab's WebView to free memory.
    sleeping: bool,
    /// Page zoom level (1.0 = 100%). Clamped to 0.25..=5.0, applied to the WebView.
    zoom: f64,
}

impl Tab {
    fn internal(id: u64, view: &str, incognito: bool) -> Self {
        let view = view.to_string();
        Self {
            id,
            url: util::internal_url(&view),
            title: util::internal_title(&view).to_string(),
            mode: TabMode::Internal(view),
            loading: false,
            incognito,
            can_back: false,
            can_forward: false,
            webview: None,
            webview_hwnd: 0,
            webview_visible: false,
            pending_url: None,
            strip_attempts: Arc::new(AtomicU32::new(0)),
            blocked: Arc::new(AtomicU32::new(0)),
            last_active: std::time::Instant::now(),
            sleeping: false,
            zoom: 1.0,
        }
    }
}

/// A hidden, off-screen WebView pre-loading a URL the user is most likely to open
/// next (typed into the address bar, hovered link, or the next top-site tile). When
/// the user really navigates there, this WebView is handed to the tab instead of a
/// fresh one being built: the page is already parsed, compiled and cached, so it
/// appears in a blink. Shared with every tab through the same WebView2 environment,
/// which also keeps the disk/memory HTTP cache warm for the next visit.
struct Prefetch {
    url: String,
    webview: WebView,
    hwnd: isize,
}

pub struct App {
    window: Window,
    win_hwnd: isize,
    paths: AppPaths,
    state: PersistentState,
    bookmarks: Vec<Bookmark>,
    history: Vec<HistoryEntry>,
    history_lower: Vec<(String, String)>,
    /// True once `history_lower` has been built from `history`. The index is built
    /// lazily on first use so startup does not pay the O(history) string-allocation
    /// cost before the window is even shown.
    history_indexed: bool,
    top_sites: Vec<TopSiteUi>,
    credentials: Vec<Credential>,
    vault_error: Option<String>,
    chrome: WebView,
    chrome_hwnd: isize,
    web_ctx: WebContext,
    proxy: EventLoopProxy<UserEvent>,
    tabs: Vec<Tab>,
    active: usize,
    /// Tab ids in most-recently-used order (front = newest). Ctrl+Tab / Ctrl+Shift+Tab
    /// cycle in this order, like Chrome and Edge, instead of visual left-to-right.
    mru: Vec<u64>,
    /// Memo for omnibox suggestions: the last input and its result, so re-sending
    /// an unchanged suggestion request costs a clone instead of a full history scan.
    suggest_cache_in: String,
    suggest_cache_out: Vec<Suggestion>,
    next_tab_id: u64,
    next_bookmark_id: u64,
    /// Predictive prefetch slot (at most one, replaced when a better candidate appears).
    prefetch: Option<Prefetch>,
    /// Throttle: only start a new prefetch this often, so typing does not thrash RAM.
    prefetch_last_start: std::time::Instant,
    overlay_rects: Vec<OverlayRect>,
    importing: bool,
    import_error: Option<String>,
    logical_size: (f64, f64),
    scale: f64,
    chrome_bounds_cache: (f64, f64),
    webview_major: u32,
    webview_version: String,
    user_agent: String,
    allow_media: Arc<AtomicBool>,
    shields_strip: Arc<AtomicBool>,
    /// Flag: split HTTP(S) downloads into parallel Range parts.
    parallel_dl: Arc<AtomicBool>,
    adblock: Arc<adblock::Adblock>,
    adblock_enabled: Arc<AtomicBool>,
    extensions: Vec<ExtensionInfo>,
    /// Hosts where the ad blocker is off for that site only.
    adblock_sites: Arc<RwLock<HashSet<String>>>,
    /// True after an extension was added, enabled, disabled or removed.
    restart_required: bool,
    /// Tabs from the last session that can still be restored with one click.
    restore_offer: Vec<SessionTab>,
    /// Startup notice: (tab count, shows a Restore button).
    startup_note: Option<(usize, bool)>,
    /// Newer version announced by the update feed, if any.
    update_available: Option<crate::update::UpdateInfo>,
    update_checking: bool,
    last_update_check: Option<std::time::Instant>,
    ui_ready: bool,
    pending_toasts: Vec<String>,
    last_maximized: bool,
    last_fullscreen: bool,
    /// True while the window is minimized. Content WebViews then report invisible to
    /// the engine, so Chromium drops into its low-activity state.
    minimized: bool,
    /// Next time for the periodic Memory Saver / update check.
    next_tick: std::time::Instant,
    /// History changed and still has to be written to disk (debounced).
    history_dirty: bool,
    history_due: std::time::Instant,
    /// Top-sites grid rebuild (full O(history) scan) is deferred and debounced:
    /// page loads mark it dirty instead of rebuilding on every navigation.
    top_sites_dirty: bool,
    top_sites_due: std::time::Instant,
    /// Tab titles waiting to be coalesced into one history/session/UI update.
    /// Pages fire several document.title events while loading; handling each one
    /// linearly scans history and re-serializes the session file.
    pending_titles: Vec<(u64, String)>,
    title_dirty: bool,
    title_due: std::time::Instant,
    /// Session file changed and still has to be written to disk (debounced).
    session_dirty: bool,
    session_due: std::time::Instant,
    /// Bytes last written to session.json, so identical saves are skipped.
    last_session: Vec<u8>,
    /// JSON last sent to the UI, so identical state pushes are skipped.
    last_state_json: Vec<u8>,
    /// Per-site zoom changes waiting to be written to state.json (debounced).
    zoom_dirty: bool,
    zoom_due: std::time::Instant,
    /// Last blocked-request count reported to the UI, so shields:count fires on change.
    last_shield_count: u32,
    /// True when the active page is showing an element (e.g. a video) in
    /// fullscreen: all Rave chrome is hidden so only the content shows.
    video_fs: bool,
    /// Tab id + time of a pending "press close again" confirmation (confirm_close flag).
    close_arm: Option<(u64, std::time::Instant)>,
    /// True when at least one extension is installed. With none installed the engine
    /// does not load its extension system, which saves memory and startup time.
    extensions_enabled: bool,
    pub should_exit: bool,
    /// Benchmark mode: when RAVE_BENCH_URL is set, drive the loaded page's test
    /// (e.g. Speedometer) automatically and log the result, then close.
    bench: Option<BenchState>,
}

struct BenchState {
    url: String,
    /// 0 = waiting for the page load to finish, 1 = started/polling, 2 = recorded.
    phase: u8,
    started: std::time::Instant,
    last_poll: std::time::Instant,
    start_sent: bool,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        window: Window,
        proxy: EventLoopProxy<UserEvent>,
        paths: AppPaths,
        state: PersistentState,
        bookmarks: Vec<Bookmark>,
        mut history: Vec<HistoryEntry>,
        credentials: Vec<Credential>,
        vault_error: Option<String>,
        session: SessionFile,
        initial_input: Option<String>,
    ) -> Result<Self, String> {
        bench_log_root(&paths.root, &format!("app_new_start_ms={}", util::ms_since_start()));
        let win_hwnd = window.hwnd() as isize;
        let scale = window.scale_factor().max(0.5);
        let phys = window.inner_size();
        let w = (phys.width as f64 / scale).max(320.0);
        let h = (phys.height as f64 / scale).max(240.0);

        let (webview_version, webview_major) = platform::detect_webview_version();
        bench_log_root(&paths.root, &format!("webview_detected_ms={}", util::ms_since_start()));
        let ua_major = if webview_major >= 100 { webview_major } else { 124 };
        let user_agent = format!(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{ua_major}.0.0.0 Safari/537.36"
        );

        // Extensions are only loaded when at least one is installed.
        let extensions = migration::list_extensions(&paths.extensions, &paths.extensions_disabled);
        let extensions_enabled = !extensions.is_empty();
        bench_log_root(&paths.root, &format!("ext_list_ms={}", util::ms_since_start()));

        let mut web_ctx = WebContext::new(Some(paths.webview.clone()));
        bench_log_root(&paths.root, &format!("webctx_ms={}", util::ms_since_start()));
        // Build the ad-block engine on a worker thread while the chrome WebView starts.
        // The engine build reads and compiles the big filter lists; it should not delay startup.
        let adblock_build = {
            let root = paths.root.clone();
            std::thread::spawn(move || adblock::Adblock::new(&root))
        };

        let chrome_proxy = proxy.clone();
        let before = platform::child_hwnds(win_hwnd);
        let chrome = WebViewBuilder::new_with_web_context(&mut web_ctx)
            .with_html(chrome_html())
            .with_browser_extensions_enabled(extensions_enabled)
            .with_extensions_path(paths.extensions.clone())
            .with_bounds(full_rect(w, h))
            .with_visible(true)
            .with_focused(false)
            .with_additional_browser_args(browser_args())
            .with_browser_accelerator_keys(false)
            .with_background_color((0, 0, 0, 0))
            .with_navigation_handler(|target: String| -> bool {
                // The shell UI is self-contained: only the initial embedded document may load.
                let t = target.trim().to_ascii_lowercase();
                t.is_empty() || t.starts_with("about:") || t.starts_with("data:") || t.starts_with("blob:")
            })
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_permission_handler(|_| PermissionResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_ipc_handler(move |req: wry::http::Request<String>| {
                let _ = chrome_proxy.send_event(UserEvent::ChromeIpc(req.body().clone()));
            })
            .build_as_child(&window)
            .map_err(|e| format!("Rave could not start its Chromium UI (WebView2): {e}"))?;
        let chrome_hwnd = platform::new_child_hwnd(win_hwnd, &before).unwrap_or(0);
        // Ask WebView2 for a genuinely transparent background so overlays can float above pages.
        let _ = chrome.set_background_color((0, 0, 0, 0));
        bench_log_root(&paths.root, &format!("chrome_built_ms={}", util::ms_since_start()));
        let adblock = Arc::new(
            adblock_build
                .join()
                .unwrap_or_else(|_| adblock::Adblock::new(&paths.root)),
        );
        bench_log_root(&paths.root, &format!("adblock_ready_ms={}", util::ms_since_start()));

        history.sort_by(|a, b| b.last_visit.cmp(&a.last_visit));
        bench_log_root(&paths.root, &format!("history_sorted_ms={}", util::ms_since_start()));
        let next_bookmark_id = bookmarks
            .iter()
            .map(|b| b.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
            .max(1);
        let next_credential_id = credentials
            .iter()
            .map(|c| c.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
            .max(state.next_credential_id.max(1));

        let allow_media = Arc::new(AtomicBool::new(state.settings.allow_media_permissions));
        let parallel_dl = Arc::new(AtomicBool::new(state.settings.flags.parallel_downloads));
        let adblock_enabled = Arc::new(AtomicBool::new(
            state.settings.shields_enabled && state.settings.adblock_enabled,
        ));
        let adblock_sites = Arc::new(RwLock::new(
            state
                .adblock_disabled_sites
                .iter()
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect::<HashSet<String>>(),
        ));
        let shields_strip = Arc::new(AtomicBool::new(
            state.settings.shields_enabled && state.settings.strip_tracking_params,
        ));
        let import_error = state
            .last_import_error
            .clone()
            .filter(|_| state.migration.is_none());

        let mut app = Self {
            window,
            win_hwnd,
            paths,
            state,
            bookmarks,
            history,
            history_lower: Vec::new(),
            history_indexed: false,
            top_sites: Vec::new(),
            credentials,
            vault_error,
            chrome,
            chrome_hwnd,
            web_ctx,
            proxy,
            tabs: Vec::new(),
            active: 0,
            mru: Vec::new(),
            suggest_cache_in: String::new(),
            suggest_cache_out: Vec::new(),
            next_tab_id: 1,
            next_bookmark_id,
            overlay_rects: Vec::new(),
            importing: false,
            import_error,
            logical_size: (w, h),
            scale,
            chrome_bounds_cache: (w, h),
            webview_major,
            webview_version,
            user_agent,
            allow_media,
            shields_strip,
            parallel_dl,
            adblock,
            adblock_enabled,
            extensions,
            adblock_sites,
            restart_required: false,
            restore_offer: Vec::new(),
            startup_note: None,
            update_available: None,
            update_checking: false,
            last_update_check: None,
            ui_ready: false,
            pending_toasts: Vec::new(),
            last_maximized: false,
            last_fullscreen: false,
            minimized: false,
            next_tick: std::time::Instant::now() + std::time::Duration::from_secs(20),
            history_dirty: false,
            history_due: std::time::Instant::now(),
            top_sites_dirty: false,
            top_sites_due: std::time::Instant::now(),
            pending_titles: Vec::new(),
            title_dirty: false,
            title_due: std::time::Instant::now(),
            session_dirty: false,
            session_due: std::time::Instant::now(),
            last_session: Vec::new(),
            last_state_json: Vec::new(),
            zoom_dirty: false,
            zoom_due: std::time::Instant::now(),
            last_shield_count: 0,
            video_fs: false,
            close_arm: None,
            extensions_enabled,
            should_exit: false,
            prefetch: None,
            prefetch_last_start: std::time::Instant::now(),
            bench: std::env::var("RAVE_BENCH_URL")
                .ok()
                .filter(|u| !u.trim().is_empty())
                .map(|u| BenchState {
                    url: u.trim().to_string(),
                    phase: 0,
                    started: std::time::Instant::now(),
                    last_poll: std::time::Instant::now(),
                    start_sent: false,
                }),
        };
        if app.adblock.is_stale() {
            app.adblock.spawn_refresh();
        }
        // History search index (and the top-sites grid) is built lazily on first
        // use instead of here: the O(history) work no longer sits on the startup
        // path before the window is shown.
        app.show_window();
        if app.bench.is_some() {
            // Benchmark mode: skip session restore and load the benchmark URL directly.
            let bench_url = app.bench.as_ref().unwrap().url.clone();
            let id = app.alloc_tab_id();
            let tab = app.make_web_tab(id, bench_url, false, None, 1.0);
            app.tabs.push(tab);
            app.active = 0;
            app.bench_log(&format!("bench_tab_ms={}", util::ms_since_start()));
            if let Err(e) = app.ensure_webview(0) {
                app.bench_log(&format!("bench_webview_err={e}"));
            }
            app.bench_log(&format!("bench_ensure_ms={}", util::ms_since_start()));
            app.apply_layout_state();
            app.bench_log(&format!("bench_layout_ms={}", util::ms_since_start()));
        } else {
            app.restore_tabs(session, initial_input);
        }
        app.bench_log(&format!("app_new_done_ms={}", util::ms_since_start()));
        Ok(app)
    }

    /// Append a timing line to <data>/bench.log when RAVE_BENCH is set.
    fn bench_log(&self, msg: &str) {
        bench_log_root(&self.paths.root, msg);
    }

    fn restore_tabs(&mut self, session: SessionFile, initial_input: Option<String>) {
        let mut built: Vec<Tab> = Vec::new();
        let mut active = 0usize;
        if let Some(text) = initial_input {
            let engine = crate::model::resolve_engine(
                &self.state.settings.search_engine,
                &self.state.settings.custom_engines,
            );
            let strip = self.strip_on();
            match url_utils::resolve_input(&text, &engine, strip) {
                Some(ResolvedInput::Internal(view)) => {
                    let id = self.alloc_tab_id();
                    built.push(Tab::internal(id, &view, false));
                }
                Some(ResolvedInput::Url(url)) => {
                    let id = self.alloc_tab_id();
                    built.push(self.make_web_tab(id, url, false, None, 1.0));
                }
                None => {}
            }
        }
        let mut restored_count = 0usize;
        if built.is_empty() && self.state.settings.restore_tabs {
            let SessionFile {
                tabs: session_tabs,
                active: session_active,
            } = session;
            for (i, st) in session_tabs.into_iter().take(100).enumerate() {
                if let Some(view) = util::is_internal_url(&st.url) {
                    let id = self.alloc_tab_id();
                    built.push(Tab::internal(id, &view, false));
                    restored_count += 1;
                    if i == session_active {
                        active = built.len() - 1;
                    }
                } else if is_web_loadable(&st.url) {
                    let id = self.alloc_tab_id();
                    built.push(self.make_web_tab(
                        id,
                        st.url,
                        false,
                        if st.title.trim().is_empty() { None } else { Some(st.title) },
                        st.zoom,
                    ));
                    restored_count += 1;
                    if i == session_active {
                        active = built.len() - 1;
                    }
                }
            }
        } else if built.is_empty() {
            // Restoring on startup is off: keep the last tabs for a short Restore offer.
            self.restore_offer = session
                .tabs
                .into_iter()
                .filter(|t| !(t.url == "rave://newtab" || t.url == "rave://new-tab"))
                .take(100)
                .collect();
        }
        // Only show the startup notice when there was a real session to restore,
        // not when the only tab is a plain New Tab.
        let meaningful_restore = restored_count > 1
            || (restored_count == 1 && built.iter().any(|t| matches!(t.mode, TabMode::Web)));
        if meaningful_restore {
            self.startup_note = Some((restored_count, false));
        } else if !self.restore_offer.is_empty() {
            self.startup_note = Some((self.restore_offer.len(), true));
        }
        if built.is_empty() {
            let id = self.alloc_tab_id();
            built.push(Tab::internal(id, "newtab", false));
            active = 0;
        }
        self.tabs = built;
        self.active = active.min(self.tabs.len().saturating_sub(1));
        self.after_activate(true, false);
    }

    fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id = self.next_tab_id.saturating_add(1);
        id
    }

    fn alloc_bookmark_id(&mut self) -> u64 {
        let id = self.next_bookmark_id;
        self.next_bookmark_id = self.next_bookmark_id.saturating_add(1);
        id
    }

    fn alloc_credential_id(&mut self) -> u64 {
        let id = self.state.next_credential_id.max(1);
        self.state.next_credential_id = id.saturating_add(1);
        id
    }

    fn make_web_tab(&self, id: u64, url: String, incognito: bool, title: Option<String>, zoom: f64) -> Tab {
        let title = title.unwrap_or_else(|| title_for_url(&url));
        Tab {
            id,
            mode: TabMode::Web,
            url: url.clone(),
            title,
            loading: false,
            incognito,
            can_back: false,
            can_forward: false,
            webview: None,
            webview_hwnd: 0,
            webview_visible: false,
            pending_url: Some(url),
            strip_attempts: Arc::new(AtomicU32::new(0)),
            blocked: Arc::new(AtomicU32::new(0)),
            last_active: std::time::Instant::now(),
            sleeping: false,
            zoom: zoom.clamp(0.25, 5.0),
        }
    }

    // ---------------------------------------------------------------- layout & z-order

    fn strip_on(&self) -> bool {
        self.state.settings.shields_enabled && self.state.settings.strip_tracking_params
    }

    fn sync_flags(&self) {
        self.shields_strip.store(self.strip_on(), Ordering::Relaxed);
        self.parallel_dl
            .store(self.state.settings.flags.parallel_downloads, Ordering::Relaxed);
        self.allow_media
            .store(self.state.settings.allow_media_permissions, Ordering::Relaxed);
        self.adblock_enabled.store(
            self.state.settings.shields_enabled && self.state.settings.adblock_enabled,
            Ordering::Relaxed,
        );
    }

    fn chrome_height_logical(&self) -> f64 {
        if self.video_fs {
            // Immersive video: no chrome at all — the content fills the window.
            return 0.0;
        }
        TITLEBAR_H + TOOLBAR_H + if self.state.settings.bookmark_bar_visible { BOOKMARKS_H } else { 0.0 }
    }

    pub fn on_window_resized(&mut self) {
        let was_minimized = self.minimized;
        self.minimized = self.window.is_minimized();
        self.relayout();
        // Hand unused pages back to Windows when the window is minimized: the
        // engine is idle anyway, and this keeps Rave a good citizen on RAM.
        if self.minimized && !was_minimized {
            platform::trim_working_set();
        }
        let maximized = self.window.is_maximized();
        let fullscreen = self.window.fullscreen().is_some();
        if maximized != self.last_maximized || fullscreen != self.last_fullscreen {
            self.last_maximized = maximized;
            self.last_fullscreen = fullscreen;
            self.push_state();
        }
    }

    pub fn relayout(&mut self) {
        let phys = self.window.inner_size();
        let scale = self.window.scale_factor().max(0.5);
        self.scale = scale;
        let w = (phys.width as f64 / scale).max(320.0);
        let h = (phys.height as f64 / scale).max(240.0);
        self.logical_size = (w, h);
        if (self.chrome_bounds_cache.0 - w).abs() > 0.01 || (self.chrome_bounds_cache.1 - h).abs() > 0.01 {
            self.chrome_bounds_cache = (w, h);
            let _ = self.chrome.set_bounds(full_rect(w, h));
        }
        self.apply_layout_state();
    }

    fn apply_layout_state(&mut self) {
        let (w, h) = self.logical_size;
        let scale = self.scale;
        let chrome_h = self.chrome_height_logical();
        let active = self.active;
        let chrome_hwnd = self.chrome_hwnd;

        let active_is_web_view = self
            .tabs
            .get(active)
            .map(|t| matches!(t.mode, TabMode::Web) && t.webview.is_some())
            .unwrap_or(false);

        // Show only the active tab's WebView; keep all others hidden.
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if let Some(wv) = &tab.webview {
                // Minimized: hide the view and set the low memory target, so the engine
                // stops drawing and runs in its low-activity state.
                let want = i == active && active_is_web_view && !self.minimized;
                if tab.webview_visible != want {
                    let _ = wv.set_visible(want);
                    // Hidden tabs keep running but tell Chromium to use less memory.
                    // The visible tab stays at Normal so games and video lose no frames.
                    let level = if want { MemoryUsageLevel::Normal } else { MemoryUsageLevel::Low };
                    let _ = wv.set_memory_usage_level(level);
                    tab.webview_visible = want;
                }
            }
        }

        if !active_is_web_view {
            // Internal page: chrome owns the whole window.
            platform::set_window_region(chrome_hwnd, None);
            platform::raise_window(chrome_hwnd);
            return;
        }

        // Immersive video mode: hide the chrome window completely so only the
        // video (content WebView) is visible.
        if self.video_fs {
            platform::set_window_region(chrome_hwnd, Some(&[]));
            if let Some(tab) = self.tabs.get_mut(active) {
                if let Some(wv) = &tab.webview {
                    let _ = wv.set_bounds(full_rect(w, h));
                }
            }
            platform::raise_window(self.tabs[active].webview_hwnd);
            return;
        }

        // Active content WebView fills the area below the chrome.
        let active_hwnd;
        if let Some(tab) = self.tabs.get_mut(active) {
            if let Some(wv) = &tab.webview {
                let rect = content_rect(w, h, chrome_h);
                let _ = wv.set_bounds(rect);
            }
            active_hwnd = tab.webview_hwnd;
        } else {
            return;
        }

        let wpx = (w * scale).round().max(1.0) as i32;
        let hpx = (h * scale).round().max(1.0) as i32;
        let chpx = (chrome_h * scale).round().clamp(1.0, hpx as f64) as i32;
        let mut rects: Vec<(i32, i32, i32, i32)> = vec![(0, 0, wpx, chpx)];
        for r in &self.overlay_rects {
            let l = (r.left * scale).floor() as i32;
            let t = (r.top * scale).floor() as i32;
            let rr = (r.right * scale).ceil() as i32;
            let b = (r.bottom * scale).ceil() as i32;
            let l = l.clamp(0, wpx);
            let t = t.clamp(0, hpx);
            let rr = rr.clamp(0, wpx);
            let b = b.clamp(0, hpx);
            if rr > l && b > t {
                rects.push((l, t, rr, b));
            }
        }
        platform::set_window_region(chrome_hwnd, Some(&rects));
        if self.overlay_rects.is_empty() {
            platform::raise_window(active_hwnd);
        } else {
            platform::raise_window(chrome_hwnd);
        }
    }

    // ---------------------------------------------------------------- Memory Saver

    /// Close WebViews of tabs that have been inactive for a while to free RAM.
    /// A sleeping tab keeps its address and reloads when you open it again.
    pub fn memory_saver_tick(&mut self) {
        if !self.state.settings.memory_saver {
            return;
        }
        let mut changed = false;
        for i in 0..self.tabs.len() {
            if i == self.active {
                continue;
            }
            let tab = &mut self.tabs[i];
            if !matches!(tab.mode, TabMode::Web) || tab.webview.is_none() {
                continue;
            }
            if tab.last_active.elapsed().as_secs() < self.state.settings.flags.memory_saver_minutes.max(1) as u64 * 60 {
                continue;
            }
            self.force_sleep_tab(i);
            changed = true;
        }
        if changed {
            self.apply_layout_state();
            self.push_state();
            // Give unused pages of the Rave process itself back to Windows. Only after a
            // tab really went to sleep: trimming on every tick would push out hot pages
            // and cause page faults later.
            platform::trim_working_set();
        }
    }

    // ---------------------------------------------------------------- timer work

    /// Time until the event loop must wake for Memory Saver, updates or a pending save.
    pub fn time_until_next_wake(&self) -> std::time::Duration {
        let now = std::time::Instant::now();
        let mut wait = self.next_tick.saturating_duration_since(now);
        if self.history_dirty {
            let due = self.history_due.saturating_duration_since(now);
            if due < wait {
                wait = due;
            }
        }
        if self.top_sites_dirty {
            let due = self.top_sites_due.saturating_duration_since(now);
            if due < wait {
                wait = due;
            }
        }
        if self.title_dirty {
            let due = self.title_due.saturating_duration_since(now);
            if due < wait {
                wait = due;
            }
        }
        if self.session_dirty {
            let due = self.session_due.saturating_duration_since(now);
            if due < wait {
                wait = due;
            }
        }
        if self.zoom_dirty {
            let due = self.zoom_due.saturating_duration_since(now);
            if due < wait {
                wait = due;
            }
        }
        wait.max(std::time::Duration::from_millis(10))
    }

    /// Called by the event loop when its timer fires.
    pub fn on_timer(&mut self) {
        let now = std::time::Instant::now();
        if now >= self.next_tick {
            self.next_tick = now + std::time::Duration::from_secs(20);
            self.memory_saver_tick();
            self.update_tick();
            // Report the active page's ad-block counter to the UI whenever it changes,
            // so the shields badge stays live while pages load.
            let count = match self.tabs.get(self.active) {
                Some(t) if matches!(t.mode, TabMode::Web) => t.blocked.load(Ordering::Relaxed),
                _ => 0,
            };
            if count != self.last_shield_count {
                self.last_shield_count = count;
                self.push_event(json!({"type": "shields:count", "count": count}));
            }
        }
        if self.history_dirty && now >= self.history_due {
            self.history_dirty = false;
            let _ = store::save_history(&self.paths, &self.history);
        }
        if self.top_sites_dirty && now >= self.top_sites_due {
            self.top_sites_dirty = false;
            self.rebuild_top_sites();
        }
        if self.title_dirty && now >= self.title_due {
            self.flush_titles();
        }
        if self.session_dirty && now >= self.session_due {
            self.session_dirty = false;
            self.save_session();
        }
        if self.zoom_dirty && now >= self.zoom_due {
            self.zoom_dirty = false;
            let _ = store::save_state(&self.paths, &self.state);
        }
    }

    /// Mark history as changed. The file is written once, shortly after the burst of
    /// page-load events that changed it, instead of on every title change.
    fn mark_history_dirty(&mut self) {
        self.history_dirty = true;
        self.history_due = std::time::Instant::now() + std::time::Duration::from_millis(400);
    }

    /// Mark the session file as changed. It is serialized and written once on the
    /// timer, after the burst of navigation/title events has settled, instead of on
    /// every event. shutdown() still writes it immediately.
    fn mark_session_dirty(&mut self) {
        self.session_dirty = true;
        self.session_due = std::time::Instant::now() + std::time::Duration::from_millis(250);
    }

    // ---------------------------------------------------------------- updates

    /// Check the update feed when Rave starts and again every 6 hours.
    pub fn update_tick(&mut self) {
        if self.update_checking {
            return;
        }
        if let Some(t) = self.last_update_check {
            if t.elapsed().as_secs() < 6 * 3600 {
                return;
            }
        }
        self.spawn_update_check(false);
    }

    fn spawn_update_check(&mut self, manual: bool) {
        let Some(url) = crate::update::feed_url() else {
            self.last_update_check = Some(std::time::Instant::now());
            if manual {
                self.toast("No update feed is set. Set RAVE_UPDATE_URL or UPDATE_FEED_URL to turn on updates.");
            }
            return;
        };
        if self.update_checking {
            return;
        }
        if manual {
            self.toast("Checking for updates…");
        }
        self.update_checking = true;
        self.last_update_check = Some(std::time::Instant::now());
        let proxy = self.proxy.clone();
        let current = APP_VERSION.to_string();
        std::thread::spawn(move || {
            let result = crate::update::check(&url, &current);
            let _ = proxy.send_event(UserEvent::UpdateChecked { result, manual });
        });
    }

    fn on_update_checked(&mut self, result: Result<Option<crate::update::UpdateInfo>, String>, manual: bool) {
        self.update_checking = false;
        match result {
            Ok(Some(info)) => {
                let is_new = self
                    .update_available
                    .as_ref()
                    .map(|u| u.version != info.version)
                    .unwrap_or(true);
                self.update_available = Some(info.clone());
                if is_new || manual {
                    self.push_event(json!({
                        "type": "update-note",
                        "version": info.version,
                        "url": info.url,
                        "notes": info.notes,
                        "current": APP_VERSION
                    }));
                }
                if manual {
                    self.toast(format!("Rave {} is available", info.version));
                }
            }
            Ok(None) => {
                self.update_available = None;
                if manual {
                    self.toast(format!("Rave {APP_VERSION} is up to date"));
                }
            }
            Err(e) => {
                if manual {
                    self.toast(format!("Update check failed  ·  {e}"));
                }
            }
        }
        self.push_state();
    }

    fn restore_offered_tabs(&mut self) {
        let offer = std::mem::take(&mut self.restore_offer);
        if offer.is_empty() {
            return;
        }
        let mut added = 0usize;
        for st in offer {
            if let Some(view) = util::is_internal_url(&st.url) {
                self.open_internal_tab(&view, false, None, false, false);
                added += 1;
            } else if is_web_loadable(&st.url) {
                self.open_web_tab(st.url, false, None, false);
                added += 1;
            }
        }
        if added > 0 {
            self.toast(format!("Restored {added} tab{}", if added == 1 { "" } else { "s" }));
            self.mark_session_dirty();
            self.push_state();
        }
    }

    fn set_overlays(&mut self, rects: Vec<OverlayRect>) {
        if rect_lists_equal(&self.overlay_rects, &rects) {
            return;
        }
        self.overlay_rects = rects;
        self.apply_layout_state();
    }

    // ---------------------------------------------------------------- WebView creation

    fn create_content_webview(
        &mut self,
        tab_id: u64,
        url: &str,
        incognito: bool,
        strip_attempts: Arc<AtomicU32>,
        blocked: Arc<AtomicU32>,
    ) -> Result<(WebView, isize), String> {
        let (w, h) = self.logical_size;
        let chrome_h = self.chrome_height_logical();
        let bounds = content_rect(w, h, chrome_h);
        let downloads_dir = self.paths.downloads.clone();
        let ua = self.user_agent.clone();
        let proxy = self.proxy.clone();

        let ipc_proxy = proxy.clone();
        let nav_proxy = proxy.clone();
        let load_proxy = proxy.clone();
        let title_proxy = proxy.clone();
        let newwin_proxy = proxy.clone();
        let dl_start_proxy = proxy.clone();
        let dl_done_proxy = proxy.clone();
        let strip_enabled = self.shields_strip.clone();
        let allow_media = self.allow_media.clone();
        let parallel_dl = self.parallel_dl.clone();
        let strip_nav = strip_attempts;
        let adblock = self.adblock.clone();
        let adblock_enabled = self.adblock_enabled.clone();
        let adblock_sites = self.adblock_sites.clone();
        let extensions_dir = self.paths.extensions.clone();
        let blocked_counter = blocked.clone();
        let extensions_enabled = self.extensions_enabled;

        let builder = WebViewBuilder::new_with_web_context(&mut self.web_ctx)
            .with_url(url)
            .with_user_agent(&ua)
            .with_additional_browser_args(browser_args())
            .with_browser_accelerator_keys(false)
            .with_browser_extensions_enabled(extensions_enabled)
            .with_extensions_path(extensions_dir)
            .with_clipboard(true)
            .with_devtools(true)
            .with_incognito(incognito)
            .with_bounds(bounds)
            .with_visible(false)
            .with_focused(false)
            .with_web_resource_request_handler(move |uri, method, referer| {
                if !adblock_enabled.load(Ordering::Relaxed) {
                    return true;
                }
                // Per-site switch: leave this site's requests alone when the user turned
                // the ad blocker off for it. No URL parse and no allocation here: this
                // runs for every network request of every page.
                if let Some(r) = referer {
                    if let Ok(sites) = adblock_sites.read() {
                        if !sites.is_empty() {
                            let host = referer_host(r);
                            let off = !host.is_empty()
                                && if host.bytes().any(|b| b.is_ascii_uppercase()) {
                                    sites.contains(&host.to_ascii_lowercase())
                                } else {
                                    sites.contains(host)
                                };
                            if off {
                                return true;
                            }
                        }
                    }
                }
                if adblock.should_block(uri, referer, method) {
                    blocked_counter.fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                true
            })
            .with_initialization_script(inject::content_init_script())
            .with_ipc_handler(move |req: wry::http::Request<String>| {
                let _ = ipc_proxy.send_event(UserEvent::ContentIpc {
                    tab_id,
                    uri: req.uri().to_string(),
                    body: req.body().clone(),
                });
            })
            .with_navigation_handler(move |target: String| -> bool {
                if let Some(view) = util::is_internal_url(&target) {
                    let _ = nav_proxy.send_event(UserEvent::OpenInternalFromWeb { view });
                    return false;
                }
                match Url::parse(&target) {
                    Ok(u) => match u.scheme() {
                        "http" | "https" => {
                            if strip_enabled.load(Ordering::Relaxed) {
                                let cleaned = url_utils::strip_tracking_params(&target);
                                if cleaned != target && strip_nav.load(Ordering::Relaxed) < 2 {
                                    strip_nav.fetch_add(1, Ordering::Relaxed);
                                    let _ = nav_proxy.send_event(UserEvent::StripReload {
                                        tab_id,
                                        url: cleaned,
                                    });
                                    return false;
                                }
                            }
                            true
                        }
                        "about" => target.eq_ignore_ascii_case("about:blank"),
                        "mailto" | "tel" => {
                            let _ = nav_proxy.send_event(UserEvent::ExternalUrl(target.clone()));
                            false
                        }
                        _ => false,
                    },
                    Err(_) => target.is_empty(),
                }
            })
            .with_on_page_load_handler(move |event, page_url| {
                let ev = match event {
                    PageLoadEvent::Started => UserEvent::NavStarted {
                        tab_id,
                        url: page_url,
                    },
                    PageLoadEvent::Finished => UserEvent::NavFinished {
                        tab_id,
                        url: page_url,
                    },
                };
                let _ = load_proxy.send_event(ev);
            })
            .with_document_title_changed_handler(move |title| {
                let _ = title_proxy.send_event(UserEvent::TitleChanged { tab_id, title });
            })
            .with_new_window_req_handler(move |target, _features| {
                let _ = newwin_proxy.send_event(UserEvent::NewWindowUrl {
                    from_tab: tab_id,
                    url: target,
                });
                NewWindowResponse::Deny
            })
            .with_permission_handler(move |kind: PermissionKind| -> PermissionResponse {
                match kind {
                    PermissionKind::ClipboardRead => PermissionResponse::Allow,
                    PermissionKind::AutomaticDownloads => PermissionResponse::Allow,
                    PermissionKind::Microphone | PermissionKind::Camera => {
                        if allow_media.load(Ordering::Relaxed) {
                            PermissionResponse::Allow
                        } else {
                            PermissionResponse::Deny
                        }
                    }
                    _ => PermissionResponse::Deny,
                }
            })
            .with_download_started_handler(move |dl_url, path| {
                let suggested = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                let name = if suggested.trim().is_empty() {
                    guess_download_name(&dl_url)
                } else {
                    suggested
                };
                let (final_name, final_path) = unique_download_path(&downloads_dir, &name);
                let is_http_url = dl_url.starts_with("http://") || dl_url.starts_with("https://");
                if !is_http_url || !parallel_dl.load(Ordering::Relaxed) {
                    // blob:, data: and similar links stay with WebView2. HTTP(S) links
                    // also stay with WebView2 when the parallel downloads flag is off.
                    *path = final_path.clone();
                    let _ = dl_start_proxy.send_event(UserEvent::DownloadStarted {
                        url: dl_url,
                        filename: final_name,
                        path: final_path.to_string_lossy().to_string(),
                    });
                    return true;
                }
                // Cancel WebView2's single-stream download and start Rave's
                // parallel downloader (up to 32 Range connections).
                let _ = dl_start_proxy.send_event(UserEvent::DownloadStarted {
                    url: dl_url,
                    filename: final_name,
                    path: final_path.to_string_lossy().to_string(),
                });
                false
            })
            .with_download_completed_handler(move |dl_url, path, success| {
                let _ = dl_done_proxy.send_event(UserEvent::DownloadDone {
                    url: dl_url,
                    path: path.map(|p| p.to_string_lossy().to_string()),
                    success,
                });
            });

        let win_hwnd = self.win_hwnd;
        let before = platform::child_hwnds(win_hwnd);
        let webview = builder
            .build_as_child(&self.window)
            .map_err(|e| format!("{e}"))?;
        let hwnd = platform::new_child_hwnd(win_hwnd, &before).unwrap_or(0);
        Ok((webview, hwnd))
    }

    fn ensure_webview(&mut self, idx: usize) -> Result<(), String> {
        let Some(tab) = self.tabs.get(idx) else {
            return Ok(());
        };
        if tab.webview.is_some() || tab.mode != TabMode::Web {
            return Ok(());
        }
        let tab_id = tab.id;
        let url = tab
            .pending_url
            .clone()
            .unwrap_or_else(|| tab.url.clone());
        let incognito = tab.incognito;
        let attempts = tab.strip_attempts.clone();
        let blocked = tab.blocked.clone();
        // Background prefetch handoff: if a hidden WebView for this exact URL is
        // already loaded/parsing, adopt it instead of building a fresh one.
        if !incognito {
            if let Some((wv, hwnd)) = self.take_prefetch(&url) {
                let _ = wv.set_memory_usage_level(MemoryUsageLevel::Normal);
                let zoom = self.tabs[idx].zoom;
                let _ = wv.zoom(zoom);
                if let Some(t) = self.tabs.get_mut(idx) {
                    t.webview = Some(wv);
                    t.webview_hwnd = hwnd;
                    t.pending_url = None;
                    t.loading = true;
                    t.sleeping = false;
                }
                return Ok(());
            }
        }
        let (webview, hwnd) = self.create_content_webview(tab_id, &url, incognito, attempts, blocked)?;
        // Start hidden WebViews at the low memory target; the active tab is raised to Normal in layout.
        let _ = webview.set_memory_usage_level(MemoryUsageLevel::Low);
        let zoom = self.tabs[idx].zoom;
        let _ = webview.zoom(zoom);
        if let Some(tab) = self.tabs.get_mut(idx) {
            tab.webview = Some(webview);
            tab.webview_hwnd = hwnd;
            tab.pending_url = None;
            tab.loading = true;
            tab.sleeping = false;
        }
        Ok(())
    }

    /// Start prefetching `url` in a hidden, low-memory WebView unless it was done
    /// moments ago or the page is already on screen in the active tab.
    fn start_prefetch(&mut self, url: &str) {
        if !is_web_loadable(url) || url.eq_ignore_ascii_case("about:blank") {
            return;
        }
        if self.prefetch_last_start.elapsed() < std::time::Duration::from_secs(2) {
            return;
        }
        let url = url.to_string();
        if let Some(pf) = &self.prefetch {
            if pf.url == url {
                return;
            }
        }
        if let Some(tab) = self.tabs.get(self.active) {
            if tab.webview.is_some() && tab.url == url {
                return;
            }
        }
        self.prefetch_last_start = std::time::Instant::now();
        // Drop any older candidate first so at most one hidden WebView exists.
        self.prefetch = None;
        let attempts = Arc::new(AtomicU32::new(0));
        let blocked = Arc::new(AtomicU32::new(0));
        match self.create_content_webview(PREFETCH_TAB_ID, &url, false, attempts, blocked) {
            Ok((wv, hwnd)) => {
                let _ = wv.set_memory_usage_level(MemoryUsageLevel::Low);
                self.prefetch = Some(Prefetch {
                    url,
                    webview: wv,
                    hwnd,
                });
            }
            Err(_) => {}
        }
    }

    /// If the hidden prefetch WebView matches `url`, take it out and return it
    /// (plus its child hwnd) for direct use by the tab.
    fn take_prefetch(&mut self, url: &str) -> Option<(WebView, isize)> {
        let pf = self.prefetch.take()?;
        let stripped = if self.strip_on() {
            url_utils::strip_tracking_params(url)
        } else {
            url.to_string()
        };
        let target = if self.strip_on() {
            url_utils::strip_tracking_params(&pf.url)
        } else {
            pf.url
        };
        if target == stripped || target.trim_end_matches('/') == stripped.trim_end_matches('/') {
            Some((pf.webview, pf.hwnd))
        } else {
            None
        }
    }

    // ---------------------------------------------------------------- tabs

    fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// Mark the active tab as most-recently-used and drop ids of tabs that no
    /// longer exist. Cheap (tab counts are small) and idempotent.
    fn touch_mru(&mut self) {
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        self.mru.retain(|id| self.tabs.iter().any(|t| t.id == *id));
        if let Some(id) = active_id {
            if self.mru.first() != Some(&id) {
                self.mru.retain(|t| *t != id);
                self.mru.insert(0, id);
            }
        }
    }

    /// Next/previous tab index in most-recently-used order (Chrome/Edge style
    /// Ctrl+Tab cycling). Falls back to visual order when the MRU list is empty
    /// or stale.
    fn cycle_mru(&self, forward: bool) -> Option<usize> {
        let active_id = self.tabs.get(self.active).map(|t| t.id)?;
        let n = self.mru.len();
        for slot in 0..n {
            let id = if forward { self.mru[slot] } else { self.mru[n - 1 - slot] };
            if id != active_id {
                if let Some(idx) = self.tab_index(id) {
                    return Some(idx);
                }
            }
        }
        if self.tabs.len() < 2 {
            return None;
        }
        let delta = if forward { 1 } else { self.tabs.len() - 1 };
        Some((self.active + delta) % self.tabs.len())
    }

    /// Put a tab to sleep immediately: drop its WebView, remember the URL so a
    /// later visit reloads it, and mark the tab state for the UI.
    fn force_sleep_tab(&mut self, idx: usize) {
        let tab = &mut self.tabs[idx];
        if tab.sleeping || tab.webview.is_none() {
            return;
        }
        if let Some(wv) = tab.webview.take() {
            let _ = wv.set_visible(false);
            drop(wv);
        }
        tab.webview_hwnd = 0;
        tab.webview_visible = false;
        tab.pending_url = Some(tab.url.clone());
        tab.loading = false;
        tab.can_back = false;
        tab.can_forward = false;
        tab.sleeping = true;
    }

    fn after_activate(&mut self, focus_content: bool, focus_omnibox: bool) {
        self.overlay_rects.clear();
        // A newly shown tab is never in immersive video mode yet; clear any
        // stale flag so the chrome always comes back with the tab switch.
        self.video_fs = false;
        if self.tabs.is_empty() {
            return;
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        let idx = self.active;
        if matches!(self.tabs[idx].mode, TabMode::Web) {
            if let Err(e) = self.ensure_webview(idx) {
                self.toast(format!("Rave could not open this page: {e}"));
                self.to_internal_fallback(idx);
            }
        }
        if let Some(tab) = self.tabs.get_mut(idx) {
            tab.last_active = std::time::Instant::now();
            tab.sleeping = false;
        }
        self.touch_mru();
        self.apply_layout_state();
        let has_view = self.tabs.get(idx).map(|t| t.webview.is_some()).unwrap_or(false);
        if has_view && focus_content {
            if let Some(wv) = self.tabs[idx].webview.as_ref() {
                let _ = wv.focus();
            }
        } else {
            let _ = self.chrome.focus();
        }
        self.mark_session_dirty();
        self.push_state();
        if focus_omnibox {
            self.push_event(json!({"type": "focus-omnibox"}));
        }
    }

    fn to_internal_fallback(&mut self, idx: usize) {
        if let Some(tab) = self.tabs.get_mut(idx) {
            if let Some(wv) = tab.webview.take() {
                let _ = wv.set_visible(false);
                drop(wv);
            }
            tab.webview_hwnd = 0;
            tab.webview_visible = false;
            tab.pending_url = None;
            tab.mode = TabMode::Internal("newtab".to_string());
            tab.url = util::internal_url("newtab");
            tab.title = util::internal_title("newtab").to_string();
            tab.loading = false;
            tab.can_back = false;
            tab.can_forward = false;
        }
    }

    fn open_internal_tab(
        &mut self,
        view: &str,
        incognito: bool,
        at: Option<usize>,
        activate: bool,
        focus_omnibox: bool,
    ) -> usize {
        let id = self.alloc_tab_id();
        let tab = Tab::internal(id, view, incognito);
        let at = at.unwrap_or(self.tabs.len()).min(self.tabs.len());
        self.tabs.insert(at, tab);
        if activate {
            self.active = at;
            self.after_activate(false, focus_omnibox);
        } else {
            if at <= self.active {
                self.active += 1;
            }
            self.mark_session_dirty();
            self.push_state();
        }
        at
    }

    fn open_web_tab(
        &mut self,
        url: String,
        incognito: bool,
        at: Option<usize>,
        activate: bool,
    ) -> usize {
        let url = if self.strip_on() {
            url_utils::strip_tracking_params(&url)
        } else {
            url
        };
        let id = self.alloc_tab_id();
        // Remembered per-site zoom: a site the user once zoomed opens at that level.
        let zoom = self.remembered_zoom(&url);
        let tab = self.make_web_tab(id, url, incognito, None, zoom);
        let at = at.unwrap_or(self.active + 1).min(self.tabs.len());
        self.tabs.insert(at, tab);
        if activate {
            self.active = at;
            self.after_activate(true, false);
        } else {
            if at <= self.active {
                self.active += 1;
            }
            self.mark_session_dirty();
            self.push_state();
        }
        at
    }

    fn activate_tab_id(&mut self, id: u64) {
        let Some(idx) = self.tab_index(id) else {
            return;
        };
        if idx == self.active {
            return;
        }
        if let Some(old) = self.tabs.get_mut(self.active) {
            old.last_active = std::time::Instant::now();
        }
        self.active = idx;
        self.after_activate(true, false);
    }

    fn activate_tab_at(&mut self, idx: usize) {
        if idx >= self.tabs.len() || idx == self.active {
            return;
        }
        if let Some(old) = self.tabs.get_mut(self.active) {
            old.last_active = std::time::Instant::now();
        }
        self.active = idx;
        self.after_activate(true, false);
    }

    fn new_tab(&mut self, incognito: bool, focus_omnibox: bool) {
        let at = (self.active + 1).min(self.tabs.len());
        self.open_internal_tab("newtab", incognito, Some(at), true, focus_omnibox);
    }

    fn close_tab(&mut self, id: u64, force: bool) {
        let Some(idx) = self.tab_index(id) else {
            return;
        };
        // Optional two-step confirmation for web tabs (confirm_close flag): the first
        // press arms this tab, the second press within 5 s closes it. Bulk actions
        // (close others / to the right) always pass force = true.
        if self.state.settings.flags.confirm_close && !force {
            let confirmable = matches!(self.tabs[idx].mode, TabMode::Web) && !self.tabs[idx].url.is_empty();
            if confirmable {
                let armed = matches!(self.close_arm, Some((a, at))
                    if a == id && at.elapsed() < std::time::Duration::from_secs(5));
                if !armed {
                    self.close_arm = Some((id, std::time::Instant::now()));
                    let title = self.tabs[idx].title.clone();
                    let shown = if title.trim().is_empty() {
                        self.tabs[idx].url.clone()
                    } else {
                        title
                    };
                    self.toast(format!("Press Close again to close “{shown}”"));
                    return;
                }
                self.close_arm = None;
            }
        }
        if self.tabs.len() == 1 {
            // Never leave the window without a tab: replace the last one with a clean New Tab.
            let incognito = self.tabs[0].incognito;
            let nid = self.alloc_tab_id();
            let old = std::mem::replace(&mut self.tabs[0], Tab::internal(nid, "newtab", incognito));
            drop(old);
            self.active = 0;
            self.after_activate(false, true);
            return;
        }
        let was_active = idx == self.active;
        let tab = self.tabs.remove(idx);
        if matches!(tab.mode, TabMode::Web) && is_http(&tab.url) {
            self.state.closed_tabs.push(ClosedTab {
                url: tab.url.clone(),
                title: tab.title.clone(),
                closed_at: util::now_unix(),
                pos: Some(idx),
            });
            let len = self.state.closed_tabs.len();
            if len > 25 {
                self.state.closed_tabs.drain(0..len - 25);
            }
            let _ = store::save_state(&self.paths, &self.state);
        }
        if let Some(wv) = &tab.webview {
            let _ = wv.set_visible(false);
        }
        drop(tab);
        if self.tabs.is_empty() {
            let id = self.alloc_tab_id();
            self.tabs.push(Tab::internal(id, "newtab", false));
            self.active = 0;
            self.after_activate(false, true);
        } else if was_active {
            self.active = idx.min(self.tabs.len() - 1);
            self.after_activate(true, false);
        } else {
            if idx < self.active {
                self.active -= 1;
            }
            self.mark_session_dirty();
            self.push_state();
        }
    }

    fn reopen_closed_tab(&mut self) {
        let Some(closed) = self.state.closed_tabs.pop() else {
            self.toast("No recently closed tabs");
            return;
        };
        let _ = store::save_state(&self.paths, &self.state);
        if is_web_loadable(&closed.url) {
            // Reopen at the position the tab used to occupy when that still makes
            // sense; otherwise fall back to right next to the current tab.
            let at = closed.pos.map(|p| p.min(self.tabs.len())).unwrap_or(self.active + 1);
            self.open_web_tab(closed.url, false, Some(at), true);
        }
    }

    fn duplicate_tab(&mut self, id: u64) {
        let Some(idx) = self.tab_index(id) else {
            return;
        };
        let mode = self.tabs[idx].mode.clone();
        let incognito = self.tabs[idx].incognito;
        let url = self.tabs[idx].url.clone();
        let at = idx + 1;
        match mode {
            TabMode::Internal(view) => {
                let tab = Tab::internal(self.alloc_tab_id(), &view, incognito);
                self.tabs.insert(at, tab);
                self.active = at;
                self.after_activate(false, false);
            }
            TabMode::Web => {
                self.open_web_tab(url, incognito, Some(at), true);
            }
        }
    }

    fn close_other_tabs(&mut self, id: u64) {
        let Some(keep_idx) = self.tab_index(id) else {
            return;
        };
        let keep = self.tabs.remove(keep_idx);
        for tab in self.tabs.drain(..) {
            if let Some(wv) = &tab.webview {
                let _ = wv.set_visible(false);
            }
            drop(tab);
        }
        self.tabs.push(keep);
        self.active = 0;
        self.after_activate(true, false);
    }

    // ---------------------------------------------------------------- navigation

    fn navigate_internal(&mut self, view: &str) {
        let Some(view) = util::is_internal_url(&util::internal_url(view)) else {
            return;
        };
        match self.tabs.get(self.active).map(|t| t.mode.clone()) {
            Some(TabMode::Internal(_)) => {
                {
                    let tab = &mut self.tabs[self.active];
                    tab.mode = TabMode::Internal(view.clone());
                    tab.url = util::internal_url(&view);
                    tab.title = util::internal_title(&view).to_string();
                    tab.loading = false;
                    tab.can_back = false;
                    tab.can_forward = false;
                }
                self.overlay_rects.clear();
                self.apply_layout_state();
                let _ = self.chrome.focus();
                self.mark_session_dirty();
                self.push_state();
            }
            Some(TabMode::Web) => {
                let at = (self.active + 1).min(self.tabs.len());
                // Internal pages opened from web content are ordinary (non-incognito) tabs.
                self.open_internal_tab(&view, false, Some(at), true, false);
            }
            None => {}
        }
    }

    fn navigate_input(&mut self, text: &str) {
        let engine = crate::model::resolve_engine(
            &self.state.settings.search_engine,
            &self.state.settings.custom_engines,
        );
        let strip = self.strip_on();
        match url_utils::resolve_input(text, &engine, strip) {
            Some(ResolvedInput::Internal(view)) => self.navigate_internal(&view),
            Some(ResolvedInput::Url(url)) => {
                // Typing in the address bar: warm this URL in a hidden WebView so
                // pressing Enter later can hand it straight to the tab.
                self.start_prefetch(&url);
                self.navigate_url(url);
            }
            None => {}
        }
    }

    fn navigate_go(&mut self, raw: &str) {
        let raw = raw.trim();
        if raw.is_empty() {
            return;
        }
        if let Some(view) = util::is_internal_url(raw) {
            self.navigate_internal(&view);
            return;
        }
        if is_web_loadable(raw) {
            self.navigate_url(raw.to_string());
        } else {
            self.navigate_input(raw);
        }
    }

    fn navigate_url(&mut self, url: String) {
        let url = if self.strip_on() {
            url_utils::strip_tracking_params(&url)
        } else {
            url
        };
        if !is_web_loadable(&url) {
            self.navigate_input(&url);
            return;
        }
        let remembered = self.remembered_zoom(&url);
        let idx = self.active;
        let Some(tab_mode) = self.tabs.get(idx).map(|t| t.mode.clone()) else {
            return;
        };
        match tab_mode {
            TabMode::Internal(_) => {
                {
                    let tab = &mut self.tabs[idx];
                    tab.mode = TabMode::Web;
                    tab.url = url.clone();
                    tab.title = title_for_url(&url);
                    tab.loading = true;
                    tab.can_back = false;
                    tab.can_forward = false;
                    tab.pending_url = Some(url.clone());
                    tab.webview = None;
                    tab.webview_hwnd = 0;
                    tab.webview_visible = false;
                    tab.strip_attempts = Arc::new(AtomicU32::new(0));
                    tab.zoom = remembered;
                }
                self.overlay_rects.clear();
                if let Err(e) = self.ensure_webview(idx) {
                    self.toast(format!("Rave could not open this page: {e}"));
                    self.to_internal_fallback(idx);
                } else if remembered != 1.0 {
                    if let Some(wv) = self.tabs[idx].webview.as_ref() {
                        let _ = wv.zoom(remembered);
                    }
                }
                self.apply_layout_state();
                if let Some(wv) = self.tabs[idx].webview.as_ref() {
                    let _ = wv.focus();
                } else {
                    let _ = self.chrome.focus();
                }
                self.mark_session_dirty();
                self.push_state();
            }
            TabMode::Web => {
                let zoom_changed = remembered != 1.0 && self.tabs[idx].zoom != remembered;
                {
                    let tab = &mut self.tabs[idx];
                    tab.url = url.clone();
                    tab.title = title_for_url(&url);
                    tab.loading = true;
                    if zoom_changed {
                        tab.zoom = remembered;
                    }
                    if tab.webview.is_none() {
                        tab.pending_url = Some(url.clone());
                    }
                }
                if zoom_changed {
                    self.mark_session_dirty();
                }
                let mut load_err: Option<String> = None;
                if let Some(wv) = self.tabs[idx].webview.as_ref() {
                    if let Err(e) = wv.load_url(&url) {
                        load_err = Some(e.to_string());
                    }
                    if remembered != 1.0 {
                        let _ = wv.zoom(remembered);
                    }
                }
                if let Some(e) = load_err {
                    self.toast(format!("Could not load that address: {e}"));
                }
                if self.tabs[idx].webview.is_none() {
                    if let Err(e) = self.ensure_webview(idx) {
                        self.toast(format!("Rave could not open this page: {e}"));
                        self.to_internal_fallback(idx);
                    } else if remembered != 1.0 {
                        if let Some(wv) = self.tabs[idx].webview.as_ref() {
                            let _ = wv.zoom(remembered);
                        }
                    }
                }
                self.overlay_rects.clear();
                self.apply_layout_state();
                if let Some(wv) = self.tabs[idx].webview.as_ref() {
                    let _ = wv.focus();
                }
                self.mark_session_dirty();
                self.push_state();
            }
        }
    }

    /// Zoom level the user last set for this URL's site, or 1.0 when unknown or when
    /// the remember-zoom flag is off.
    fn remembered_zoom(&self, url: &str) -> f64 {
        if !self.state.settings.flags.remember_zoom {
            return 1.0;
        }
        let host = url_utils::host_of(url);
        if host.is_empty() {
            return 1.0;
        }
        match self.state.settings.zoom_sites.get(&host) {
            Some(z) if z.is_finite() && *z > 0.0 => z.clamp(0.25, 5.0),
            _ => 1.0,
        }
    }

    fn active_webview(&self) -> Option<&WebView> {
        self.tabs
            .get(self.active)
            .and_then(|t| if matches!(t.mode, TabMode::Web) { t.webview.as_ref() } else { None })
    }

    fn nav_back(&mut self) {
        if let Some(wv) = self.active_webview() {
            let _ = wv.go_back();
        }
    }

    fn nav_forward(&mut self) {
        if let Some(wv) = self.active_webview() {
            let _ = wv.go_forward();
        }
    }

    fn nav_reload(&mut self) {
        if let Some(wv) = self.active_webview() {
            let _ = wv.reload();
            return;
        }
        if let Some(tab) = self.tabs.get(self.active) {
            if matches!(tab.mode, TabMode::Internal(_)) {
                self.push_event(json!({"type": "reload-view"}));
                self.push_state();
            }
        }
    }

    // ---------------------------------------------------------------- content events

    fn on_nav_started(&mut self, tab_id: u64, url: String) {
        let Some(idx) = self.tab_index(tab_id) else {
            return;
        };
        if url.is_empty() || url.starts_with("data:") || url.starts_with("about:blank?") {
            return;
        }
        self.bench_log(&format!("nav_started_ms={} {url}", util::ms_since_start()));
        let changed;
        {
            let tab = &mut self.tabs[idx];
            changed = tab.url != url;
            if changed {
                tab.url = url.clone();
                tab.title = title_for_url(&url);
            }
            tab.loading = true;
            tab.can_forward = false;
            tab.blocked.store(0, Ordering::Relaxed);
        }
        let _ = changed;
        self.mark_session_dirty();
        self.push_state();
    }

    fn on_nav_finished(&mut self, tab_id: u64, url: String) {
        let Some(idx) = self.tab_index(tab_id) else {
            return;
        };
        let now = util::now_unix();
        let mut url_changed = false;
        let mut history_url: Option<String> = None;
        let mut history_title = String::new();
        let cosmetic_host = url_utils::host_of(&self.tabs[idx].url);
        let allow_cosmetic = self.state.settings.shields_enabled
            && self.state.settings.adblock_enabled
            && !self.adblock_sites.read().map(|s| s.contains(&cosmetic_host)).unwrap_or(false);
        {
            let tab = &mut self.tabs[idx];
            if !url.is_empty() && !url.starts_with("data:") && tab.url != url {
                tab.url = url.clone();
                tab.title = title_for_url(&url);
                url_changed = true;
            }
            tab.loading = false;
            tab.strip_attempts.store(0, Ordering::Relaxed);
            if let Some(wv) = &tab.webview {
                tab.can_back = wv.can_go_back().unwrap_or(false);
                tab.can_forward = wv.can_go_forward().unwrap_or(false);
            }
            if !tab.incognito && is_http(&tab.url) {
                history_url = Some(tab.url.clone());
                history_title = tab.title.clone();
            }
        }
        // Build the cosmetic ad-block script on a worker thread so the window stays
        // responsive while the rules are matched.
        if allow_cosmetic && self.tabs[idx].webview.is_some() {
            let page_url = self.tabs[idx].url.clone();
            let adblock = self.adblock.clone();
            let proxy = self.proxy.clone();
            std::thread::spawn(move || {
                let script = adblock.cosmetic_script(&page_url);
                if script.is_some() {
                    let _ = proxy.send_event(UserEvent::CosmeticReady { tab_id, url: page_url, script });
                }
            });
        }
        if let Some(hurl) = history_url {
            self.record_history_visit(&hurl, &history_title, now);
            self.mark_history_dirty();
        }
        let _ = url_changed;
        self.bench_log(&format!(
            "nav_finished_ms={} {}",
            util::ms_since_start(),
            self.tabs[idx].url
        ));
        self.mark_session_dirty();
        self.push_state();
    }

    fn on_title_changed(&mut self, tab_id: u64, title: String) {
        if self.tab_index(tab_id).is_none() {
            return;
        }
        // Pages fire several document.title events while loading ("Loading…", the host,
        // the real title). Buffer them and coalesce into one history/session/UI update on
        // the timer instead of linearly scanning history and re-serializing the session
        // file on every event.
        if let Some(pos) = self.pending_titles.iter().position(|(id, _)| *id == tab_id) {
            self.pending_titles[pos].1 = title;
        } else {
            self.pending_titles.push((tab_id, title));
        }
        self.title_dirty = true;
        self.title_due = std::time::Instant::now() + std::time::Duration::from_millis(150);
    }

    /// Apply all buffered title events in one pass (called from on_timer).
    fn flush_titles(&mut self) {
        self.title_dirty = false;
        let pending = std::mem::take(&mut self.pending_titles);
        let mut ui_changed = false;
        for (tab_id, title) in pending {
            let Some(idx) = self.tab_index(tab_id) else {
                continue;
            };
            let (url, is_web, incognito) = {
                let tab = &self.tabs[idx];
                (tab.url.clone(), matches!(tab.mode, TabMode::Web), tab.incognito)
            };
            let clean = title.trim().to_string();
            let placeholder = title_for_url(&url);
            let new_title = if clean.is_empty() { placeholder.clone() } else { clean };
            if self.tabs[idx].title == new_title {
                continue;
            }
            self.tabs[idx].title = new_title.clone();
            if is_web && !incognito && is_http(&url) && new_title != placeholder {
                self.ensure_history_indexed();
                let mut touched = false;
                if let Some(hi) = self.history.iter().position(|e| e.url == url) {
                    if self.history[hi].title != new_title && !new_title.trim().is_empty() {
                        self.history[hi].title = new_title.clone();
                        // Update only this entry's search index instead of re-indexing the whole history.
                        self.history_lower[hi].0 = new_title.to_lowercase();
                        touched = true;
                    }
                }
                if touched {
                    for site in self.top_sites.iter_mut() {
                        if site.url == url {
                            site.title = new_title.clone();
                            site.letter = util::letter_for(&new_title, &url);
                        }
                    }
                    self.mark_history_dirty();
                }
            }
            ui_changed = true;
        }
        if ui_changed {
            self.mark_session_dirty();
            self.push_state();
        }
    }

    fn on_new_window_url(&mut self, from_tab: u64, raw: String) {
        let opener = self.tab_index(from_tab);
        let opener_incognito = opener.map(|i| self.tabs[i].incognito).unwrap_or(false);
        let at = opener.map(|i| i + 1).unwrap_or(self.tabs.len());
        if let Some(view) = util::is_internal_url(&raw) {
            let inc = opener_incognito && view == "newtab";
            self.open_internal_tab(&view, inc, Some(at), true, false);
            return;
        }
        if let Ok(u) = Url::parse(&raw) {
            match u.scheme() {
                "http" | "https" | "about" => {
                    if raw.eq_ignore_ascii_case("about:blank") || u.scheme() != "about" {
                        self.open_web_tab(raw, opener_incognito, Some(at), true);
                    }
                }
                "mailto" | "tel" => {
                    platform::open_url_external(&raw);
                }
                _ => {}
            }
        }
    }

    fn on_strip_reload(&mut self, tab_id: u64, url: String) {
        let Some(idx) = self.tab_index(tab_id) else {
            return;
        };
        if let Some(wv) = self.tabs[idx].webview.as_ref() {
            let _ = wv.load_url(&url);
            let tab = &mut self.tabs[idx];
            tab.url = url;
            tab.loading = true;
            tab.title = title_for_url(&tab.url);
            self.mark_session_dirty();
            self.push_state();
        }
    }

    fn on_download_started(&mut self, url: String, filename: String, path: String) {
        let id = self.state.next_download_id.max(1000) + 1;
        self.state.next_download_id = id;
        self.state.downloads.push(DownloadEntry {
            id,
            url: url.clone(),
            filename,
            path: path.clone(),
            status: "in_progress".to_string(),
            started_at: util::now_unix(),
        });
        // Keep the persisted download list bounded.
        let len = self.state.downloads.len();
        if len > 200 {
            // Drop oldest finished entries first.
            let mut to_drop = len - 200;
            let mut i = 0;
            while i < self.state.downloads.len() && to_drop > 0 {
                if self.state.downloads[i].status != "in_progress" {
                    self.state.downloads.remove(i);
                    to_drop -= 1;
                } else {
                    i += 1;
                }
            }
        }
        let _ = store::save_state(&self.paths, &self.state);
        self.push_state();
        // HTTP(S) downloads run in parallel on a worker thread; blob:/data: links
        // are still handled by WebView2 and reach DownloadDone from its handler.
        if (url.starts_with("http://") || url.starts_with("https://"))
            && self.state.settings.flags.parallel_downloads
        {
            let url2 = url.clone();
            let dest = PathBuf::from(&path);
            let proxy = self.proxy.clone();
            let parts = self.state.settings.flags.download_parts.clamp(1, 32) as usize;
            std::thread::spawn(move || {
                let ok = platform::download_parallel(&url2, &dest, parts).is_ok();
                let _ = proxy.send_event(UserEvent::ParallelDone {
                    url: url2,
                    path: if ok { Some(dest.to_string_lossy().to_string()) } else { None },
                    success: ok,
                });
            });
        }
    }

    fn on_download_done(&mut self, url: String, path: Option<String>, success: bool) {
        // WebView2 reports its cancelled single-stream job as a failure right after
        // the parallel download starts; ignore that report for HTTP(S) links.
        if !success && path.is_none() && (url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        self.finish_download(url, path, success);
    }

    fn finish_download(&mut self, url: String, path: Option<String>, success: bool) {
        let pos = self
            .state
            .downloads
            .iter()
            .rposition(|d| d.url == url && d.status == "in_progress")
            .or_else(|| self.state.downloads.iter().rposition(|d| d.url == url));
        let Some(i) = pos else {
            return;
        };
        let mut display = self.state.downloads[i].filename.clone();
        {
            let entry = &mut self.state.downloads[i];
            entry.status = if success { "completed".to_string() } else { "failed".to_string() };
            if let Some(p) = &path {
                entry.path = p.clone();
                if let Some(name) = Path::new(p).file_name().and_then(|n| n.to_str()) {
                    entry.filename = name.to_string();
                }
            }
            display = entry.filename.clone();
        }
        let _ = store::save_state(&self.paths, &self.state);
        if success {
            self.toast(format!("Downloaded  ·  {display}"));
        } else {
            self.toast(format!("Download failed  ·  {display}"));
        }
        self.push_state();
    }

    // ---------------------------------------------------------------- history, bookmarks, suggestions

    fn reindex_history(&mut self) {
        self.history_lower = self
            .history
            .iter()
            .map(|e| (e.title.to_lowercase(), e.url.to_lowercase()))
            .collect();
        self.history_indexed = true;
        self.rebuild_top_sites();
    }

    /// Build the search index if nothing has consumed it yet. Called from the few
    /// places that index the history directly (omnibox suggestions, history search,
    /// page loads, title updates).
    fn ensure_history_indexed(&mut self) {
        if !self.history_indexed {
            self.reindex_history();
        }
    }

    fn sort_and_index_history(&mut self) {
        self.history.sort_by(|a, b| b.last_visit.cmp(&a.last_visit));
        self.reindex_history();
    }

    fn rebuild_top_sites(&mut self) {
        // host -> (total visits, best entry index, best visit count)
        let mut groups: HashMap<String, (i64, usize, i64)> = HashMap::new();
        for (i, e) in self.history.iter().enumerate() {
            if !is_http(&e.url) {
                continue;
            }
            let host = url_utils::host_of(&e.url);
            if host.is_empty() {
                continue;
            }
            let entry = groups.entry(host).or_insert((0, i, -1));
            entry.0 += e.visit_count.max(1);
            if e.visit_count > entry.2 || (e.visit_count == entry.2 && e.last_visit > self.history[entry.1].last_visit) {
                entry.1 = i;
                entry.2 = e.visit_count;
            }
        }
        let mut items: Vec<(String, String, i64, i64)> = groups
            .into_iter()
            .map(|(host, (total, idx, _))| {
                let e = &self.history[idx];
                (host, e.url.clone(), e.last_visit, total)
            })
            .collect();
        items.sort_by(|a, b| b.3.cmp(&a.3).then(b.2.cmp(&a.2)));
        self.top_sites = items
            .into_iter()
            .take(8)
            .map(|(host, url, _, total)| {
                let (title, _) = self
                    .history
                    .iter()
                    .find(|e| e.url == url)
                    .map(|e| (e.title.clone(), e.last_visit))
                    .unwrap_or((host.clone(), 0));
                TopSiteUi {
                    letter: util::letter_for(&title, &url),
                    hue: util::hue_for(&host),
                    title,
                    url,
                    host,
                    visit_count: total,
                }
            })
            .collect();
    }

    fn record_history_visit(&mut self, url: &str, title: &str, now: i64) {
        self.ensure_history_indexed();
        let placeholder = title_placeholder_or(url);
        if let Some(i) = self.history.iter().position(|e| e.url == url) {
            {
                let entry = &mut self.history[i];
                entry.visit_count = entry.visit_count.saturating_add(1);
                entry.last_visit = now;
                if !title.trim().is_empty() && title != placeholder {
                    entry.title = title.to_string();
                }
            }
            self.history_lower[i] = (self.history[i].title.to_lowercase(), self.history_lower[i].1.clone());
            // History stays sorted newest first: move the visited entry to the front
            // instead of sorting and re-indexing the whole list on every page load.
            if i > 0 {
                let entry = self.history.remove(i);
                self.history.insert(0, entry);
                let lower = self.history_lower.remove(i);
                self.history_lower.insert(0, lower);
            }
        } else {
            let t = if title.trim().is_empty() || title == placeholder {
                placeholder
            } else {
                title.to_string()
            };
            self.history_lower.insert(0, (t.to_lowercase(), url.to_lowercase()));
            self.history.insert(
                0,
                HistoryEntry {
                    url: url.to_string(),
                    title: t,
                    visit_count: 1,
                    last_visit: now,
                    source: "rave".to_string(),
                },
            );
        }
        // Cap the in-memory history so long browsing sessions don't grow the
        // process heap or the history.json write size without bound. History is
        // sorted newest-first, so dropping the tail drops the oldest entries.
        if self.history.len() > MAX_HISTORY {
            self.history.truncate(MAX_HISTORY);
            self.history_lower.truncate(MAX_HISTORY);
        }
        // Defer the O(history) top-sites rebuild to a timer instead of paying it on
        // every navigation, and drop the stale suggestion cache with it.
        self.top_sites_dirty = true;
        self.top_sites_due = std::time::Instant::now() + std::time::Duration::from_millis(600);
        self.suggest_cache_in.clear();
    }

    fn handle_history_query(&mut self, q: &str, offset: usize, limit: usize, seq: u64) {
        self.ensure_history_indexed();
        let tokens: Vec<String> = q
            .to_lowercase()
            .split_whitespace()
            .map(|s| s.to_string())
            .collect();
        let matched: Vec<usize> = (0..self.history.len())
            .filter(|&i| {
                if tokens.is_empty() {
                    return true;
                }
                let (tl, ul) = &self.history_lower[i];
                tokens
                    .iter()
                    .all(|t| tl.contains(t.as_str()) || ul.contains(t.as_str()))
            })
            .collect();
        let total = matched.len();
        let limit = limit.clamp(1, 200);
        let items: Vec<HistoryItem> = matched
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|i| {
                let e = &self.history[i];
                HistoryItem {
                    url: e.url.clone(),
                    title: e.title.clone(),
                    host: util::host_label(&e.url),
                    last_visit: e.last_visit,
                    visit_count: e.visit_count,
                    source: e.source.clone(),
                    letter: util::letter_for(&e.title, &e.url),
                    hue: util::hue_for(&e.url),
                }
            })
            .collect();
        self.push_event(json!({
            "type": "history:result",
            "seq": seq,
            "q": q,
            "offset": offset,
            "total": total,
            "items": items,
        }));
    }

    fn handle_history_delete(&mut self, url: &str) {
        let before = self.history.len();
        self.history.retain(|e| e.url != url);
        if self.history.len() != before {
            self.reindex_history();
            self.suggest_cache_in.clear();
            let _ = store::save_history(&self.paths, &self.history);
            self.push_state();
            self.toast("History entry removed");
        }
    }

    fn handle_history_clear(&mut self, scope: &str) {
        let now = util::now_unix();
        match scope {
            "all" => self.history.clear(),
            "hour" => self.history.retain(|e| e.last_visit < now - 3600),
            "day" => self.history.retain(|e| e.last_visit < now - 86_400),
            "week" => self.history.retain(|e| e.last_visit < now - 7 * 86_400),
            _ => {}
        }
        self.reindex_history();
        self.suggest_cache_in.clear();
        let _ = store::save_history(&self.paths, &self.history);
        self.push_event(json!({"type": "history:cleared"}));
        self.toast("Browsing history cleared");
        self.push_state();
    }

    fn build_suggestions(&self, raw: &str) -> Vec<Suggestion> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let engine = crate::model::resolve_engine(
            &self.state.settings.search_engine,
            &self.state.settings.custom_engines,
        );
        let strip = self.strip_on();
        let lower = trimmed.to_lowercase();
        let mut out: Vec<Suggestion> = Vec::new();
        let mut seen: Vec<String> = Vec::new();

        const INTERNAL: [(&str, &str); 10] = [
            ("newtab", "New Tab"),
            ("history", "History"),
            ("bookmarks", "Bookmarks"),
            ("downloads", "Downloads"),
            ("passwords", "Passwords"),
            ("extensions", "Extensions"),
            ("privacy", "Privacy"),
            ("terms", "Terms"),
            ("flags", "Flags"),
            ("settings", "Settings"),
        ];

        if let Some(rest) = lower.strip_prefix("rave://") {
            for (view, title) in INTERNAL {
                if view.starts_with(rest) {
                    out.push(Suggestion {
                        kind: "internal".to_string(),
                        title: format!("Go to Rave {title}"),
                        subtitle: format!("rave://{view}"),
                        url: format!("rave://{view}"),
                        letter: "R".to_string(),
                        hue: 262,
                    });
                }
            }
            return out;
        }

        // Short internal page names (e.g. "hist" -> History), only when there is no dot.
        if !lower.contains(' ') && !lower.contains('.') && lower.len() >= 2 {
            if let Some((view, title)) = INTERNAL
                .iter()
                .filter(|(v, _)| *v != "newtab")
                .find(|(v, _)| v.starts_with(&lower) && *v != lower)
            {
                out.push(Suggestion {
                    kind: "internal".to_string(),
                    title: format!("Open Rave {title}"),
                    subtitle: format!("rave://{view}"),
                    url: format!("rave://{view}"),
                    letter: "R".to_string(),
                    hue: 262,
                });
            }
        }

        let resolved = url_utils::resolve_input(trimmed, &engine, strip);
        let search_url = engine.search_url(trimmed);
        let is_plain_search = matches!(&resolved, Some(ResolvedInput::Url(u)) if *u == search_url);
        if let Some(ResolvedInput::Url(u)) = &resolved {
            if !is_plain_search {
                seen.push(u.clone());
                out.push(Suggestion {
                    kind: "url".to_string(),
                    title: trimmed.to_string(),
                    subtitle: "Open link".to_string(),
                    url: u.clone(),
                    letter: util::letter_for("", u),
                    hue: util::hue_for(u),
                });
            }
        }

        let tokens: Vec<&str> = lower.split_whitespace().filter(|t| !t.is_empty()).take(4).collect();
        if !tokens.is_empty() {
            // Bookmarks first.
            let mut b_scored: Vec<(i32, i64, usize)> = Vec::new();
            for (i, b) in self.bookmarks.iter().enumerate() {
                if let Some(score) = match_score(&b.title.to_lowercase(), &b.url.to_lowercase(), &tokens) {
                    b_scored.push((score + 4, b.added_at, i));
                }
            }
            b_scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
            for (_, _, i) in b_scored.into_iter().take(3) {
                let b = &self.bookmarks[i];
                if b.url == *trimmed || seen.iter().any(|u| *u == b.url) {
                    continue;
                }
                seen.push(b.url.clone());
                out.push(Suggestion {
                    kind: "bookmark".to_string(),
                    title: b.title.clone(),
                    subtitle: pretty_url_short(&b.url),
                    url: b.url.clone(),
                    letter: util::letter_for(&b.title, &b.url),
                    hue: util::hue_for(&b.url),
                });
            }

            // History.
            let mut h_scored: Vec<(i32, usize)> = Vec::new();
            for (i, (tl, ul)) in self.history_lower.iter().enumerate() {
                if let Some(score) = match_score(tl, ul, &tokens) {
                    h_scored.push((score, i));
                }
            }
            h_scored.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then(self.history[b.1].last_visit.cmp(&self.history[a.1].last_visit))
            });
            let mut taken = 0usize;
            for (_, i) in h_scored {
                if taken >= 5 {
                    break;
                }
                let e = &self.history[i];
                if e.url == *trimmed || seen.iter().any(|u| *u == e.url) {
                    continue;
                }
                seen.push(e.url.clone());
                out.push(Suggestion {
                    kind: "history".to_string(),
                    title: e.title.clone(),
                    subtitle: pretty_url_short(&e.url),
                    url: e.url.clone(),
                    letter: util::letter_for(&e.title, &e.url),
                    hue: util::hue_for(&e.url),
                });
                taken += 1;
            }
        }

        let search_sugg = Suggestion {
            kind: "search".to_string(),
            title: format!("Search {} for “{}”", engine.name, trimmed),
            subtitle: String::new(),
            url: search_url,
            letter: "S".to_string(),
            hue: util::hue_for(&engine.name),
        };
        if is_plain_search {
            out.insert(0, search_sugg);
        } else {
            out.push(search_sugg);
        }
        out.truncate(9);
        out
    }

    // ---------------------------------------------------------------- chrome IPC

    pub fn handle_chrome_ipc(&mut self, body: &str) {
        if body.len() > 1_000_000 {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(body) else {
            return;
        };
        let cmd = v.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
        match cmd {
            "ui:ready" => {
                self.bench_log(&format!("ui_ready_ms={}", util::ms_since_start()));
                self.ui_ready = true;
                self.last_maximized = self.window.is_maximized();
                self.last_fullscreen = self.window.fullscreen().is_some();
                self.relayout();
                self.push_state();
                if let Some(err) = self.vault_error.take() {
                    self.toast(format!("Saved passwords could not be unlocked: {err}"));
                }
                let queued = std::mem::take(&mut self.pending_toasts);
                for t in queued {
                    self.toast(t);
                }
                if let Some((tabs, can_restore)) = self.startup_note.take() {
                    self.push_event(json!({"type": "startup-note", "tabs": tabs, "can_restore": can_restore}));
                }
                // Look for a newer Rave version once the UI is ready.
                self.update_tick();
                if !self.state.setup_done {
                    // First start after install or update: guide the user through the setup wizard.
                    let already = matches!(
                        self.tabs.get(self.active).map(|t| &t.mode),
                        Some(TabMode::Internal(v)) if v == "welcome"
                    );
                    if !already {
                        self.open_internal_tab("welcome", false, None, true, false);
                    }
                } else {
                    let focus_omnibox = matches!(
                        self.tabs.get(self.active).map(|t| &t.mode),
                        Some(TabMode::Internal(v)) if v == "newtab"
                    );
                    if focus_omnibox {
                        let _ = self.chrome.focus();
                        self.push_event(json!({"type": "focus-omnibox"}));
                    }
                }
            }
            "shortcut" => {
                let action = arg_str(&v, "action");
                self.handle_shortcut(action);
            }
            "window:minimize" => {
                self.window.set_minimized(true);
            }
            "window:maximize" => {
                let next = !self.window.is_maximized();
                self.window.set_maximized(next);
                self.push_state();
            }
            "window:close" | "app:quit" => {
                crate::util::dbg_log(&format!("chrome IPC triggered quit: {cmd}"));
                self.shutdown();
                self.should_exit = true;
            }
            "window:drag" => {
                let _ = self.window.drag_window();
            }
            "window:resize" => {
                if self.window.is_maximized() || self.window.fullscreen().is_some() {
                    return;
                }
                let edge = arg_str(&v, "edge");
                let dir = match edge {
                    "n" => tao::window::ResizeDirection::North,
                    "s" => tao::window::ResizeDirection::South,
                    "e" => tao::window::ResizeDirection::East,
                    "w" => tao::window::ResizeDirection::West,
                    "ne" => tao::window::ResizeDirection::NorthEast,
                    "nw" => tao::window::ResizeDirection::NorthWest,
                    "se" => tao::window::ResizeDirection::SouthEast,
                    "sw" => tao::window::ResizeDirection::SouthWest,
                    _ => return,
                };
                let _ = self.window.drag_resize_window(dir);
            }
            "window:fullscreen" => {
                if self.window.fullscreen().is_some() {
                    self.window.set_fullscreen(None);
                } else {
                    self.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                }
                self.push_state();
            }
            "tab:new" => {
                let incognito = arg_bool(&v, "incognito").unwrap_or_else(|| {
                    self.tabs.get(self.active).map(|t| t.incognito).unwrap_or(false)
                });
                self.new_tab(incognito, true);
            }
            "tab:close" => {
                if let Some(id) = arg_u64(&v, "id") {
                    self.close_tab(id, false);
                }
            }
            "tab:activate" => {
                if let Some(id) = arg_u64(&v, "id") {
                    self.activate_tab_id(id);
                }
            }
            "tab:reopen" => self.reopen_closed_tab(),
            "session:restore" => self.restore_offered_tabs(),
            "updates:check" => self.spawn_update_check(true),
            "updates:download" => {
                if let Some(info) = self.update_available.clone() {
                    if info.url.starts_with("http://") || info.url.starts_with("https://") {
                        self.open_web_tab(info.url, false, None, true);
                    } else {
                        self.toast("The update feed has no download link");
                    }
                }
            }
            "tab:duplicate" => {
                if let Some(id) = arg_u64(&v, "id") {
                    self.duplicate_tab(id);
                }
            }
            "tab:close_others" => {
                if let Some(id) = arg_u64(&v, "id") {
                    self.close_other_tabs(id);
                }
            }
            "tab:next" | "tab:prev" => {
                let forward = cmd == "tab:next";
                if let Some(next) = self.cycle_mru(forward) {
                    self.activate_tab_at(next);
                }
            }
            "memory:sleep_tab" => {
                if let Some(id) = arg_u64(&v, "id") {
                    if let Some(idx) = self.tab_index(id) {
                        if idx == self.active {
                            self.toast("This tab is in the foreground");
                            return;
                        }
                        self.force_sleep_tab(idx);
                        self.apply_layout_state();
                        self.push_state();
                        platform::trim_working_set();
                        self.toast("Tab put to sleep");
                    }
                }
            }
            "memory:sleep_all" => {
                let mut count = 0usize;
                for i in 0..self.tabs.len() {
                    if i == self.active {
                        continue;
                    }
                    if matches!(self.tabs[i].mode, TabMode::Web) && !self.tabs[i].sleeping {
                        self.force_sleep_tab(i);
                        count += 1;
                    }
                }
                if count > 0 {
                    self.apply_layout_state();
                    self.push_state();
                    platform::trim_working_set();
                    self.toast(format!("{} tabs put to sleep", count));
                } else {
                    self.toast("All background tabs are already asleep");
                }
            }
            "nav:input" => self.navigate_input(arg_str(&v, "text")),
            "nav:go" => self.navigate_go(arg_str(&v, "url")),
            "nav:go_bg" => {
                // Middle-click: open in a background tab without stealing focus.
                let raw = arg_str(&v, "url").trim().to_string();
                if is_web_loadable(&raw) {
                    let url = if self.strip_on() {
                        url_utils::strip_tracking_params(&raw)
                    } else {
                        raw
                    };
                    self.open_web_tab(url, false, None, false);
                }
            }
            "nav:internal" => self.navigate_internal(arg_str(&v, "view")),
            "nav:back" => self.nav_back(),
            "nav:forward" => self.nav_forward(),
            "nav:reload" => self.nav_reload(),
            "nav:home" => self.new_tab(false, true),
            "nav:copy_url" => {
                if let Some(tab) = self.tabs.get(self.active) {
                    if matches!(tab.mode, TabMode::Web) && !tab.url.is_empty() {
                        if platform::set_clipboard_text(&tab.url) {
                            self.toast("Address copied");
                        }
                    }
                }
            }
            "omnibox:suggest" => {
                let text = arg_str(&v, "text");
                let seq = arg_u64(&v, "seq").unwrap_or(0);
                // While the user types, warm the likely destination in a hidden
                // WebView so Enter can hand it to the tab mid-load.
                {
                    let engine = crate::model::resolve_engine(
                        &self.state.settings.search_engine,
                        &self.state.settings.custom_engines,
                    );
                    if let Some(ResolvedInput::Url(url)) =
                        url_utils::resolve_input(&text, &engine, self.strip_on())
                    {
                        self.start_prefetch(&url);
                    }
                }
                self.ensure_history_indexed();
                let items = if self.suggest_cache_in == text {
                    self.suggest_cache_out.clone()
                } else {
                    let items = self.build_suggestions(text);
                    self.suggest_cache_in = text.to_string();
                    self.suggest_cache_out = items.clone();
                    items
                };
                self.push_event(json!({"type": "suggestions", "seq": seq, "items": items}));
            }
            "overlay" => {
                let mut rects = Vec::new();
                if let Some(arr) = v.get("rects").and_then(|r| r.as_array()) {
                    for r in arr.iter().take(12) {
                        let l = r.get("left").and_then(|x| x.as_f64()).unwrap_or(0.0);
                        let t = r.get("top").and_then(|x| x.as_f64()).unwrap_or(0.0);
                        let rr = r.get("right").and_then(|x| x.as_f64()).unwrap_or(0.0);
                        let b = r.get("bottom").and_then(|x| x.as_f64()).unwrap_or(0.0);
                        if rr > l && b > t && l.is_finite() && t.is_finite() && rr.is_finite() && b.is_finite() {
                            rects.push(OverlayRect { left: l, top: t, right: rr, bottom: b });
                        }
                    }
                }
                self.set_overlays(rects);
            }
            "bookmark:toggle" => {
                let Some(tab) = self.tabs.get(self.active) else {
                    return;
                };
                if !matches!(tab.mode, TabMode::Web) || !is_http(&tab.url) {
                    return;
                }
                let url = tab.url.clone();
                let title = if tab.title.trim().is_empty() || tab.title == title_for_url(&url) {
                    title_placeholder_or(&url)
                } else {
                    tab.title.clone()
                };
                if let Some(pos) = self.bookmarks.iter().position(|b| b.url == url) {
                    self.bookmarks.remove(pos);
                    let _ = store::save_bookmarks(&self.paths, &self.bookmarks);
                    self.toast("Bookmark removed");
                } else {
                    let in_bar = self.state.settings.bookmark_bar_visible;
                    let folder = if in_bar { "Bookmarks bar" } else { "Other bookmarks" }.to_string();
                    let id = self.alloc_bookmark_id();
                    self.bookmarks.push(Bookmark {
                        id,
                        title,
                        url,
                        folder,
                        in_bar,
                        added_at: util::now_unix(),
                    });
                    let _ = store::save_bookmarks(&self.paths, &self.bookmarks);
                    self.toast("Bookmark added");
                }
                self.suggest_cache_in.clear();
                self.push_state();
            }
            "bookmark:add" => {
                let title = arg_str(&v, "title").trim().to_string();
                let raw_url = arg_str(&v, "url").trim().to_string();
                let folder = arg_str(&v, "folder").trim().to_string();
                let in_bar = arg_bool(&v, "in_bar").unwrap_or(false);
                match normalize_bookmark_url(&raw_url) {
                    Err(e) => self.toast(e),
                    Ok(url) => {
                        let title = if title.is_empty() { title_placeholder_or(&url) } else { title };
                        let folder = if folder.is_empty() {
                            if in_bar { "Bookmarks bar".to_string() } else { "Other bookmarks".to_string() }
                        } else {
                            folder
                        };
                        let id = self.alloc_bookmark_id();
                        self.bookmarks.push(Bookmark {
                            id,
                            title,
                            url,
                            folder,
                            in_bar,
                            added_at: util::now_unix(),
                        });
                        let _ = store::save_bookmarks(&self.paths, &self.bookmarks);
                        self.toast("Bookmark added");
                        self.push_event(json!({"type": "bookmark:done"}));
                        self.push_state();
                    }
                }
            }
            "bookmark:update" => {
                let Some(id) = arg_u64(&v, "id") else {
                    return;
                };
                let raw_url = arg_str(&v, "url").trim().to_string();
                match normalize_bookmark_url(&raw_url) {
                    Err(e) => self.toast(e),
                    Ok(url) => {
                        let title = arg_str(&v, "title").trim().to_string();
                        let folder = arg_str(&v, "folder").trim().to_string();
                        let in_bar = arg_bool(&v, "in_bar").unwrap_or(false);
                        if let Some(b) = self.bookmarks.iter_mut().find(|b| b.id == id) {
                            b.url = url;
                            b.title = if title.is_empty() { title_placeholder_or(&b.url) } else { title };
                            b.folder = if folder.is_empty() {
                                if in_bar { "Bookmarks bar".to_string() } else { "Other bookmarks".to_string() }
                            } else {
                                folder
                            };
                            b.in_bar = in_bar;
                            let _ = store::save_bookmarks(&self.paths, &self.bookmarks);
                            self.toast("Bookmark updated");
                            self.push_event(json!({"type": "bookmark:done"}));
                            self.push_state();
                        }
                    }
                }
            }
            "bookmark:delete" => {
                if let Some(id) = arg_u64(&v, "id") {
                    let before = self.bookmarks.len();
                    self.bookmarks.retain(|b| b.id != id);
                    if self.bookmarks.len() != before {
                        let _ = store::save_bookmarks(&self.paths, &self.bookmarks);
                        self.toast("Bookmark deleted");
                        self.push_state();
                    }
                }
            }
            "history:query" => {
                let q = arg_str(&v, "q").to_string();
                let offset = arg_u64(&v, "offset").unwrap_or(0) as usize;
                let limit = arg_u64(&v, "limit").unwrap_or(50) as usize;
                let seq = arg_u64(&v, "seq").unwrap_or(0);
                self.handle_history_query(&q, offset, limit, seq);
            }
            "history:delete" => {
                let url = arg_str(&v, "url").to_string();
                self.handle_history_delete(&url);
            }
            "history:clear" => {
                let scope = arg_str(&v, "scope").to_string();
                self.handle_history_clear(&scope);
            }
            "downloads:open" => {
                if let Some(id) = arg_u64(&v, "id") {
                    if let Some(d) = self.state.downloads.iter().find(|d| d.id == id) {
                        if d.status == "in_progress" {
                            self.toast("Still downloading…");
                        } else if !Path::new(&d.path).is_file() {
                            self.toast("That file was moved or deleted");
                        } else if !platform::open_with_default_app(Path::new(&d.path)) {
                            self.toast("Windows could not open that file");
                        }
                    }
                }
            }
            "downloads:show" => {
                if let Some(id) = arg_u64(&v, "id") {
                    if let Some(d) = self.state.downloads.iter().find(|d| d.id == id) {
                        if !platform::show_in_explorer(Path::new(&d.path)) {
                            self.toast("Could not open File Explorer");
                        }
                    }
                }
            }
            "downloads:remove" => {
                if let Some(id) = arg_u64(&v, "id") {
                    self.state.downloads.retain(|d| d.id != id);
                    let _ = store::save_state(&self.paths, &self.state);
                    self.push_state();
                }
            }
            "downloads:clear" => {
                self.state.downloads.retain(|d| d.status == "in_progress");
                let _ = store::save_state(&self.paths, &self.state);
                self.push_state();
            }
            "downloads:open_folder" => {
                let _ = std::fs::create_dir_all(&self.paths.downloads);
                if !platform::open_folder(&self.paths.downloads) {
                    self.toast("Could not open the downloads folder");
                }
            }
            "passwords:copy" => {
                if let Some(id) = arg_u64(&v, "id") {
                    if let Some(c) = self.credentials.iter().find(|c| c.id == id) {
                        if platform::set_clipboard_text(&c.password) {
                            self.toast("Password copied to clipboard");
                        } else {
                            self.toast("Could not access the clipboard");
                        }
                    }
                }
            }
            "passwords:reveal" => {
                if let Some(id) = arg_u64(&v, "id") {
                    if let Some(c) = self.credentials.iter().find(|c| c.id == id) {
                        self.push_event(json!({"type": "password:revealed", "id": id, "password": c.password}));
                    }
                }
            }
            "passwords:delete" => {
                if let Some(id) = arg_u64(&v, "id") {
                    let mut draft = self.credentials.clone();
                    let before = draft.len();
                    draft.retain(|c| c.id != id);
                    if draft.len() != before {
                        match store::save_vault(&self.paths, &draft) {
                            Ok(()) => {
                                self.credentials = draft;
                                self.toast("Password deleted");
                                self.push_state();
                            }
                            Err(e) => self.toast(format!("Could not update saved passwords: {e}")),
                        }
                    }
                }
            }
            "passwords:add" => {
                let origin_raw = arg_str(&v, "origin").trim().to_string();
                let username = arg_str(&v, "username").to_string();
                let password = arg_str(&v, "password").to_string();
                let origin = match normalize_origin(&origin_raw) {
                    Ok(o) => o,
                    Err(e) => {
                        self.toast(e);
                        return;
                    }
                };
                if username.is_empty() && password.is_empty() {
                    self.toast("Enter a username or password first");
                    return;
                }
                let mut draft = self.credentials.clone();
                let mut updated = false;
                if let Some(existing) = draft
                    .iter_mut()
                    .find(|c| c.origin.eq_ignore_ascii_case(&origin) && c.username == username)
                {
                    existing.password = password;
                    updated = true;
                } else {
                    let id = self.alloc_credential_id();
                    draft.push(Credential {
                        id,
                        origin,
                        username,
                        password,
                        created_at: util::now_unix(),
                    });
                }
                match store::save_vault(&self.paths, &draft) {
                    Ok(()) => {
                        self.credentials = draft;
                        let _ = store::save_state(&self.paths, &self.state);
                        self.toast(if updated { "Password updated" } else { "Password saved" });
                        self.push_event(json!({"type": "password:done"}));
                        self.push_state();
                    }
                    Err(e) => self.toast(format!("Could not update saved passwords: {e}")),
                }
            }
            "settings:set" => self.handle_settings_set(&v),
            "setup:done" => {
                self.state.setup_done = true;
                // The wizard already covers the Brave import, so do not show the New Tab banner again.
                self.state.settings.migration_banner_dismissed = true;
                let _ = store::save_state(&self.paths, &self.state);
                self.push_state();
            }
            "engines:add" => self.handle_engine_add(&v),
            "engines:remove" => self.handle_engine_remove(&v),
            "flags:set" => self.handle_flag_set(&v),
            "settings:open_data" => {
                let _ = std::fs::create_dir_all(&self.paths.root);
                let _ = platform::open_folder(&self.paths.root);
            }
            "extensions:open_folder" => {
                let _ = std::fs::create_dir_all(&self.paths.extensions);
                if !platform::open_folder(&self.paths.extensions) {
                    self.toast("Could not open the extensions folder");
                }
            }
            "extensions:refresh" => {
                self.refresh_extensions();
                let n = self.extensions.len();
                self.toast(format!(
                    "{n} extension{} installed.",
                    if n == 1 { "" } else { "s" }
                ));
                self.push_state();
            }
            "extensions:toggle" => self.handle_extensions_toggle(&v),
            "extensions:remove" => self.handle_extensions_remove(&v),
            "extensions:add" => self.handle_extensions_add(&v),
            "extensions:store" => self.handle_extensions_store_input(&v),
            "adblock:site" => self.handle_adblock_site(&v),
            "import:run" => self.spawn_import(),
            "import:dismiss" => {
                self.state.settings.migration_banner_dismissed = true;
                let _ = store::save_state(&self.paths, &self.state);
                self.push_state();
            }
            "devtools" => {
                if let Some(wv) = self.active_webview() {
                    wv.open_devtools();
                } else {
                    self.chrome.open_devtools();
                }
            }
            "ui:copy" => {
                let text = arg_str(&v, "text");
                if !text.is_empty() && platform::set_clipboard_text(text) {
                    self.toast("Copied to clipboard");
                }
            }
            _ => {}
        }
    }

    fn handle_settings_set(&mut self, v: &Value) {
        let key = arg_str(v, "key");
        let value = v.get("value").cloned().unwrap_or(Value::Null);
        let mut layout_changed = false;
        match key {
            "theme" => {
                let t = value.as_str().unwrap_or("system");
                self.state.settings.theme = match t {
                    "light" | "dark" => t.to_string(),
                    _ => "system".to_string(),
                };
            }
            "search_engine" => {
                let id = value.as_str().unwrap_or(crate::model::DEFAULT_ENGINE);
                if crate::model::engine_known(id, &self.state.settings.custom_engines) {
                    self.state.settings.search_engine = id.to_string();
                }
            }
            "bookmark_bar_visible" => {
                if let Some(b) = value.as_bool() {
                    if self.state.settings.bookmark_bar_visible != b {
                        layout_changed = true;
                    }
                    self.state.settings.bookmark_bar_visible = b;
                }
            }
            "restore_tabs" => {
                if let Some(b) = value.as_bool() {
                    self.state.settings.restore_tabs = b;
                }
            }
            "memory_saver" => {
                if let Some(b) = value.as_bool() {
                    self.state.settings.memory_saver = b;
                    if b {
                        self.memory_saver_tick();
                    }
                }
            }
            "shields_enabled" => {
                if let Some(b) = value.as_bool() {
                    self.state.settings.shields_enabled = b;
                }
            }
            "adblock_enabled" => {
                if let Some(b) = value.as_bool() {
                    self.state.settings.adblock_enabled = b;
                }
            }
            "strip_tracking_params" => {
                if let Some(b) = value.as_bool() {
                    self.state.settings.strip_tracking_params = b;
                }
            }
            "allow_media_permissions" => {
                if let Some(b) = value.as_bool() {
                    self.state.settings.allow_media_permissions = b;
                }
            }
            "migration_banner_dismissed" => {
                if let Some(b) = value.as_bool() {
                    self.state.settings.migration_banner_dismissed = b;
                }
            }
            _ => return,
        }
        self.sync_flags();
        let _ = store::save_state(&self.paths, &self.state);
        if layout_changed {
            self.relayout();
        }
        self.push_state();
    }

    fn handle_engine_add(&mut self, v: &Value) {
        let name = arg_str(v, "name").trim().to_string();
        let mut url = arg_str(v, "url").trim().to_string();
        if name.is_empty() {
            self.toast("Enter a name for the search engine");
            return;
        }
        if name.chars().count() > 48 {
            self.toast("Search engine name is too long");
            return;
        }
        if url.is_empty() || url.chars().any(|c| c.is_whitespace()) {
            self.toast("Enter a search URL with %s, like https://example.com/search?q=%s");
            return;
        }
        if !url.contains("%s") && !url.contains("{q}") {
            self.toast("The search URL must contain %s where the query goes");
            return;
        }
        if url.starts_with("//") {
            url = format!("https:{url}");
        } else if !url.starts_with("http://") && !url.starts_with("https://") {
            url = format!("https://{url}");
        }
        if !crate::model::valid_engine_url(&url) {
            self.toast("That search URL is not valid");
            return;
        }
        let id = format!("custom-{:08x}", util::fnv1a64(&url) as u32);
        let engine = CustomEngine { id: id.clone(), name: name.clone(), url };
        if let Some(existing) = self.state.settings.custom_engines.iter_mut().find(|c| c.id == id) {
            *existing = engine;
        } else {
            self.state.settings.custom_engines.push(engine);
        }
        self.state.settings.search_engine = id;
        self.state.settings.sanitize();
        let _ = store::save_state(&self.paths, &self.state);
        self.toast(format!("Search engine added  ·  {name}"));
        self.push_state();
    }

    fn handle_engine_remove(&mut self, v: &Value) {
        let id = arg_str(v, "id");
        if id.is_empty() {
            return;
        }
        let before = self.state.settings.custom_engines.len();
        self.state.settings.custom_engines.retain(|c| c.id != id);
        if self.state.settings.custom_engines.len() == before {
            return;
        }
        if self.state.settings.search_engine == id {
            self.state.settings.search_engine = crate::model::DEFAULT_ENGINE.to_string();
        }
        let _ = store::save_state(&self.paths, &self.state);
        self.toast("Search engine removed");
        self.push_state();
    }

    fn handle_flag_set(&mut self, v: &Value) {
        let key = arg_str(v, "key");
        let value = v.get("value").cloned().unwrap_or(Value::Null);
        let as_bool = value.as_bool();
        let as_num = || -> Option<u32> {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
                .map(|n| n.min(1000) as u32)
        };
        let f = &mut self.state.settings.flags;
        match key {
            "parallel_downloads" => {
                if let Some(b) = as_bool {
                    f.parallel_downloads = b;
                }
            }
            "download_parts" => {
                if let Some(n) = as_num() {
                    f.download_parts = n;
                }
            }
            "smooth_animations" => {
                if let Some(b) = as_bool {
                    f.smooth_animations = b;
                }
            }
            "memory_saver_minutes" => {
                if let Some(n) = as_num() {
                    f.memory_saver_minutes = n;
                }
            }
            "favicon_service" => {
                if let Some(b) = as_bool {
                    f.favicon_service = b;
                }
            }
            "confirm_close" => {
                if let Some(b) = as_bool {
                    f.confirm_close = b;
                    if !b {
                        self.close_arm = None;
                    }
                }
            }
            "remember_zoom" => {
                if let Some(b) = as_bool {
                    f.remember_zoom = b;
                    if !b {
                        self.state.settings.zoom_sites.clear();
                    }
                }
            }
            _ => return,
        }
        self.state.settings.flags.sanitize();
        self.sync_flags();
        let _ = store::save_state(&self.paths, &self.state);
        self.push_state();
    }

    // ---------------------------------------------------------------- per-site ad blocking

    fn handle_adblock_site(&mut self, v: &Value) {
        let host = normalize_site_host(arg_str(v, "host"));
        if host.is_empty() {
            self.toast("Open a website first");
            return;
        }
        let enabled = v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
        let (added, removed) = {
            let mut set = self.adblock_sites.write().unwrap();
            if enabled {
                set.remove(&host);
                (false, true)
            } else {
                (set.insert(host.clone()), false)
            }
        };
        let _ = (added, removed);
        let mut list: Vec<String> = self.adblock_sites.read().unwrap().iter().cloned().collect();
        list.sort();
        self.state.adblock_disabled_sites = list;
        let _ = store::save_state(&self.paths, &self.state);
        let active_host = self.tabs.get(self.active).map(|t| url_utils::host_of(&t.url)).unwrap_or_default();
        let active_is_web = matches!(self.tabs.get(self.active).map(|t| &t.mode), Some(TabMode::Web));
        if active_host == host && active_is_web {
            // Reload so blocked requests and hidden elements come back (or go away).
            self.nav_reload();
        }
        self.toast(if enabled {
            format!("Ad blocking on for {host}")
        } else {
            format!("Ad blocking off for {host}")
        });
        self.push_state();
    }

    // ---------------------------------------------------------------- extensions

    fn refresh_extensions(&mut self) {
        self.extensions = migration::list_extensions(&self.paths.extensions, &self.paths.extensions_disabled);
    }

    fn handle_extensions_toggle(&mut self, v: &Value) {
        let id = arg_str(v, "id").trim().to_string();
        let enable = v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
        if !valid_extension_id(&id) {
            self.toast("That extension could not be found");
            return;
        }
        let (from, to, dest_root) = if enable {
            (
                self.paths.extensions_disabled.join(&id),
                self.paths.extensions.join(&id),
                self.paths.extensions.clone(),
            )
        } else {
            (
                self.paths.extensions.join(&id),
                self.paths.extensions_disabled.join(&id),
                self.paths.extensions_disabled.clone(),
            )
        };
        if !from.is_dir() {
            self.toast("That extension could not be found");
            return;
        }
        let _ = std::fs::create_dir_all(&dest_root);
        if to.exists() {
            let _ = std::fs::remove_dir_all(&to);
        }
        if std::fs::rename(&from, &to).is_err() {
            if migration::copy_dir_all(&from, &to).is_ok() {
                let _ = std::fs::remove_dir_all(&from);
            } else {
                self.toast("Could not move the extension folder");
                return;
            }
        }
        self.restart_required = true;
        self.refresh_extensions();
        self.toast(if enable {
            "Extension enabled  ·  restart Rave to load it".to_string()
        } else {
            "Extension disabled  ·  restart Rave to unload it".to_string()
        });
        self.push_state();
    }

    fn handle_extensions_remove(&mut self, v: &Value) {
        let id = arg_str(v, "id").trim().to_string();
        if !valid_extension_id(&id) {
            self.toast("That extension could not be found");
            return;
        }
        let mut removed = false;
        for dir in [&self.paths.extensions, &self.paths.extensions_disabled] {
            let p = dir.join(&id);
            if p.is_dir() && std::fs::remove_dir_all(&p).is_ok() {
                removed = true;
            }
        }
        if !removed {
            self.toast("That extension could not be found");
            return;
        }
        self.restart_required = true;
        self.refresh_extensions();
        self.toast("Extension removed  ·  restart Rave to finish");
        self.push_state();
    }

    fn handle_extensions_add(&mut self, v: &Value) {
        let raw = arg_str(v, "path").trim().trim_matches('"').trim().to_string();
        if raw.is_empty() {
            self.toast("Enter the path to an extension folder or .zip file");
            return;
        }
        if raw.starts_with("http://") || raw.starts_with("https://") {
            self.start_store_install(&raw, None);
            return;
        }
        let src = PathBuf::from(&raw);
        if !src.exists() {
            self.toast("That path does not exist");
            return;
        }
        let res = if src.is_dir() {
            self.install_extension_dir(&src, false)
        } else {
            self.install_extension_archive(&src)
        };
        match res {
            Ok(name) => {
                self.restart_required = true;
                self.refresh_extensions();
                self.toast(format!("Extension added  ·  {name}  ·  restart Rave to load it"));
            }
            Err(e) => self.toast(format!("Could not add extension  ·  {e}")),
        }
        self.push_state();
    }

    /// Copy an unpacked extension folder into Rave's extensions folder.
    /// When `move_it` is true the source folder is removed after a successful copy.
    fn install_extension_dir(&self, src: &Path, move_it: bool) -> Result<String, String> {
        let manifest_path = src.join("manifest.json");
        let manifest_text = std::fs::read_to_string(&manifest_path)
            .map_err(|_| "manifest.json was not found in that folder".to_string())?;
        let manifest: Value = serde_json::from_str(&manifest_text)
            .map_err(|_| "manifest.json is not valid JSON".to_string())?;
        let fallback = src.file_name().and_then(|n| n.to_str()).unwrap_or("extension");
        let id = extension_id_for(&manifest, fallback);
        let target = self.paths.extensions.join(&id);
        if target.exists() {
            return Err("This extension is already installed".to_string());
        }
        std::fs::create_dir_all(&self.paths.extensions).map_err(|e| e.to_string())?;
        let mut moved = false;
        if move_it && std::fs::rename(src, &target).is_ok() {
            moved = true;
        }
        if !moved {
            migration::copy_dir_all(src, &target).map_err(|e| format!("could not copy files: {e}"))?;
            if move_it {
                let _ = std::fs::remove_dir_all(src);
            }
        }
        Ok(extension_name(&manifest, &id))
    }

    fn install_extension_archive(&self, src: &Path) -> Result<String, String> {
        let bytes = std::fs::read(src).map_err(|e| format!("could not read the file: {e}"))?;
        let zip_bytes = crx_payload(&bytes)?;
        let tmp_root = self.paths.root.join("tmp");
        let _ = std::fs::create_dir_all(&tmp_root);
        let tmp = tmp_root.join(format!("ext-{:x}", util::fnv1a64(&src.to_string_lossy())));
        let _ = std::fs::remove_dir_all(&tmp);
        if let Err(e) = extract_zip_bytes(zip_bytes, &tmp) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        let manifest_dir = if tmp.join("manifest.json").is_file() {
            tmp.clone()
        } else {
            std::fs::read_dir(&tmp)
                .ok()
                .and_then(|rd| {
                    rd.flatten()
                        .map(|e| e.path())
                        .find(|p| p.is_dir() && p.join("manifest.json").is_file())
                })
                .unwrap_or_else(|| tmp.clone())
        };
        if !manifest_dir.join("manifest.json").is_file() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err("no manifest.json was found in the archive".to_string());
        }
        let res = self.install_extension_dir(&manifest_dir, true);
        let _ = std::fs::remove_dir_all(&tmp);
        res
    }

    fn handle_extensions_store_input(&mut self, v: &Value) {
        let raw = arg_str(v, "input").trim().to_string();
        if raw.is_empty() {
            self.toast("Paste a Chrome Web Store link or extension ID");
            return;
        }
        self.start_store_install(&raw, None);
    }

    /// Install an extension from the Chrome Web Store into Rave's own extensions folder.
    fn start_store_install(&mut self, raw: &str, tab_id: Option<u64>) {
        let Some(id) = store_extension_id(raw) else {
            self.toast("That is not a Chrome Web Store link or extension ID");
            return;
        };
        if self.paths.extensions.join(&id).is_dir() {
            self.toast("This extension is already installed in Rave");
            self.notify_store(tab_id, &id, false, "This extension is already installed in Rave");
            return;
        }
        if self.paths.extensions_disabled.join(&id).is_dir() {
            // It was installed before and turned off: turn it back on instead of downloading again.
            let from = self.paths.extensions_disabled.join(&id);
            let to = self.paths.extensions.join(&id);
            if std::fs::rename(&from, &to).is_ok() {
                self.restart_required = true;
                self.refresh_extensions();
                self.toast("Extension enabled  ·  restart Rave to load it");
                self.notify_store(tab_id, &id, true, "");
                self.push_state();
                return;
            }
        }
        self.toast("Installing extension from Chrome Web Store…");
        let proxy = self.proxy.clone();
        let root = self.paths.root.clone();
        let ext_dir = self.paths.extensions.clone();
        let id2 = id.clone();
        std::thread::spawn(move || {
            let res = download_store_extension(&id2, &root, &ext_dir);
            let (ok, name, error) = match res {
                Ok(name) => (true, name, String::new()),
                Err(e) => (false, String::new(), e),
            };
            let _ = proxy.send_event(UserEvent::ExtensionInstalled { id: id2, name, tab_id, ok, error });
        });
    }

    fn notify_store(&self, tab_id: Option<u64>, id: &str, ok: bool, error: &str) {
        let Some(tid) = tab_id else {
            return;
        };
        let Some(idx) = self.tab_index(tid) else {
            return;
        };
        let Some(wv) = self.tabs[idx].webview.as_ref() else {
            return;
        };
        let js = format!(
            "(function(){{try{{if(window.__raveStoreResult)window.__raveStoreResult({{id:{},ok:{},error:{}}});}}catch(e){{}}return 0;}})();",
            serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string()),
            ok,
            serde_json::to_string(error).unwrap_or_else(|_| "\"\"".to_string())
        );
        let _ = wv.evaluate_script(&js);
    }

    fn on_extension_installed(&mut self, id: String, name: String, tab_id: Option<u64>, ok: bool, error: String) {
        self.notify_store(tab_id, &id, ok, &error);
        if ok {
            self.restart_required = true;
            self.refresh_extensions();
            self.toast(format!("Extension added  ·  {name}  ·  restart Rave to load it"));
        } else {
            self.toast(format!("Could not install extension  ·  {error}"));
        }
        self.push_state();
    }

    // ---------------------------------------------------------------- content IPC

    pub fn handle_content_ipc(&mut self, tab_id: u64, _uri: &str, body: &str) {
        if body.len() > 262_144 {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(body) else {
            return;
        };
        let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match kind {
            "window:resize" => {
                if self.window.is_maximized() || self.window.fullscreen().is_some() {
                    return;
                }
                let edge = v.get("edge").and_then(|e| e.as_str()).unwrap_or("");
                let dir = match edge {
                    "n" => tao::window::ResizeDirection::North,
                    "s" => tao::window::ResizeDirection::South,
                    "e" => tao::window::ResizeDirection::East,
                    "w" => tao::window::ResizeDirection::West,
                    "ne" => tao::window::ResizeDirection::NorthEast,
                    "nw" => tao::window::ResizeDirection::NorthWest,
                    "se" => tao::window::ResizeDirection::SouthEast,
                    "sw" => tao::window::ResizeDirection::SouthWest,
                    _ => return,
                };
                let _ = self.window.drag_resize_window(dir);
            }
            "shortcut" => {
                let action = v.get("action").and_then(|a| a.as_str()).unwrap_or("");
                self.handle_shortcut(action);
            }
            "autofill:query" => {
                let origin = v.get("origin").and_then(|o| o.as_str()).unwrap_or("");
                self.handle_autofill_query(tab_id, origin);
            }
            "extensions:store_install" => {
                let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if is_store_extension_id(&id) {
                    self.start_store_install(&id, Some(tab_id));
                }
            }
            "video:fs" => {
                // A page element (usually a video) entered/left fullscreen.
                // Hide all chrome so only the video is visible, and restore on exit.
                let on = v.get("on").and_then(|o| o.as_bool()).unwrap_or(false);
                if on != self.video_fs {
                    self.video_fs = on;
                    self.apply_layout_state();
                    self.push_state();
                }
            }
            _ => {}
        }
    }

    /// Change the active tab's zoom by `delta`, clamped to 0.25..=5.0, and apply it to the WebView.
    fn zoom_active(&mut self, delta: f64) {
        let cur = self.tabs.get(self.active).map(|t| t.zoom).unwrap_or(1.0);
        self.zoom_active_to(cur + delta);
    }

    fn zoom_active_to(&mut self, target: f64) {
        let zoom = target.clamp(0.25, 5.0);
        let Some(idx) = self.tab_index(self.tabs.get(self.active).map(|t| t.id).unwrap_or(0)) else {
            return;
        };
        if let Some(wv) = self.tabs[idx].webview.as_ref() {
            let _ = wv.zoom(zoom);
        }
        if let Some(t) = self.tabs.get_mut(idx) {
            if (t.zoom - zoom).abs() < f64::EPSILON {
                return;
            }
            t.zoom = zoom;
            // Remember this level for the site so it comes back next visit.
            // (Compute the host while `t` is borrowed; touch `self` methods after.)
            let host = if self.state.settings.flags.remember_zoom && matches!(t.mode, TabMode::Web) {
                url_utils::host_of(&t.url)
            } else {
                String::new()
            };
            if !host.is_empty() {
                let sites = &mut self.state.settings.zoom_sites;
                if zoom == 1.0 {
                    sites.remove(&host);
                } else {
                    sites.insert(host, zoom);
                }
                if sites.len() > 200 {
                    // Drop the oldest-feeling entries deterministically (alphabetical).
                    let mut keys: Vec<String> = sites.keys().cloned().collect();
                    keys.sort();
                    for k in keys.iter().take(sites.len() - 150) {
                        sites.remove(k);
                    }
                }
                self.zoom_dirty = true;
                self.zoom_due = std::time::Instant::now() + std::time::Duration::from_millis(800);
            }
            self.mark_session_dirty();
            self.push_state();
        }
    }

    fn handle_shortcut(&mut self, action: &str) {
        let active_incognito = self.tabs.get(self.active).map(|t| t.incognito).unwrap_or(false);
        match action {
            "new_tab" => self.new_tab(active_incognito, true),
            "incognito_tab" => self.new_tab(true, true),
            "close_tab" => {
                if let Some(id) = self.tabs.get(self.active).map(|t| t.id) {
                    self.close_tab(id, false);
                }
            }
            "reopen_tab" => self.reopen_closed_tab(),
            "next_tab" => {
                if let Some(next) = self.cycle_mru(true) {
                    self.activate_tab_at(next);
                }
            }
            "prev_tab" => {
                if let Some(next) = self.cycle_mru(false) {
                    self.activate_tab_at(next);
                }
            }
            "focus_omnibox" => {
                let _ = self.chrome.focus();
                self.push_event(json!({"type": "focus-omnibox"}));
            }
            "reload" => self.nav_reload(),
            "back" => self.nav_back(),
            "forward" => self.nav_forward(),
            "devtools" => {
                if let Some(wv) = self.active_webview() {
                    wv.open_devtools();
                }
            }
            "fullscreen" => {
                if self.window.fullscreen().is_some() {
                    self.window.set_fullscreen(None);
                } else {
                    self.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                }
                self.push_state();
            }
            "home" => self.new_tab(false, true),
            "zoom_in" => self.zoom_active(0.1),
            "zoom_out" => self.zoom_active(-0.1),
            "zoom_reset" => self.zoom_active_to(1.0),
            "copy_url" => {
                let url = self.tabs.get(self.active).map(|t| t.url.clone()).unwrap_or_default();
                if !url.is_empty() {
                    platform::set_clipboard_text(&url);
                    self.push_event(json!({"type": "toast", "message": "Copied page URL"}));
                }
            }
            "duplicate_tab" => {
                let active_tab = self.tabs.get(self.active);
                let url = active_tab.map(|t| t.url.clone()).unwrap_or_default();
                let incognito = active_tab.map(|t| t.incognito).unwrap_or(false);
                if is_http(&url) {
                    self.open_web_tab(url, incognito, Some(self.active + 1), false);
                }
            }
            "close_other_tabs" | "close_tabs_to_right" => {
                let ids: Vec<u64> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|&(i, t)| {
                        if action == "close_other_tabs" {
                            i != self.active
                        } else {
                            i > self.active
                        }
                    })
                    .map(|(_, t)| t.id)
                    .collect();
                let count = ids.len();
                for id in ids {
                    self.close_tab(id, true);
                }
                if count > 0 {
                    self.push_event(json!({"type": "toast", "message": format!("Closed {} tabs", count)}));
                }
            }
            "sleep_tab" | "sleep_all_tabs" => {
                if action == "sleep_all_tabs" {
                    let mut count = 0usize;
                    for i in 0..self.tabs.len() {
                        if i == self.active {
                            continue;
                        }
                        if matches!(self.tabs[i].mode, TabMode::Web) && !self.tabs[i].sleeping {
                            self.force_sleep_tab(i);
                            count += 1;
                        }
                    }
                    if count > 0 {
                        self.apply_layout_state();
                        self.push_state();
                        platform::trim_working_set();
                        self.toast(format!("{} tabs put to sleep", count));
                    } else {
                        self.toast("All background tabs are already asleep");
                    }
                } else if let Some(id) = self.tabs.get(self.active).map(|t| t.id) {
                    if let Some(idx) = self.tab_index(id) {
                        self.force_sleep_tab(idx);
                        self.apply_layout_state();
                        self.push_state();
                        platform::trim_working_set();
                        self.toast("Tab put to sleep");
                    }
                }
            }
            "toggle_bookmarks_bar" => {
                self.state.settings.bookmark_bar_visible = !self.state.settings.bookmark_bar_visible;
                let _ = store::save_state(&self.paths, &self.state);
                self.relayout();
                self.push_state();
            }
            "bookmark_page" => {
                self.handle_chrome_ipc(r#"{"cmd":"bookmark:toggle"}"#);
            }
            "open_history" => {
                let at = (self.active + 1).min(self.tabs.len());
                self.open_internal_tab("history", false, Some(at), true, false);
            }
            "open_downloads" => {
                let at = (self.active + 1).min(self.tabs.len());
                self.open_internal_tab("downloads", false, Some(at), true, false);
            }
            "open_bookmarks" => {
                let at = (self.active + 1).min(self.tabs.len());
                self.open_internal_tab("bookmarks", false, Some(at), true, false);
            }
            "open_settings" => {
                let at = (self.active + 1).min(self.tabs.len());
                self.open_internal_tab("settings", false, Some(at), true, false);
            }
            _ => {}
        }
    }

    fn handle_autofill_query(&mut self, tab_id: u64, requested_origin: &str) {
        let Some(idx) = self.tab_index(tab_id) else {
            return;
        };
        let tab = &self.tabs[idx];
        if tab.incognito || tab.mode != TabMode::Web {
            return;
        }
        // Only answer when the tab's live URL matches the origin the page asked about.
        let Some(tab_origin) = url_utils::origin_of(&tab.url) else {
            return;
        };
        if tab_origin != requested_origin {
            return;
        }
        let matches: Vec<Value> = self
            .credentials
            .iter()
            .filter(|c| c.origin == tab_origin)
            .take(5)
            .map(|c| json!({"username": c.username, "password": c.password}))
            .collect();
        let payload = json!({"origin": tab_origin, "matches": matches});
        let Ok(payload_str) = serde_json::to_string(&payload) else {
            return;
        };
        if let Some(wv) = &tab.webview {
            let js = format!(
                "(function(){{ try {{ if (window.__raveAutofill) window.__raveAutofill({payload_str}); }} catch (e) {{}} return 0; }})();"
            );
            let _ = wv.evaluate_script(&js);
        }
    }

    // ---------------------------------------------------------------- migration

    pub fn spawn_import(&mut self) {
        if self.importing {
            return;
        }
        self.importing = true;
        self.import_error = None;
        self.push_state();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let root = migration::default_brave_user_data();
            let result = migration::import_from_brave(&root);
            let _ = proxy.send_event(UserEvent::ImportFinished(result));
        });
    }

    fn finish_import(&mut self, result: Result<ImportBundle, String>) {
        self.importing = false;
        let bundle = match result {
            Ok(b) => b,
            Err(e) => {
                self.import_error = Some(e.clone());
                self.state.last_import_error = Some(e.clone());
                let _ = store::save_state(&self.paths, &self.state);
                self.toast(format!("Brave import: {e}"));
                self.push_state();
                return;
            }
        };
        self.import_error = None;
        self.state.last_import_error = None;

        let ImportBundle {
            mut report,
            bookmarks,
            history,
            credentials,
            cookies,
            prefs,
            ..
        } = bundle;

        // Bookmarks: merge, keeping existing Rave bookmarks and avoiding duplicates.
        let mut added_bookmarks = 0usize;
        for mut b in bookmarks {
            let dup = self
                .bookmarks
                .iter()
                .any(|x| x.url == b.url && (x.title == b.title || x.folder == b.folder));
            if dup {
                continue;
            }
            b.id = self.alloc_bookmark_id();
            self.bookmarks.push(b);
            added_bookmarks += 1;
        }
        let _ = store::save_bookmarks(&self.paths, &self.bookmarks);

        // History: union by URL, keeping the richer record.
        let mut added_history = 0usize;
        {
            let mut by_url: HashMap<String, usize> = self
                .history
                .iter()
                .enumerate()
                .map(|(i, e)| (e.url.clone(), i))
                .collect();
            for h in history {
                if let Some(&i) = by_url.get(&h.url) {
                    let e = &mut self.history[i];
                    if h.last_visit > e.last_visit {
                        e.last_visit = h.last_visit;
                    }
                    if h.visit_count > e.visit_count {
                        e.visit_count = h.visit_count;
                    }
                    let placeholder = title_placeholder_or(&e.url);
                    if (e.title.trim().is_empty() || e.title == placeholder) && !h.title.trim().is_empty() {
                        e.title = h.title;
                    }
                } else {
                    by_url.insert(h.url.clone(), self.history.len());
                    self.history.push(h);
                    added_history += 1;
                }
            }
            self.sort_and_index_history();
            if self.history.len() > MAX_HISTORY {
                self.history.truncate(MAX_HISTORY);
                self.history_lower.truncate(MAX_HISTORY);
            }
        }
        let _ = store::save_history(&self.paths, &self.history);

        // Saved passwords: merge into the DPAPI-protected vault.
        let mut added_logins = 0usize;
        if !credentials.is_empty() {
            let mut draft = self.credentials.clone();
            for mut c in credentials {
                if let Some(existing) = draft
                    .iter_mut()
                    .find(|x| x.origin.eq_ignore_ascii_case(&c.origin) && x.username == c.username)
                {
                    existing.password = c.password;
                } else {
                    c.id = self.alloc_credential_id();
                    draft.push(c);
                    added_logins += 1;
                }
            }
            match store::save_vault(&self.paths, &draft) {
                Ok(()) => self.credentials = draft,
                Err(e) => self.toast(format!("Imported passwords could not be saved: {e}")),
            }
        }

        // Cookies: apply through the shared WebView2 cookie store.
        let now = util::now_unix();
        let mut applied = 0usize;
        let mut failed = 0usize;
        for c in &cookies {
            match self.apply_cookie(c, now) {
                Ok(()) => applied += 1,
                Err(_) => failed += 1,
            }
        }
        let requested_cookies = report.counts.cookies;
        report.counts.cookies = applied;
        report.counts.cookies_failed = report.counts.cookies_failed.saturating_add(failed);
        if requested_cookies > 0 && failed > 0 {
            report.warnings.push(format!(
                "{failed} of {requested_cookies} cookies could not be applied to Rave's session."
            ));
        }

        // Apply a few harmless browsing preferences once.
        if !self.state.prefs_applied {
            if let Some(b) = prefs.bookmark_bar_visible {
                self.state.settings.bookmark_bar_visible = b;
            }
            if let Some(r) = prefs.restore_tabs {
                self.state.settings.restore_tabs = r;
            }
            self.state.prefs_applied = true;
        }

        // Extensions: copy unpacked extension folders from Brave so they load at next start.
        let (ext_copied, ext_warnings) =
            migration::import_extensions(Path::new(&report.source), &report.profile, &self.paths.extensions);
        report.counts.extensions = ext_copied;
        report.warnings.extend(ext_warnings);
        if ext_copied > 0 {
            report.warnings.push(format!(
                "{ext_copied} extension folder{} copied from Brave. Restart Rave to load them; some extensions may need more WebView2 support.",
                if ext_copied == 1 { " was" } else { "s were" }
            ));
        }
        self.extensions = migration::list_extensions(&self.paths.extensions, &self.paths.extensions_disabled);

        self.state.migration = Some(report);
        self.state.imported_once = true;
        self.state.settings.migration_banner_dismissed = false;
        self.sync_flags();
        let _ = store::save_state(&self.paths, &self.state);
        self.relayout();

        if added_bookmarks == 0 && added_history == 0 && added_logins == 0 && ext_copied == 0 {
            self.toast("Brave data checked. Everything is already up to date");
        } else {
            self.toast(format!(
                "Brave data imported  ·  {added_bookmarks} bookmarks · {added_history} history · {added_logins} passwords · {ext_copied} extensions"
            ));
        }
        self.push_state();
    }

    fn apply_cookie(&self, c: &ImportedCookie, now: i64) -> Result<(), String> {
        use cookie::{Cookie, SameSite};
        let mut b = Cookie::build((c.name.clone(), c.value.clone()))
            .domain(c.host_key.clone())
            .path(if c.path.is_empty() { "/".to_string() } else { c.path.clone() })
            .secure(c.secure)
            .http_only(c.http_only);
        if let Some(exp) = c.expires {
            if exp <= now {
                return Err("expired".to_string());
            }
            b = b.max_age(cookie::time::Duration::seconds((exp - now).max(1)));
        }
        // Chromium's samesite column: -1 unspecified, 0=None, 1=Lax, 2=Strict.
        // SameSite=None without Secure would be rejected by Chromium, so treat it as Lax.
        match c.same_site {
            0 if c.secure => b = b.same_site(SameSite::None),
            0 => b = b.same_site(SameSite::Lax),
            1 => b = b.same_site(SameSite::Lax),
            2 => b = b.same_site(SameSite::Strict),
            _ => {}
        }
        let cookie = b.build();
        self.chrome.set_cookie(&cookie).map_err(|e| format!("{e}"))
    }

    // ---------------------------------------------------------------- persistence & UI pushes

    pub fn save_session(&mut self) {
        let mut tabs = Vec::new();
        let mut active = 0usize;
        for (i, t) in self.tabs.iter().enumerate() {
            if t.incognito {
                continue;
            }
            let url = match &t.mode {
                TabMode::Internal(view) => util::internal_url(view),
                TabMode::Web => t.url.clone(),
            };
            if !matches!(t.mode, TabMode::Internal(_)) && !is_web_loadable(&url) {
                continue;
            }
            if i == self.active {
                active = tabs.len();
            }
            tabs.push(SessionTab { url, title: t.title.clone(), zoom: t.zoom });
        }
        let session = SessionFile { tabs, active };
        // Serialize here and skip the disk write when nothing changed: session.json is
        // saved on every navigation and title event.
        let Ok(bytes) = serde_json::to_vec(&session) else {
            return;
        };
        if bytes == self.last_session {
            return;
        }
        if store::atomic_write(&self.paths.session_file(), &bytes).is_ok() {
            self.last_session = bytes;
        }
    }

    pub fn show_window(&self) {
        self.bench_log(&format!("window_shown_ms={}", util::ms_since_start()));
        self.window.set_visible(true);
        self.window.set_focus();
        if let Some(wv) = self.active_webview() {
            let _ = wv.focus();
        } else {
            let _ = self.chrome.focus();
        }
    }

    pub fn shutdown(&mut self) {
        // Flush every debounce immediately on exit.
        self.save_session();
        let _ = store::save_state(&self.paths, &self.state);
        let _ = store::save_bookmarks(&self.paths, &self.bookmarks);
        self.history_dirty = false;
        let _ = store::save_history(&self.paths, &self.history);
    }

    fn push_event(&self, value: Value) {
        if !self.ui_ready {
            return;
        }
        let Ok(json) = serde_json::to_string(&value) else {
            return;
        };
        let js = format!("(function(){{ try {{ if (window.rave) window.rave.event({json}); }} catch (e) {{}} return 0; }})();");
        let _ = self.chrome.evaluate_script(&js);
    }

    fn toast(&mut self, message: impl Into<String>) {
        let message = message.into();
        if !self.ui_ready {
            self.pending_toasts.push(message);
            return;
        }
        self.push_event(json!({"type": "toast", "message": message}));
    }

    fn push_state(&mut self) {
        if !self.ui_ready {
            return;
        }
        // Lazy history indexing: guarantee the top-sites grid on the new tab page is
        // built exactly when that page is on screen, whatever path got us here.
        let newtab_visible = matches!(
            self.tabs.get(self.active),
            Some(t) if matches!(&t.mode, TabMode::Internal(v) if v == "newtab")
        );
        if newtab_visible && !self.history_indexed {
            self.ensure_history_indexed();
        }
        let state = self.build_ui_state();
        let Ok(json) = serde_json::to_string(&state) else {
            return;
        };
        // Page events (start, title, finish) push the same state several times; send it
        // to the UI only when something really changed.
        if json.as_bytes() == self.last_state_json.as_slice() {
            return;
        }
        self.last_state_json = json.as_bytes().to_vec();
        let js = format!(
            "(function(){{ try {{ if (window.rave) window.rave.onState({json}); }} catch (e) {{}} return 0; }})();"
        );
        let _ = self.chrome.evaluate_script(&js);
    }

    fn build_ui_state(&self) -> UiState {
        let active_tab = self.tabs.get(self.active);
        let active_view = active_tab.and_then(|t| match &t.mode {
            TabMode::Internal(v) => Some(v.clone()),
            TabMode::Web => None,
        });
        let tabs: Vec<TabUi> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| match &t.mode {
                TabMode::Internal(view) => TabUi {
                    id: t.id,
                    title: util::internal_title(view).to_string(),
                    url: util::internal_url(view),
                    internal: Some(view.clone()),
                    loading: false,
                    incognito: t.incognito,
                    can_back: false,
                    can_forward: false,
                    active: i == self.active,
                    letter: "R".to_string(),
                    hue: 262,
                    sleeping: false,
                    zoom: 1.0,
                    blocked: 0,
                },
                TabMode::Web => TabUi {
                    id: t.id,
                    title: t.title.clone(),
                    url: t.url.clone(),
                    internal: None,
                    loading: t.loading,
                    incognito: t.incognito,
                    can_back: t.can_back,
                    can_forward: t.can_forward,
                    active: i == self.active,
                    letter: util::letter_for(&t.title, &t.url),
                    hue: util::hue_for(&t.url),
                    sleeping: t.sleeping,
                    zoom: t.zoom,
                    blocked: t.blocked.load(Ordering::Relaxed),
                },
            })
            .collect();
        let is_web = matches!(active_tab.map(|t| &t.mode), Some(TabMode::Web));
        let active_url = match active_tab.map(|t| &t.mode) {
            Some(TabMode::Internal(v)) => util::internal_url(v),
            _ => active_tab.map(|t| t.url.clone()).unwrap_or_default(),
        };
        let current_host = if is_web { url_utils::host_of(&active_url) } else { String::new() };
        let adblock_off_sites = self.state.adblock_disabled_sites.clone();
        let adblock_site_on = self.state.settings.shields_enabled
            && self.state.settings.adblock_enabled
            && !current_host.is_empty()
            && !adblock_off_sites.iter().any(|h| *h == current_host);
        let active_title = active_tab
            .map(|t| match &t.mode {
                TabMode::Internal(v) => util::internal_title(v).to_string(),
                TabMode::Web => t.title.clone(),
            })
            .unwrap_or_else(|| "New Tab".to_string());
        UiState {
            tabs,
            active_tab_id: active_tab.map(|t| t.id).unwrap_or(0),
            view: active_view,
            is_web,
            active_url,
            active_title,
            active_incognito: active_tab.map(|t| t.incognito).unwrap_or(false),
            can_back: active_tab.map(|t| t.can_back).unwrap_or(false) && is_web,
            can_forward: active_tab.map(|t| t.can_forward).unwrap_or(false) && is_web,
            loading: active_tab.map(|t| t.loading).unwrap_or(false) && is_web,
            settings: self.state.settings.clone(),
            bar_bookmarks: self.bookmarks.iter().filter(|b| b.in_bar).cloned().collect(),
            bookmarks: self.bookmarks.clone(),
            top_sites: self.top_sites.clone(),
            migration: self.state.migration.clone(),
            downloads: self.state.downloads.clone(),
            passwords: self.credentials.iter().map(|c| c.info()).collect(),
            history_count: self.history.len(),
            is_maximized: self.window.is_maximized(),
            is_fullscreen: self.window.fullscreen().is_some(),
            platform: "Windows",
            version: APP_VERSION,
            webview_major: self.webview_major,
            restart_required: self.restart_required,
            importing: self.importing,
            incognito_count: self.tabs.iter().filter(|t| t.incognito).count(),
            import_error: self.import_error.clone(),
            webview_version: self.webview_version.clone(),
            extensions: self.extensions.clone(),
            adblock_lists: self.adblock.list_count(),
            current_host,
            adblock_site_on,
            adblock_off_sites,
            update_available: self.update_available.clone(),
            active_blocked: active_tab
                .map(|t| if matches!(t.mode, TabMode::Web) { t.blocked.load(Ordering::Relaxed) } else { 0 })
                .unwrap_or(0),
        }
    }

    // ---------------------------------------------------------------- event dispatch

    pub fn handle_event(&mut self, event: UserEvent) {
        match event {
            UserEvent::ChromeIpc(body) => self.handle_chrome_ipc(&body),
            UserEvent::ContentIpc { tab_id, uri, body } => self.handle_content_ipc(tab_id, &uri, &body),
            UserEvent::NavStarted { tab_id, url } => self.on_nav_started(tab_id, url),
            UserEvent::NavFinished { tab_id, url } => self.on_nav_finished(tab_id, url),
            UserEvent::TitleChanged { tab_id, title } => self.on_title_changed(tab_id, title),
            UserEvent::NewWindowUrl { from_tab, url } => self.on_new_window_url(from_tab, url),
            UserEvent::OpenInternalFromWeb { view } => {
                let at = (self.active + 1).min(self.tabs.len());
                self.open_internal_tab(&view, false, Some(at), true, false);
            }
            UserEvent::StripReload { tab_id, url } => self.on_strip_reload(tab_id, url),
            UserEvent::ExternalUrl(url) => {
                platform::open_url_external(&url);
            }
            UserEvent::DownloadStarted { url, filename, path } => {
                self.on_download_started(url, filename, path)
            }
            UserEvent::DownloadDone { url, path, success } => {
                self.on_download_done(url, path, success)
            }
            UserEvent::ParallelDone { url, path, success } => {
                self.finish_download(url, path, success)
            }
            UserEvent::ImportFinished(result) => self.finish_import(result),
            UserEvent::ExtensionInstalled { id, name, tab_id, ok, error } => {
                self.on_extension_installed(id, name, tab_id, ok, error)
            }
            UserEvent::UpdateChecked { result, manual } => self.on_update_checked(result, manual),
            UserEvent::CosmeticReady { tab_id, url, script } => {
                let Some(script) = script else {
                    return;
                };
                let Some(idx) = self.tab_index(tab_id) else {
                    return;
                };
                // Apply only when the tab still shows the page the script was built for.
                let tab = &self.tabs[idx];
                if tab.url == url {
                    if let Some(wv) = &tab.webview {
                        let _ = wv.evaluate_script(&script);
                    }
                }
            }
        }
    }
}

// -------------------------------------------------------------------- free helpers

/// Append a timing line to <root>/bench.log when RAVE_BENCH is set. Used by the
/// benchmark scripts; it does nothing in normal use.
fn bench_log_root(root: &Path, msg: &str) {
    if std::env::var_os("RAVE_BENCH").is_none() {
        return;
    }
    use std::io::Write;
    use std::sync::Mutex;
    // Open bench.log once per process and keep the handle: the startup path logs
    // ~10 timing lines, and a fresh create/append/close per line used to add disk
    // I/O right in front of the UI-ready measurement.
    static BENCH_LOG: Mutex<Option<(PathBuf, std::fs::File)>> = Mutex::new(None);
    let mut guard = BENCH_LOG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_root, f)) = guard.as_mut() {
        if cached_root == root {
            let _ = writeln!(f, "{msg}");
            let _ = f.flush();
            return;
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("bench.log"))
    {
        let _ = writeln!(f, "{msg}");
        let _ = f.flush();
        *guard = Some((root.to_path_buf(), f));
    }
}

fn full_rect(w: f64, h: f64) -> Rect {
    Rect {
        position: wdpi::LogicalPosition::new(0.0, 0.0).into(),
        size: wdpi::LogicalSize::new(w, h).into(),
    }
}

fn content_rect(w: f64, h: f64, chrome_h: f64) -> Rect {
    Rect {
        position: wdpi::LogicalPosition::new(0.0, chrome_h).into(),
        size: wdpi::LogicalSize::new(w, (h - chrome_h).max(1.0)).into(),
    }
}

fn title_placeholder_or(url: &str) -> String {
    if url.eq_ignore_ascii_case("about:blank") {
        "about:blank".to_string()
    } else {
        util::title_placeholder(url)
    }
}

fn title_for_url(url: &str) -> String {
    title_placeholder_or(url)
}

/// Host part of a Referer header, without parsing the URL or allocating.
fn referer_host(referer: &str) -> &str {
    let Some((_, rest)) = referer.split_once("://") else {
        return "";
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let mut host = &rest[..end];
    if let Some((_, after)) = host.rsplit_once('@') {
        host = after;
    }
    if host.starts_with('[') {
        return match host.find(']') {
            Some(i) => &host[..=i],
            None => host,
        };
    }
    match host.rfind(':') {
        Some(i) if host[i + 1..].bytes().all(|b| b.is_ascii_digit()) => &host[..i],
        _ => host,
    }
}

fn is_http(url: &str) -> bool {
    matches!(Url::parse(url).map(|u| u.scheme().to_string()).as_deref(), Ok("http") | Ok("https"))
}

fn is_web_loadable(url: &str) -> bool {
    if url.eq_ignore_ascii_case("about:blank") {
        return true;
    }
    is_http(url)
}

fn normalize_bookmark_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Enter a web address first".to_string());
    }
    let candidate = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    match Url::parse(&candidate) {
        Ok(u) if u.scheme() == "http" || u.scheme() == "https" => {
            if u.host_str().is_some() {
                Ok(u.to_string())
            } else {
                Err("That doesn't look like a web address".to_string())
            }
        }
        _ => Err("Only http and https web addresses can be bookmarked".to_string()),
    }
}

fn normalize_origin(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Enter the website this login belongs to".to_string());
    }
    let candidate = if raw.contains("://") { raw.to_string() } else { format!("https://{raw}") };
    match Url::parse(&candidate).ok().and_then(|u| url_utils::origin_of(u.as_str())) {
        Some(o) => Ok(o),
        None => Err("That doesn't look like a website address".to_string()),
    }
}

fn rect_lists_equal(a: &[OverlayRect], b: &[OverlayRect]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(x, y)| {
        (x.left - y.left).abs() < 0.5
            && (x.top - y.top).abs() < 0.5
            && (x.right - y.right).abs() < 0.5
            && (x.bottom - y.bottom).abs() < 0.5
    })
}

/// Lower-case host name for a per-site ad-block exception. Accepts a bare host or a URL.
fn normalize_site_host(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let candidate = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let host = Url::parse(&candidate)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .unwrap_or_default();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    if host.is_empty()
        || host.len() > 253
        || !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
    {
        return String::new();
    }
    host
}

fn valid_extension_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id != "."
        && id != ".."
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_store_extension_id(id: &str) -> bool {
    id.len() == 32 && id.chars().all(|c| ('a'..='p').contains(&c))
}

/// Find a 32-letter Chrome Web Store id inside a store link or a bare id.
fn store_extension_id(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if is_store_extension_id(raw) {
        return Some(raw.to_string());
    }
    let bytes = raw.as_bytes();
    if bytes.len() < 32 {
        return None;
    }
    for start in 0..=(bytes.len() - 32) {
        let ok_chars = bytes[start..start + 32]
            .iter()
            .all(|b| (b'a'..=b'p').contains(b));
        if !ok_chars {
            continue;
        }
        let before_ok = start == 0 || !(b'a'..=b'p').contains(&bytes[start - 1]);
        let after = start + 32;
        let after_ok = after == bytes.len() || !(b'a'..=b'p').contains(&bytes[after]);
        if before_ok && after_ok {
            return Some(raw[start..after].to_string());
        }
    }
    None
}

/// Chrome extension id: first 16 bytes of SHA-256 over the manifest `key`, mapped to a-p.
/// Falls back to a safe folder-name id for unpacked extensions without a key.
fn extension_id_for(manifest: &Value, fallback: &str) -> String {
    if let Some(key) = manifest.get("key").and_then(|k| k.as_str()) {
        use base64::Engine;
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(key.trim()) {
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(&bytes);
            let mut id = String::new();
            for b in digest.iter().take(16) {
                id.push((b'a' + (b >> 4)) as char);
                id.push((b'a' + (b & 0x0f)) as char);
            }
            if is_store_extension_id(&id) {
                return id;
            }
        }
    }
    let cleaned: String = fallback
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let cleaned = cleaned.trim_matches('_').to_string();
    if cleaned.is_empty() {
        "extension".to_string()
    } else {
        cleaned.chars().take(48).collect()
    }
}

fn extension_name(manifest: &Value, fallback: &str) -> String {
    let raw = manifest.get("name").and_then(|x| x.as_str()).unwrap_or("").trim();
    if raw.is_empty() || raw.starts_with("__MSG_") {
        fallback.to_string()
    } else {
        raw.chars().take(60).collect()
    }
}

/// Strip the CRX header from a Chrome extension package and return the zip bytes.
fn crx_payload(bytes: &[u8]) -> Result<&[u8], String> {
    if !bytes.starts_with(b"Cr24") {
        return Ok(bytes);
    }
    if bytes.len() < 12 {
        return Err("The file is not a valid extension package".to_string());
    }
    let u32_at = |i: usize| -> usize {
        u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize
    };
    let start = match u32_at(4) {
        3 => 12usize
            .checked_add(u32_at(8))
            .ok_or_else(|| "The extension package is too large".to_string())?,
        2 => {
            if bytes.len() < 16 {
                return Err("The file is not a valid extension package".to_string());
            }
            16usize
                .checked_add(u32_at(8))
                .and_then(|v| v.checked_add(u32_at(12)))
                .ok_or_else(|| "The extension package is too large".to_string())?
        }
        _ => return Err("Unsupported extension package version".to_string()),
    };
    bytes
        .get(start..)
        .ok_or_else(|| "The extension package is incomplete".to_string())
}

fn extract_zip_bytes(bytes: &[u8], dest: &Path) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|_| "The file is not a valid .zip or .crx archive".to_string())?;
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let Some(name) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let out = dest.join(&name);
        if entry.is_dir() {
            let _ = std::fs::create_dir_all(&out);
            continue;
        }
        if let Some(parent) = out.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut f = std::fs::File::create(&out).map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut f).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Download a Chrome Web Store extension (CRX with its zip inside) and unpack it into Rave.
fn download_store_extension(id: &str, root: &Path, ext_dir: &Path) -> Result<String, String> {
    if !is_store_extension_id(id) {
        return Err("invalid extension id".to_string());
    }
    let url = format!(
        "https://clients2.google.com/service/update2/crx?response=redirect&prodversion=140.0.0.0&acceptformat=crx2,crx3&x=id%3D{id}%26uc"
    );
    let crx = platform::http_get(&url, 60_000).map_err(|e| format!("download failed: {e}"))?;
    if crx.len() < 100 {
        return Err("the store sent an empty file".to_string());
    }
    let zip_bytes = crx_payload(&crx)?;
    let tmp_root = root.join("tmp");
    let _ = std::fs::create_dir_all(&tmp_root);
    let tmp = tmp_root.join(format!("store-{id}"));
    let _ = std::fs::remove_dir_all(&tmp);
    if let Err(e) = extract_zip_bytes(zip_bytes, &tmp) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let manifest_dir = if tmp.join("manifest.json").is_file() {
        tmp.clone()
    } else {
        std::fs::read_dir(&tmp)
            .ok()
            .and_then(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .find(|p| p.is_dir() && p.join("manifest.json").is_file())
            })
            .unwrap_or_else(|| tmp.clone())
    };
    let manifest_text = match std::fs::read_to_string(manifest_dir.join("manifest.json")) {
        Ok(t) => t,
        Err(_) => {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err("the package has no manifest.json".to_string());
        }
    };
    let manifest: Value = match serde_json::from_str(&manifest_text) {
        Ok(v) => v,
        Err(_) => {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err("manifest.json is not valid JSON".to_string());
        }
    };
    let target = ext_dir.join(id);
    if target.exists() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err("This extension is already installed in Rave".to_string());
    }
    let _ = std::fs::create_dir_all(ext_dir);
    if std::fs::rename(&manifest_dir, &target).is_err() {
        if let Err(e) = migration::copy_dir_all(&manifest_dir, &target) {
            let _ = std::fs::remove_dir_all(&tmp);
            let _ = std::fs::remove_dir_all(&target);
            return Err(format!("could not copy files: {e}"));
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(extension_name(&manifest, id))
}

fn arg_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

fn arg_u64(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(|x| x.as_u64())
}

fn arg_bool(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(|x| x.as_bool())
}

fn pretty_url_short(raw: &str) -> String {
    let Ok(u) = Url::parse(raw) else {
        return util::short_path(raw, 84);
    };
    let host = u.host_str().unwrap_or("").strip_prefix("www.").unwrap_or(u.host_str().unwrap_or(""));
    let mut s = String::from(host);
    let path = u.path();
    if path != "/" && !path.is_empty() {
        s.push_str(path);
    }
    if let Some(q) = u.query() {
        if !q.is_empty() {
            s.push('?');
            s.push_str(q);
        }
    }
    util::short_path(&s, 84)
}

fn match_score(title_lower: &str, url_lower: &str, tokens: &[&str]) -> Option<i32> {
    if tokens.is_empty() {
        return None;
    }
    for t in tokens {
        if !title_lower.contains(t) && !url_lower.contains(t) {
            return None;
        }
    }
    let host = url_lower
        .split("://")
        .nth(1)
        .unwrap_or(url_lower)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim_start_matches("www.");
    let mut score = 8i32;
    for t in tokens {
        if title_lower.starts_with(t) {
            score += 30;
        } else if title_lower.contains(t) {
            score += 14;
        }
        if host.starts_with(t) {
            score += 24;
        } else if url_lower.contains(t) {
            score += 6;
        }
    }
    if title_lower == tokens.join(" ") {
        score += 40;
    }
    Some(score)
}

fn guess_download_name(url: &str) -> String {
    if let Ok(u) = Url::parse(url) {
        if let Some(seg) = u.path_segments().and_then(|mut s| s.next_back()) {
            let seg = seg.trim();
            if !seg.is_empty() {
                return util::sanitize_filename(seg);
            }
        }
        if let Some(host) = u.host_str() {
            if !host.is_empty() {
                return util::sanitize_filename(host);
            }
        }
    }
    "download".to_string()
}

fn unique_download_path(dir: &Path, raw_name: &str) -> (String, PathBuf) {
    let _ = std::fs::create_dir_all(dir);
    let safe = util::sanitize_filename(raw_name);
    let as_path = Path::new(&safe);
    let stem = as_path.file_stem().and_then(|s| s.to_str()).unwrap_or("download").to_string();
    let ext = as_path.extension().and_then(|s| s.to_str()).map(|s| s.to_string());
    for n in 0..5000u32 {
        let name = if n == 0 {
            safe.clone()
        } else if let Some(ext) = &ext {
            format!("{stem} ({n}).{ext}")
        } else {
            format!("{stem} ({n})")
        };
        let candidate = dir.join(&name);
        if !candidate.exists() {
            return (name, candidate);
        }
    }
    let name = format!("{stem} ({})", util::now_unix());
    let candidate = dir.join(&name);
    (name, candidate)
}

fn chrome_html() -> String {
    let template = include_str!("../ui/index.html");
    let css = include_str!("../ui/app.css");
    let js = include_str!("../ui/app.js");
    template
        .replacen("/*__RAVE_CSS__*/", css, 1)
        .replacen("/*__RAVE_JS__*/", js, 1)
}
