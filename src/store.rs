use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::crypto::{protect_vault, unprotect_vault};
use crate::model::{
    Bookmark, ClosedTab, Credential, DownloadEntry, HistoryEntry, MigrationReport, SessionFile,
    Settings,
};

pub struct AppPaths {
    pub root: PathBuf,
    pub webview: PathBuf,
    pub downloads: PathBuf,
    pub extensions: PathBuf,
    /// Extensions the user turned off. Kept apart so WebView2 does not load them.
    pub extensions_disabled: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Self {
        let root = env::var_os("RAVE_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                env::var_os("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("Rave")
            });
        let home = env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.clone());
        let downloads = home.join("Downloads");
        let downloads = if downloads.is_dir() {
            downloads
        } else {
            root.join("Downloads")
        };
        let extensions = root.join("extensions");
        let extensions_disabled = root.join("extensions-disabled");
        Self {
            webview: root.join("webview2"),
            root,
            downloads,
            extensions,
            extensions_disabled,
        }
    }

    pub fn ensure(&self) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("Could not create {}: {e}", self.root.display()))?;
        fs::create_dir_all(&self.webview)
            .map_err(|e| format!("Could not create {}: {e}", self.webview.display()))?;
        fs::create_dir_all(&self.downloads)
            .map_err(|e| format!("Could not create {}: {e}", self.downloads.display()))?;
        fs::create_dir_all(&self.extensions)
            .map_err(|e| format!("Could not create {}: {e}", self.extensions.display()))?;
        fs::create_dir_all(&self.extensions_disabled)
            .map_err(|e| format!("Could not create {}: {e}", self.extensions_disabled.display()))?;
        Ok(())
    }

    pub fn state_file(&self) -> PathBuf {
        self.root.join("state.json")
    }
    pub fn session_file(&self) -> PathBuf {
        self.root.join("session.json")
    }
    pub fn bookmarks_file(&self) -> PathBuf {
        self.root.join("bookmarks.json")
    }
    pub fn history_file(&self) -> PathBuf {
        self.root.join("history.json")
    }
    pub fn vault_file(&self) -> PathBuf {
        self.root.join("vault.dat")
    }
}

#[derive(Clone, Debug, Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct PersistentState {
    pub settings: Settings,
    pub migration: Option<MigrationReport>,
    pub imported_once: bool,
    pub prefs_applied: bool,
    pub last_import_error: Option<String>,
    pub downloads: Vec<DownloadEntry>,
    pub closed_tabs: Vec<ClosedTab>,
    pub next_download_id: u64,
    pub next_credential_id: u64,
    /// Hosts where the ad blocker is turned off for that site only.
    #[serde(default)]
    pub adblock_disabled_sites: Vec<String>,
    /// True after the default engine and Memory Saver delay were migrated once.
    #[serde(default)]
    pub defaults_migrated: bool,
    /// True after the user finished or skipped the first-run setup wizard.
    #[serde(default)]
    pub setup_done: bool,
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("dat")
    ));
    fs::write(&tmp, bytes).map_err(|e| format!("Could not write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Could not save {}: {e}", path.display())
    })
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|e| format!("Could not encode JSON: {e}"))?;
    atomic_write(path, &bytes)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn load_state(paths: &AppPaths) -> PersistentState {
    let mut state: PersistentState = read_json(&paths.state_file()).unwrap_or_default();
    // One-time fixes for profiles created before Brave became the default engine
    // and before Memory Saver got its shorter delay.
    if !state.defaults_migrated {
        if state.settings.search_engine == "exa" {
            state.settings.search_engine = "brave".to_string();
        }
        if state.settings.flags.memory_saver_minutes == 5 {
            state.settings.flags.memory_saver_minutes = 1;
        }
        state.defaults_migrated = true;
        let _ = save_state(paths, &state);
    }
    // A download that is still marked in progress from a previous run was cut short
    // when Rave closed, so show it as failed instead of stuck on "Downloading".
    let mut stale_download = false;
    for d in state.downloads.iter_mut() {
        if d.status == "in_progress" {
            d.status = "failed".to_string();
            stale_download = true;
        }
    }
    if stale_download {
        let _ = save_state(paths, &state);
    }
    // Sanitize any unknown search engine id, invalid custom engines and flags.
    state.settings.sanitize();
    if state.next_download_id == 0 {
        state.next_download_id = state
            .downloads
            .iter()
            .map(|d| d.id)
            .max()
            .unwrap_or(0)
            .max(1000)
            + 1;
    }
    if state.closed_tabs.len() > 25 {
        let keep = state.closed_tabs.len() - 25;
        state.closed_tabs.drain(0..keep);
    }
    state
}

pub fn save_state(paths: &AppPaths, state: &PersistentState) -> Result<(), String> {
    write_json(&paths.state_file(), state)
}

pub fn load_bookmarks(paths: &AppPaths) -> Vec<Bookmark> {
    read_json(&paths.bookmarks_file()).unwrap_or_default()
}

pub fn save_bookmarks(paths: &AppPaths, bookmarks: &[Bookmark]) -> Result<(), String> {
    write_json(&paths.bookmarks_file(), &bookmarks)
}

pub fn load_history(paths: &AppPaths) -> Vec<HistoryEntry> {
    read_json(&paths.history_file()).unwrap_or_default()
}

pub fn save_history(paths: &AppPaths, history: &[HistoryEntry]) -> Result<(), String> {
    write_json(&paths.history_file(), &history)
}

pub fn load_session(paths: &AppPaths) -> SessionFile {
    read_json(&paths.session_file()).unwrap_or_default()
}

pub fn save_session(paths: &AppPaths, session: &SessionFile) -> Result<(), String> {
    // Keep the file compact: it is written often.
    let bytes = serde_json::to_vec(session).map_err(|e| format!("Could not encode session: {e}"))?;
    atomic_write(&paths.session_file(), &bytes)
}

pub fn load_vault(paths: &AppPaths) -> Result<Vec<Credential>, String> {
    let path = paths.vault_file();
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let blob = fs::read(&path).map_err(|e| format!("Could not read the vault: {e}"))?;
    if blob.is_empty() {
        return Ok(Vec::new());
    }
    let plain = unprotect_vault(&blob)
        .map_err(|e| format!("Saved passwords could not be unlocked: {e}"))?;
    // Ensure the plaintext buffer is wiped after parsing.
    let mut plain = plain;
    let parsed: Result<Vec<Credential>, _> = serde_json::from_slice(&plain);
    plain.fill(0);
    parsed.map_err(|e| format!("Saved passwords file is invalid: {e}"))
}

pub fn save_vault(paths: &AppPaths, credentials: &[Credential]) -> Result<(), String> {
    let mut plain = serde_json::to_vec(credentials)
        .map_err(|e| format!("Could not encode saved passwords: {e}"))?;
    let protected = protect_vault(&plain);
    plain.fill(0);
    let blob = protected?;
    atomic_write(&paths.vault_file(), &blob)
}
