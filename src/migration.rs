use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value as Json;

use crate::crypto::{brave_os_crypt_key, decrypt_os_crypt};
use crate::model::{
    Bookmark, Credential, ExtensionInfo, HistoryEntry, ImportBundle, ImportedCookie, ImportedPrefs,
    MigrationCounts, MigrationReport,
};
use crate::sqlite::{Connection, Value as SqlValue};
use crate::url_utils::origin_of;
use crate::util::{chrome_time_to_unix, fnv1a64, host_label, now_unix, title_placeholder};

/// Default stable Brave profile root. Can be overridden with RAVE_BRAVE_USER_DATA.
pub fn default_brave_user_data() -> PathBuf {
    if let Ok(p) = std::env::var("RAVE_BRAVE_USER_DATA") {
        return PathBuf::from(p);
    }
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    local.join("BraveSoftware").join("Brave-Browser").join("User Data")
}

/// Normalize anything the user might drop in the env var (profile dir, root dir, or exe dir).
pub fn normalize_brave_root(path: &Path) -> PathBuf {
    if path.join("Local State").is_file() {
        return path.to_path_buf();
    }
    if path.file_name().and_then(|n| n.to_str()) == Some("Default") {
        if let Some(parent) = path.parent() {
            if parent.join("Local State").is_file() {
                return parent.to_path_buf();
            }
        }
    }
    path.to_path_buf()
}

fn read_local_state(user_data: &Path) -> Result<String, String> {
    let p = user_data.join("Local State");
    fs::read_to_string(&p).map_err(|e| format!("Brave Local State not found at {}: {e}", p.display()))
}

/// Pick the profile Brave used last, falling back to Default and then the first profile.
pub fn pick_brave_profile(user_data: &Path, local_state_json: &str) -> (String, PathBuf) {
    let state: Option<Json> = serde_json::from_str(local_state_json).ok();
    let mut chosen = state
        .as_ref()
        .and_then(|s| s.pointer("/profile/last_used"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    if chosen.is_none() {
        if let Some(info) = state
            .as_ref()
            .and_then(|s| s.pointer("/profile/info_cache"))
            .and_then(|v| v.as_object())
        {
            let mut keys: Vec<String> = info.keys().cloned().collect();
            keys.sort();
            chosen = keys
                .iter()
                .find(|k| k.as_str() == "Default" || k.starts_with("Profile "))
                .cloned()
                .or_else(|| keys.into_iter().next());
        }
    }
    let name = chosen.unwrap_or_else(|| "Default".to_string());
    let mut dir = user_data.join(&name);
    if !dir.is_dir() {
        let fallback = user_data.join("Default");
        if fallback.is_dir() {
            return ("Default".to_string(), fallback);
        }
        dir = fallback;
    }
    (name, dir)
}

struct ImportScratch {
    dir: PathBuf,
}

impl ImportScratch {
    fn new() -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("rave-import-{}-{stamp}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        Self { dir }
    }
}

impl Drop for ImportScratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn copy_retry(src: &Path, dst: &Path) -> Result<u64, String> {
    let mut last = String::new();
    for attempt in 0..4 {
        match fs::copy(src, dst) {
            Ok(n) => return Ok(n),
            Err(e) => {
                last = e.to_string();
                if attempt < 3 {
                    std::thread::sleep(Duration::from_millis(70));
                }
            }
        }
    }
    Err(last)
}

fn sidecar(src: &Path, suffix: &str) -> PathBuf {
    let mut base = src.as_os_str().to_os_string();
    base.push(suffix);
    PathBuf::from(base)
}

/// Copy a live Chromium SQLite database (plus journals) into a private scratch folder so
/// the source profile is never opened for writing and cannot change underneath us.
fn snapshot_db(profile_dir: &Path, relative: &str, scratch: &ImportScratch, tag: &str) -> Result<PathBuf, String> {
    let src = profile_dir.join(relative);
    if !src.is_file() {
        return Err(format!("{relative} not found"));
    }
    let out_dir = scratch.dir.join(tag);
    fs::create_dir_all(&out_dir).map_err(|e| format!("Could not create import scratch dir: {e}"))?;
    let file_name = src
        .file_name()
        .ok_or_else(|| "Invalid database path".to_string())?
        .to_os_string();
    let dst = out_dir.join(&file_name);
    copy_retry(&src, &dst).map_err(|e| format!("{e} (close Brave completely and retry)"))?;
    // Journals are best-effort: a missing or briefly locked journal is not fatal.
    for suffix in ["-wal", "-shm", "-journal"] {
        let side = sidecar(&src, suffix);
        if side.is_file() {
            let dst_side = sidecar(&dst, suffix);
            let _ = fs::copy(&side, &dst_side);
        }
    }
    Ok(dst)
}

fn column_exists(db: &Connection, table: &str, column: &str) -> bool {
    db.table_columns(table)
        .map(|cols| cols.iter().any(|c| c.eq_ignore_ascii_case(column)))
        .unwrap_or(false)
}

fn parse_chrome_timestamp(v: &Json) -> i64 {
    match v {
        Json::String(s) => s
            .parse::<i64>()
            .ok()
            .map(chrome_time_to_unix)
            .unwrap_or(0),
        Json::Number(n) => n.as_i64().map(chrome_time_to_unix).unwrap_or(0),
        _ => 0,
    }
}

fn walk_bookmark_node(node: &Json, root_folder: &str, folder: &str, in_bar: bool, out: &mut Vec<Bookmark>, seen: &mut HashSet<String>) {
    let node_type = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let name = node
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    match node_type {
        "url" => {
            let url = node.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
            if url.is_empty() {
                return;
            }
            // Only http(s) links are useful in Rave; internal browser URLs are skipped.
            let parsed = url::Url::parse(url);
            let is_web = matches!(parsed.as_ref().map(|u| u.scheme()), Ok("http") | Ok("https"));
            if !is_web {
                return;
            }
            let title = if name.is_empty() {
                title_placeholder(url)
            } else {
                name
            };
            let dedupe_key = format!("{url}\u{1f}{title}\u{1f}{root_folder}\u{1f}{in_bar}");
            if !seen.insert(dedupe_key) {
                return;
            }
            let added_at = node
                .get("date_added")
                .map(parse_chrome_timestamp)
                .filter(|v| *v > 0)
                .unwrap_or_else(now_unix);
            out.push(Bookmark {
                id: fnv1a64(&format!("{url}|{title}|{folder}|{in_bar}")),
                title,
                url: url.to_string(),
                folder: folder.to_string(),
                in_bar,
                added_at,
            });
        }
        "folder" => {
            let next_folder = if folder.is_empty() {
                name.clone()
            } else if name.is_empty() {
                folder.to_string()
            } else {
                format!("{folder} / {name}")
            };
            if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
                for child in children {
                    walk_bookmark_node(child, root_folder, &next_folder, in_bar, out, seen);
                }
            }
        }
        _ => {}
    }
}

/// Parse Brave/Chromium's Bookmarks JSON. Root folders map to "Bookmarks bar", etc.
pub fn parse_bookmarks_json(json: &str) -> Vec<Bookmark> {
    let Ok(v) = serde_json::from_str::<Json>(json) else {
        return Vec::new();
    };
    let Some(roots) = v.get("roots").and_then(|r| r.as_object()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (key, display_name, in_bar) in [
        ("bookmark_bar", "Bookmarks bar", true),
        ("other", "Other bookmarks", false),
        ("synced", "Mobile bookmarks", false),
    ] {
        if let Some(root) = roots.get(key) {
            let root_name = root
                .get("name")
                .and_then(|n| n.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(display_name)
                .to_string();
            let children = root.get("children").and_then(|c| c.as_array());
            if let Some(children) = children {
                for child in children {
                    walk_bookmark_node(child, &root_name, &root_name, in_bar, &mut out, &mut seen);
                }
            }
        }
    }
    out
}

fn import_bookmarks(
    profile_dir: &Path,
    scratch: &ImportScratch,
    warnings: &mut Vec<String>,
) -> Vec<Bookmark> {
    let src = profile_dir.join("Bookmarks");
    if !src.is_file() {
        return Vec::new();
    }
    let dst = scratch.dir.join("Bookmarks.json");
    match copy_retry(&src, &dst) {
        Ok(_) => match fs::read_to_string(&dst) {
            Ok(json) => parse_bookmarks_json(&json),
            Err(e) => {
                warnings.push(format!("Could not read Brave bookmarks: {e}"));
                Vec::new()
            }
        },
        Err(e) => {
            warnings.push(format!("Could not snapshot Brave bookmarks: {e}"));
            Vec::new()
        }
    }
}

fn import_history(
    profile_dir: &Path,
    scratch: &ImportScratch,
    warnings: &mut Vec<String>,
) -> Vec<HistoryEntry> {
    let db_path = match snapshot_db(profile_dir, "History", scratch, "history") {
        Ok(p) => p,
        Err(e) => {
            warnings.push(format!("History was not imported: {e}"));
            return Vec::new();
        }
    };
    let db = match Connection::open_readonly(&db_path) {
        Ok(d) => d,
        Err(e) => {
            warnings.push(format!("History database could not be opened: {e}"));
            return Vec::new();
        }
    };
    let has_hidden = column_exists(&db, "urls", "hidden");
    let sql = if has_hidden {
        "SELECT url, title, visit_count, last_visit_time FROM urls WHERE hidden = 0 ORDER BY last_visit_time DESC LIMIT 25000"
    } else {
        "SELECT url, title, visit_count, last_visit_time FROM urls ORDER BY last_visit_time DESC LIMIT 25000"
    };
    let rows = match db.query(sql) {
        Ok(r) => r,
        Err(e) => {
            warnings.push(format!("History query failed: {e}"));
            return Vec::new();
        }
    };
    let mut out = Vec::with_capacity(rows.len());
    let mut seen = HashSet::new();
    for row in rows {
        let url = row.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
        if url.is_empty() {
            continue;
        }
        let is_web = url::Url::parse(&url)
            .map(|u| matches!(u.scheme(), "http" | "https"))
            .unwrap_or(false);
        if !is_web {
            continue;
        }
        if !seen.insert(url.clone()) {
            continue;
        }
        let raw_title = row.get(1).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let title = if raw_title.is_empty() {
            title_placeholder(&url)
        } else {
            raw_title
        };
        let visit_count = row.get(2).and_then(|v| v.as_i64()).unwrap_or(1).max(1);
        let last_visit = row
            .get(3)
            .and_then(|v| v.as_i64())
            .map(chrome_time_to_unix)
            .unwrap_or(0);
        out.push(HistoryEntry {
            url,
            title,
            visit_count,
            last_visit,
            source: "brave".to_string(),
        });
    }
    out
}

fn sql_bytes(v: Option<&SqlValue>) -> Vec<u8> {
    match v {
        Some(SqlValue::Blob(b)) => b.clone(),
        Some(SqlValue::Text(s)) => s.as_bytes().to_vec(),
        _ => Vec::new(),
    }
}

fn import_logins(
    profile_dir: &Path,
    scratch: &ImportScratch,
    key: Option<&[u8]>,
    warnings: &mut Vec<String>,
) -> (Vec<Credential>, usize) {
    let db_path = match snapshot_db(profile_dir, "Login Data", scratch, "logins") {
        Ok(p) => p,
        Err(e) => {
            warnings.push(format!("Saved passwords were not imported: {e}"));
            return (Vec::new(), 0);
        }
    };
    let db = match Connection::open_readonly(&db_path) {
        Ok(d) => d,
        Err(e) => {
            warnings.push(format!("Saved passwords database could not be opened: {e}"));
            return (Vec::new(), 0);
        }
    };
    if !db.table_exists("logins").unwrap_or(false) {
        return (Vec::new(), 0);
    }
    let has_blacklist = column_exists(&db, "logins", "blacklisted_by_user");
    let sql = if has_blacklist {
        "SELECT origin_url, username_value, password_value FROM logins WHERE blacklisted_by_user = 0"
    } else {
        "SELECT origin_url, username_value, password_value FROM logins"
    };
    let rows = match db.query(sql) {
        Ok(r) => r,
        Err(e) => {
            warnings.push(format!("Saved passwords query failed: {e}"));
            return (Vec::new(), 0);
        }
    };
    let mut out = Vec::new();
    let mut failed = 0usize;
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    for row in rows {
        let origin_url = row.first().and_then(|v| v.as_str()).unwrap_or("").to_string();
        let username = row.get(1).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let blob = sql_bytes(row.get(2));
        let Some(origin) = origin_of(&origin_url) else {
            continue;
        };
        if blob.is_empty() {
            continue;
        }
        let Some(key) = key else {
            failed += 1;
            continue;
        };
        match decrypt_os_crypt(&blob, key, Some(&origin_url)) {
            Ok(plain) => {
                let password = String::from_utf8_lossy(&plain).to_string();
                if password.is_empty() && username.is_empty() {
                    continue;
                }
                let dedupe = (origin.clone(), username.clone(), password.clone());
                if !seen.insert(dedupe) {
                    continue;
                }
                out.push(Credential {
                    id: 0,
                    origin,
                    username,
                    password,
                    created_at: now_unix(),
                });
            }
            Err(e) => {
                let _ = e;
                failed += 1;
            }
        }
    }
    if failed > 0 {
        warnings.push(format!(
            "{failed} saved password(s) could not be decrypted (possibly newer app-bound encryption)."
        ));
    }
    (out, failed)
}

fn col_str(row: &[SqlValue], idx: Option<usize>) -> String {
    idx.and_then(|i| row.get(i))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn col_i64(row: &[SqlValue], idx: Option<usize>) -> i64 {
    idx.and_then(|i| row.get(i)).and_then(|v| v.as_i64()).unwrap_or(0)
}

fn import_cookies(
    profile_dir: &Path,
    scratch: &ImportScratch,
    key: Option<&[u8]>,
    warnings: &mut Vec<String>,
) -> (Vec<ImportedCookie>, usize, usize, bool) {
    let db_path = match snapshot_db(profile_dir, "Network/Cookies", scratch, "cookies") {
        Ok(p) => p,
        Err(_) => {
            warnings.push(
                "Brave is still running, so its cookie database is locked. Signed-in website sessions will import after you fully quit Brave and click Import again."
                    .to_string(),
            );
            return (Vec::new(), 0, 0, true);
        }
    };
    let db = match Connection::open_readonly(&db_path) {
        Ok(d) => d,
        Err(e) => {
            warnings.push(format!("Brave cookies database could not be opened: {e}"));
            return (Vec::new(), 0, 0, true);
        }
    };
    let columns = db.table_columns("cookies").unwrap_or_default();
    let find = |name: &str| columns.iter().position(|c| c.eq_ignore_ascii_case(name));
    let idx_host = find("host_key");
    let idx_name = find("name");
    let idx_path = find("path");
    let idx_value = find("value");
    let idx_enc = find("encrypted_value");
    let idx_expires = find("expires_utc");
    let idx_secure = find("is_secure");
    let idx_httponly = find("is_httponly");
    let idx_samesite = find("samesite");
    let idx_persistent = find("is_persistent");
    let idx_has_expires = find("has_expires");
    let Some(idx_host) = idx_host else {
        return (Vec::new(), 0, 0, false);
    };
    let Some(idx_name) = idx_name else {
        return (Vec::new(), 0, 0, false);
    };
    let sql = "SELECT host_key, name, path, value, encrypted_value, expires_utc, is_secure, is_httponly, samesite, is_persistent, has_expires FROM cookies";
    // The query is built dynamically so that older Chromium schemas still import.
    let mut select_cols: Vec<&str> = vec!["host_key", "name"];
    for (name, present) in [
        ("path", idx_path.is_some()),
        ("value", idx_value.is_some()),
        ("encrypted_value", idx_enc.is_some()),
        ("expires_utc", idx_expires.is_some()),
        ("is_secure", idx_secure.is_some()),
        ("is_httponly", idx_httponly.is_some()),
        ("samesite", idx_samesite.is_some()),
        ("is_persistent", idx_persistent.is_some()),
        ("has_expires", idx_has_expires.is_some()),
    ] {
        if present {
            select_cols.push(name);
        }
    }
    let _ = sql;
    let query = format!("SELECT {} FROM cookies", select_cols.join(", "));
    let rows = match db.query(&query) {
        Ok(r) => r,
        Err(e) => {
            warnings.push(format!("Brave cookies query failed: {e}"));
            return (Vec::new(), 0, 0, false);
        }
    };
    let at = |name: &str| -> Option<usize> { select_cols.iter().position(|c| *c == name) };
    let (c_host, c_name, c_path, c_value, c_enc, c_expires, c_secure, c_httponly, c_samesite, c_persistent, c_has_expires) = (
        at("host_key"),
        at("name"),
        at("path"),
        at("value"),
        at("encrypted_value"),
        at("expires_utc"),
        at("is_secure"),
        at("is_httponly"),
        at("samesite"),
        at("is_persistent"),
        at("has_expires"),
    );
    let now = now_unix();
    let mut out: Vec<ImportedCookie> = Vec::new();
    let mut by_key: std::collections::HashMap<(String, String, String), usize> = std::collections::HashMap::new();
    let mut failed = 0usize;
    let mut skipped = 0usize;
    for row in rows {
        let host = col_str(&row, c_host);
        let name = col_str(&row, c_name);
        if host.is_empty() || name.is_empty() {
            continue;
        }
        let path = {
            let p = col_str(&row, c_path);
            if p.is_empty() { "/".to_string() } else { p }
        };
        let plain_value = col_str(&row, c_value);
        let encrypted = c_enc.and_then(|i| row.get(i)).map(|v| sql_bytes(Some(v))).unwrap_or_default();
        let value = if !plain_value.is_empty() {
            plain_value
        } else if !encrypted.is_empty() {
            let Some(key) = key else {
                failed += 1;
                continue;
            };
            match decrypt_os_crypt(&encrypted, key, Some(&host)) {
                Ok(bytes) => {
                    let s = String::from_utf8_lossy(&bytes).to_string();
                    // Cookies are strings; Chromium may store a trailing NUL in old databases.
                    s.trim_end_matches('\0').to_string()
                }
                Err(e) => {
                    if e.contains("App-bound") {
                        skipped += 1;
                    } else {
                        failed += 1;
                    }
                    continue;
                }
            }
        } else {
            skipped += 1;
            continue;
        };

        // Expiration semantics vary slightly by Chromium version.
        let expires_raw = col_i64(&row, c_expires);
        let persistent = c_persistent.map(|_| col_i64(&row, c_persistent) != 0).unwrap_or(true);
        let has_expires = c_has_expires.map(|_| col_i64(&row, c_has_expires) != 0).unwrap_or(expires_raw > 0);
        let expires_unix = if persistent && has_expires && expires_raw > 0 {
            Some(chrome_time_to_unix(expires_raw))
        } else {
            None
        };
        if let Some(exp) = expires_unix {
            if exp > 0 && exp < now - 60 {
                skipped += 1;
                continue;
            }
        }

        let same_site = if c_samesite.is_some() {
            col_i64(&row, c_samesite) as i32
        } else {
            -1
        };
        let cookie = ImportedCookie {
            host_key: host.clone(),
            name: name.clone(),
            value,
            path: path.clone(),
            secure: col_i64(&row, c_secure) != 0,
            http_only: col_i64(&row, c_httponly) != 0,
            same_site,
            // 0 means "session cookie" in WebView2's API; represent that as None for the cookie crate.
            expires: match expires_unix {
                Some(0) | None => None,
                Some(v) => Some(v),
            },
        };
        let key = (host, name, path);
        if let Some(existing) = by_key.get(&key) {
            out[*existing] = cookie;
        } else {
            by_key.insert(key, out.len());
            out.push(cookie);
        }
    }
    if skipped > 0 {
        warnings.push(format!(
            "{skipped} stale or app-bound (v20) cookie(s) were skipped; most sign-ins use standard v10 cookies."
        ));
    }
    (out, failed, skipped, false)
}

/// Import bookmarks, history, saved passwords, cookies, and stats from a Brave profile.
/// Never writes to the Brave profile. Secrets stay in memory in the returned bundle.
pub fn import_from_brave(user_data: &Path) -> Result<ImportBundle, String> {
    let user_data = normalize_brave_root(user_data);
    if !user_data.is_dir() {
        return Err(format!(
            "No Brave profile found at {}. Install Brave or run it once, then retry.",
            user_data.display()
        ));
    }
    let local_state = read_local_state(&user_data)?;
    let (profile_name, profile_dir) = pick_brave_profile(&user_data, &local_state);
    if !profile_dir.is_dir() {
        return Err(format!(
            "Brave profile '{profile_name}' was not found in {}",
            user_data.display()
        ));
    }

    // Unwrap the OSCrypt key once; failures only disable password/cookie decryption.
    let mut key_warning: Option<String> = None;
    let key = match brave_os_crypt_key(&local_state) {
        Ok(k) => Some(k),
        Err(e) => {
            key_warning = Some(format!(
                "Could not unwrap Brave's encryption key, so saved passwords and cookies were skipped: {e}"
            ));
            None
        }
    };

    let scratch = ImportScratch::new();
    let mut warnings: Vec<String> = Vec::new();
    if let Some(w) = key_warning {
        warnings.push(w);
    }

    let bookmarks = import_bookmarks(&profile_dir, &scratch, &mut warnings);
    let history = import_history(&profile_dir, &scratch, &mut warnings);
    let (credentials, logins_failed) =
        import_logins(&profile_dir, &scratch, key.as_deref(), &mut warnings);
    let (cookies, cookies_failed, cookies_skipped, cookies_pending) =
        import_cookies(&profile_dir, &scratch, key.as_deref(), &mut warnings);
    let prefs = import_prefs(&profile_dir, &scratch, &mut warnings);

    // Web Data is read for diagnostics/future migration; nothing here is required for browsing.
    let mut autofill_entries = 0usize;
    let mut search_engines = 0usize;
    if let Ok(web_db_path) = snapshot_db(&profile_dir, "Web Data", &scratch, "webdata") {
        if let Ok(db) = Connection::open_readonly(&web_db_path) {
            autofill_entries = db
                .query("SELECT COUNT(*) FROM autofill")
                .ok()
                .and_then(|r| r.first().and_then(|row| row.first()).and_then(|v| v.as_i64()))
                .unwrap_or(0) as usize;
            search_engines = db
                .query("SELECT COUNT(*) FROM keywords")
                .ok()
                .and_then(|r| r.first().and_then(|row| row.first()).and_then(|v| v.as_i64()))
                .unwrap_or(0) as usize;
        }
    }

    let counts = MigrationCounts {
        bookmarks: bookmarks.len(),
        history: history.len(),
        logins: credentials.len(),
        logins_failed,
        cookies: cookies.len(),
        cookies_failed,
        cookies_skipped,
        cookies_pending,
        autofill_entries,
        search_engines,
        extensions: 0,
    };
    let report = MigrationReport {
        source: user_data.to_string_lossy().to_string(),
        profile: profile_name,
        timestamp: now_unix(),
        counts,
        warnings,
    };
    Ok(ImportBundle {
        report,
        bookmarks,
        history,
        credentials,
        cookies,
        autofill_entries,
        search_engines,
        prefs,
    })
}

/// Read a few harmless browsing preferences from Brave (never secrets).
fn import_prefs(profile_dir: &Path, scratch: &ImportScratch, warnings: &mut Vec<String>) -> ImportedPrefs {
    let mut prefs = ImportedPrefs::default();
    let src = profile_dir.join("Preferences");
    if !src.is_file() {
        return prefs;
    }
    let dst = scratch.dir.join("Preferences.json");
    if copy_retry(&src, &dst).is_err() {
        warnings.push("Brave preferences could not be read; keeping Rave defaults.".to_string());
        return prefs;
    }
    let Ok(text) = fs::read_to_string(&dst) else {
        return prefs;
    };
    let Ok(v) = serde_json::from_str::<Json>(&text) else {
        return prefs;
    };
    prefs.bookmark_bar_visible = v
        .pointer("/bookmark_bar/show_on_all_tabs")
        .and_then(|b| b.as_bool());
    // Chromium session.restore_on_startup: 1 = restore last session, 4 = specific URLs, 5 = New Tab page.
    prefs.restore_tabs = match v.pointer("/session/restore_on_startup").and_then(|n| n.as_i64()) {
        Some(1) => Some(true),
        Some(4) | Some(5) => Some(false),
        _ => None,
    };
    prefs
}

/// Copy installed (unpacked) extensions from a Brave profile into Rave's extension folder.
/// Each extension is stored as `<dest>/<extension_id>/` with its newest version files.
/// Already imported extensions are left alone. Returns (copied, warnings).
pub fn import_extensions(user_data: &Path, profile: &str, dest: &Path) -> (usize, Vec<String>) {
    let mut copied = 0usize;
    let mut warnings = Vec::new();
    let src_root = user_data.join(profile).join("Extensions");
    if !src_root.is_dir() {
        return (copied, warnings);
    }
    if let Err(e) = fs::create_dir_all(dest) {
        warnings.push(format!("Could not create the extensions folder: {e}"));
        return (copied, warnings);
    }
    let Ok(ids) = fs::read_dir(&src_root) else {
        return (copied, warnings);
    };
    for id_entry in ids.flatten() {
        let id_path = id_entry.path();
        if !id_path.is_dir() {
            continue;
        }
        let Some(id) = id_path.file_name().and_then(|n| n.to_str()).map(|s| s.to_string()) else {
            continue;
        };
        let Ok(versions) = fs::read_dir(&id_path) else {
            continue;
        };
        // Pick the newest version folder that contains a manifest.
        let mut best: Option<(Vec<u64>, PathBuf)> = None;
        for ver in versions.flatten() {
            let vp = ver.path();
            if !vp.is_dir() || !vp.join("manifest.json").is_file() {
                continue;
            }
            let vname = ver.file_name().to_string_lossy().to_string();
            let key: Vec<u64> = vname
                .split(|c: char| !c.is_ascii_digit())
                .filter(|s| !s.is_empty())
                .map(|s| s.parse::<u64>().unwrap_or(0))
                .collect();
            if best.as_ref().map(|(k, _)| key > *k).unwrap_or(true) {
                best = Some((key, vp));
            }
        }
        let Some((_, ver_dir)) = best else {
            continue;
        };
        let target = dest.join(&id);
        if target.exists() {
            continue;
        }
        match copy_dir_all(&ver_dir, &target) {
            Ok(_) => copied += 1,
            Err(e) => {
                let _ = fs::remove_dir_all(&target);
                warnings.push(format!("Extension {id} could not be copied: {e}"));
            }
        }
    }
    (copied, warnings)
}

pub fn copy_dir_all(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_dir_all(&from, &to)?;
        } else if ft.is_file() {
            let _ = fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// List extensions in Rave's extension folders (enabled and disabled) by reading
/// each manifest.json. Enabled extensions come first.
pub fn list_extensions(dest: &Path, disabled: &Path) -> Vec<ExtensionInfo> {
    let mut out = Vec::new();
    for (dir, enabled) in [(dest, true), (disabled, false)] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            if let Some(info) = read_extension(&path, &id, enabled) {
                out.push(info);
            }
        }
    }
    out.sort_by(|a, b| {
        b.enabled
            .cmp(&a.enabled)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

/// Resolve a `__MSG_key__` manifest string through `_locales/<default_locale>/messages.json`.
fn manifest_message(v: &Json, dir: &Path, raw: &str) -> Option<String> {
    if !raw.starts_with("__MSG_") || !raw.ends_with("__") {
        return Some(raw.to_string());
    }
    let locale = v.get("default_locale").and_then(|x| x.as_str()).unwrap_or("en");
    let key = raw.trim_start_matches("__MSG_").trim_end_matches("__").to_string();
    let msg_path = dir.join("_locales").join(locale).join("messages.json");
    fs::read_to_string(&msg_path)
        .ok()
        .and_then(|t| serde_json::from_str::<Json>(&t).ok())
        .and_then(|m| {
            m.get(key.as_str())
                .or_else(|| m.get(key.to_lowercase().as_str()))
                .and_then(|e| e.get("message"))
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
        })
}

fn read_extension(dir: &Path, id: &str, enabled: bool) -> Option<ExtensionInfo> {
    let text = fs::read_to_string(dir.join("manifest.json")).ok()?;
    let v = serde_json::from_str::<Json>(&text).ok()?;
    let version = v.get("version").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let raw_name = v.get("name").and_then(|x| x.as_str()).unwrap_or("");
    let name = if raw_name.is_empty() {
        id.to_string()
    } else {
        manifest_message(&v, dir, raw_name).unwrap_or_else(|| id.to_string())
    };
    let description = v
        .get("description")
        .and_then(|x| x.as_str())
        .and_then(|d| manifest_message(&v, dir, d))
        .unwrap_or_default();
    let mut permissions: Vec<String> = Vec::new();
    for key in ["permissions", "host_permissions"] {
        if let Some(arr) = v.get(key).and_then(|x| x.as_array()) {
            for p in arr {
                if let Some(s) = p.as_str() {
                    let s = s.trim();
                    if !s.is_empty() && !permissions.iter().any(|x| x == s) {
                        permissions.push(s.to_string());
                    }
                }
            }
        }
    }
    Some(ExtensionInfo {
        id: id.to_string(),
        name,
        version,
        description,
        enabled,
        permissions,
    })
}

/// Emit a compact, secret-free summary for `rave --probe-import` and troubleshooting.
pub fn summary_json(report: &MigrationReport) -> String {
    let v = serde_json::json!({
        "profile": report.profile,
        "source": report.source,
        "counts": report.counts,
        "warnings": report.warnings,
    });
    serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".to_string())
}

// Keep these imports referenced for future autofill additions without warnings.
#[allow(dead_code)]
fn _unused_host_label(url: &str) -> String {
    host_label(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks_parse_nested_brave_file() {
        let json = r#"{
          "roots": {
            "bookmark_bar": {
              "name": "Bookmarks bar", "type": "folder",
              "children": [
                {"type":"url","name":"Example","url":"https://example.com/","date_added":"13350000000000000"},
                {"type":"folder","name":"Work","children":[
                  {"type":"url","name":"Docs","url":"https://docs.example.org/x"},
                  {"type":"url","name":"Bad","url":"javascript:alert(1)"}
                ]}
              ]
            },
            "other": {"name":"Other bookmarks","type":"folder","children":[
              {"type":"url","name":"","url":"https://other.test/"}
            ]},
            "synced": {"name":"Mobile bookmarks","type":"folder","children":[]}
          }
        }"#;
        let b = parse_bookmarks_json(json);
        assert_eq!(b.len(), 3);
        assert_eq!(b[0].title, "Example");
        assert!(b[0].in_bar);
        assert_eq!(b[1].folder, "Bookmarks bar / Work");
        assert!(b[1].in_bar);
        assert!(!b[2].in_bar);
        assert_eq!(b[2].title, "other.test");
    }

    #[test]
    fn picks_last_used_profile() {
        let state = r#"{"profile":{"last_used":"Profile 2","info_cache":{"Default":{},"Profile 2":{}}}}"#;
        let tmp = std::env::temp_dir().join(format!("rave-profile-pick-{}", std::process::id()));
        let _ = fs::create_dir_all(tmp.join("Default"));
        let _ = fs::create_dir_all(tmp.join("Profile 2"));
        let (name, dir) = pick_brave_profile(&tmp, state);
        assert_eq!(name, "Profile 2");
        assert_eq!(dir, tmp.join("Profile 2"));
        // Without a Last Used hint, Default is preferred.
        let (name2, _) = pick_brave_profile(&tmp, "{}");
        assert_eq!(name2, "Default");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn importing_missing_brave_is_a_clean_error() {
        let r = import_from_brave(Path::new("Z:/definitely/not/brave"));
        assert!(r.is_err());
    }
}
