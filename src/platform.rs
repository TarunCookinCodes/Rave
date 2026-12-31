//! Small Win32 helpers (no external windows crate needed).

use std::ffi::c_void;
use std::path::Path;
use std::process::Command;

type Hwnd = *mut c_void;
type Hrgn = *mut c_void;
type Hgdiobj = *mut c_void;
type Hglobal = *mut c_void;

/// Raise this process to HIGH priority class so the UI shell (event loop, IPC
/// dispatch, chrome painting) never waits behind ordinary-priority background work.
/// Renderer work lives in separate WebView2 processes and is unaffected.
#[cfg(windows)]
pub fn set_high_priority() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn SetPriorityClass(process: *mut c_void, priority: u32) -> i32;
    }
    const PROCESS_HIGH_PRIORITY: u32 = 0x0000_0080;
    unsafe {
        SetPriorityClass(GetCurrentProcess(), PROCESS_HIGH_PRIORITY);
    }
}

#[cfg(not(windows))]
pub fn set_high_priority() {}

const GW_CHILD: u32 = 5;
const GW_HWNDNEXT: u32 = 2;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_NOOWNERZORDER: u32 = 0x0200;
const SW_SHOWNORMAL: i32 = 1;
const MB_OK: u32 = 0x0000;
const MB_ICONERROR: u32 = 0x0010;
const RGN_OR: i32 = 2;
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
const ERROR_ALREADY_EXISTS: u32 = 183;
const SW_RESTORE: i32 = 9;

#[link(name = "user32")]
extern "system" {
    fn GetWindow(hwnd: Hwnd, cmd: u32) -> Hwnd;
    fn SetWindowPos(
        hwnd: Hwnd,
        insert_after: Hwnd,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> i32;
    fn MessageBoxW(hwnd: Hwnd, text: *const u16, caption: *const u16, utype: u32) -> i32;
    fn SetWindowRgn(hwnd: Hwnd, hrgn: Hrgn, redraw: i32) -> i32;
    fn OpenClipboard(hwnd: Hwnd) -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, mem: Hglobal) -> Hglobal;
    fn CloseClipboard() -> i32;
    fn IsClipboardFormatAvailable(format: u32) -> i32;
    fn FindWindowW(class: *const u16, title: *const u16) -> Hwnd;
    fn IsIconic(hwnd: Hwnd) -> i32;
    fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
    fn SetForegroundWindow(hwnd: Hwnd) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateRectRgn(left: i32, top: i32, right: i32, bottom: i32) -> Hrgn;
    fn CombineRgn(dst: Hrgn, src1: Hrgn, src2: Hrgn, mode: i32) -> i32;
    fn DeleteObject(obj: Hgdiobj) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> Hglobal;
    fn GlobalLock(mem: Hglobal) -> *mut c_void;
    fn GlobalUnlock(mem: Hglobal) -> i32;
    fn GlobalFree(mem: Hglobal) -> Hglobal;
    fn CreateMutexW(attrs: *mut c_void, initial_owner: i32, name: *const u16) -> Hglobal;
    fn CloseHandle(handle: Hglobal) -> i32;
    fn GetLastError() -> u32;
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        hwnd: Hwnd,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_cmd: i32,
    ) -> Hwnd;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Direct child windows (HWNDs) of `parent`, in z-order.
pub fn child_hwnds(parent: isize) -> Vec<isize> {
    let mut out = Vec::new();
    let mut cur = unsafe { GetWindow(parent as Hwnd, GW_CHILD) };
    // Guard against pathological loops.
    for _ in 0..512 {
        if cur.is_null() {
            break;
        }
        out.push(cur as isize);
        cur = unsafe { GetWindow(cur, GW_HWNDNEXT) };
    }
    out
}

/// Find a direct child window that did not exist in `before`.
pub fn new_child_hwnd(parent: isize, before: &[isize]) -> Option<isize> {
    child_hwnds(parent)
        .into_iter()
        .find(|h| !before.contains(h))
}

/// Bring a child HWND to the top of its siblings without moving or focusing it.
pub fn raise_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        SetWindowPos(
            hwnd as Hwnd,
            std::ptr::null_mut(), // HWND_TOP
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

/// Clip `hwnd` to the union of `rects` (physical pixels, window-relative client coords).
/// Passing `None` clears any window region so the whole window is visible.
/// Each rect is `(left, top, right, bottom)`.
pub fn set_window_region(hwnd: isize, rects: Option<&[(i32, i32, i32, i32)]>) {
    if hwnd == 0 {
        return;
    }
    match rects {
        None => {
            unsafe {
                SetWindowRgn(hwnd as Hwnd, std::ptr::null_mut(), 1);
            }
        }
        Some(rects) => {
            let region = unsafe { CreateRectRgn(0, 0, 0, 0) };
            if region.is_null() {
                return;
            }
            if rects.is_empty() {
                // Empty region: nothing visible.
                let ok = unsafe { SetWindowRgn(hwnd as Hwnd, region, 1) };
                if ok == 0 {
                    unsafe {
                        DeleteObject(region);
                    }
                }
                return;
            }
            for &(l, t, r, b) in rects {
                if r <= l || b <= t {
                    continue;
                }
                let piece = unsafe { CreateRectRgn(l, t, r, b) };
                if piece.is_null() {
                    continue;
                }
                unsafe {
                    CombineRgn(region, region, piece, RGN_OR);
                    DeleteObject(piece);
                }
            }
            let ok = unsafe { SetWindowRgn(hwnd as Hwnd, region, 1) };
            if ok == 0 {
                unsafe {
                    DeleteObject(region);
                }
            }
        }
    }
}

pub fn open_with_default_app(path: &Path) -> bool {
    open_target(&path.to_string_lossy())
}

/// Open a URL/URI with the OS default handler (e.g. mailto:, tel:).
pub fn open_url_external(url: &str) -> bool {
    open_target(url)
}

fn open_target(target: &str) -> bool {
    let op = wide("open");
    let file = wide(target);
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    result as isize > 32
}

pub fn show_in_explorer(path: &Path) -> bool {
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("explorer.exe");
    if path.exists() {
        cmd.raw_arg(format!("/select,\"{}\"", path.display()));
    } else if let Some(parent) = path.parent() {
        cmd.arg(parent);
    } else {
        return false;
    }
    cmd.spawn().is_ok()
}

pub fn open_folder(path: &Path) -> bool {
    Command::new("explorer.exe").arg(path).spawn().is_ok()
}

pub fn set_clipboard_text(text: &str) -> bool {
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        let mut ok = false;
        if EmptyClipboard() != 0 {
            let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = units.len() * 2;
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if !mem.is_null() {
                let ptr = GlobalLock(mem) as *mut u16;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
                    GlobalUnlock(mem);
                    if !SetClipboardData(CF_UNICODETEXT, mem).is_null() {
                        ok = true;
                    } else {
                        GlobalFree(mem);
                    }
                } else {
                    GlobalFree(mem);
                }
            }
        }
        CloseClipboard();
        ok
    }
}

pub fn clipboard_has_text() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 }
}

pub fn message_box_error(title: &str, text: &str) {
    let t = wide(text);
    let c = wide(title);
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            t.as_ptr(),
            c.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Acquire Rave's single-instance lock. If another instance is already running its window is
/// brought to the front and `None` is returned. Keep the returned handle alive while running.
pub fn acquire_single_instance() -> Option<isize> {
    let name = wide("Local\\Rave.Browser.SingleInstance.v1");
    let handle = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
    if handle.is_null() {
        // Could not create the mutex; continue without the guard rather than refusing to start.
        return Some(0);
    }
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already {
        unsafe {
            CloseHandle(handle);
        }
        let title = wide("Rave");
        let existing = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
        if !existing.is_null() {
            unsafe {
                if IsIconic(existing) != 0 {
                    ShowWindow(existing, SW_RESTORE);
                }
                SetForegroundWindow(existing);
            }
        }
        None
    } else {
        Some(handle as isize)
    }
}

/// Detect the installed WebView2 Runtime version by inspecting its application folder.
/// Returns (version string, major version). Falls back to ("unknown", 0).
pub fn detect_webview_version() -> (String, u32) {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(pf) = std::env::var("ProgramFiles(x86)") {
        roots.push(
            std::path::PathBuf::from(pf)
                .join("Microsoft")
                .join("EdgeWebView")
                .join("Application"),
        );
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        roots.push(
            std::path::PathBuf::from(pf)
                .join("Microsoft")
                .join("EdgeWebView")
                .join("Application"),
        );
    }
    let mut best: Option<(Vec<u64>, String)> = None;
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let mut parts = name.split('.');
            let Some(first) = parts.next() else { continue };
            if first.is_empty() || !first.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if !entry.path().join("msedgewebview2.exe").is_file() {
                continue;
            }
            let nums: Vec<u64> = name
                .split('.')
                .take(4)
                .map(|p| p.parse::<u64>().unwrap_or(0))
                .collect();
            if best.as_ref().map(|(b, _)| nums > *b).unwrap_or(true) {
                best = Some((nums, name));
            }
        }
    }
    match best {
        Some((nums, name)) => (name, nums.first().copied().unwrap_or(0) as u32),
        None => ("unknown".to_string(), 0),
    }
}

// -------------------------------------------------------------------- minimal WinHTTP GET

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(
        agent: *const u16,
        access_type: u32,
        proxy_name: *const u16,
        proxy_bypass: *const u16,
        flags: u32,
    ) -> *mut c_void;
    fn WinHttpConnect(
        session: *mut c_void,
        server: *const u16,
        port: u16,
        reserved: u32,
    ) -> *mut c_void;
    fn WinHttpOpenRequest(
        connect: *mut c_void,
        verb: *const u16,
        path: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept_types: *const u16,
        flags: u32,
    ) -> *mut c_void;
    fn WinHttpSendRequest(
        request: *mut c_void,
        headers: *const u16,
        headers_len: u32,
        optional: *mut c_void,
        optional_len: u32,
        total_len: u32,
        context: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
    fn WinHttpQueryDataAvailable(request: *mut c_void, available: *mut u32) -> i32;
    fn WinHttpReadData(request: *mut c_void, buffer: *mut c_void, to_read: u32, read: *mut u32) -> i32;
    fn WinHttpQueryHeaders(
        request: *mut c_void,
        info_level: u32,
        name: *const u16,
        buffer: *mut c_void,
        buffer_len: *mut u32,
        index: *mut u32,
    ) -> i32;
    fn WinHttpSetTimeouts(handle: *mut c_void, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
    fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
}

/// Simple HTTPS GET using WinHTTP (no extra crates). Returns the body on HTTP 200.
/// Keeps TLS and system proxy settings from Windows, so downloads work like Edge.
pub fn http_get(url: &str, timeout_ms: i32) -> Result<Vec<u8>, String> {
    let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
    let https = parsed.scheme() == "https";
    let host = parsed.host_str().ok_or_else(|| "no host".to_string())?.to_string();
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if https { 443 } else { 80 });
    let path = match parsed.query() {
        Some(q) => format!("{}?{}", parsed.path(), q),
        None => parsed.path().to_string(),
    };
    if path.is_empty() {
        return Err("empty path".to_string());
    }
    let w_agent = wide("Rave/0.1");
    let w_host = wide(&host);
    let w_path = wide(&path);
    let w_verb = wide("GET");
    let mut session: *mut c_void = std::ptr::null_mut();
    let mut connect: *mut c_void = std::ptr::null_mut();
    let mut request: *mut c_void = std::ptr::null_mut();
    let result = (|| -> Result<Vec<u8>, String> {
        unsafe {
            session = WinHttpOpen(w_agent.as_ptr(), 0, std::ptr::null(), std::ptr::null(), 0);
            if session.is_null() {
                return Err("WinHttpOpen failed".to_string());
            }
            WinHttpSetTimeouts(session, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
            connect = WinHttpConnect(session, w_host.as_ptr(), port, 0);
            if connect.is_null() {
                return Err("WinHttpConnect failed".to_string());
            }
            // WINHTTP_FLAG_SECURE = 0x00800000
            let flags = if https { 0x0080_0000u32 } else { 0 };
            request = WinHttpOpenRequest(
                connect,
                w_verb.as_ptr(),
                w_path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                flags,
            );
            if request.is_null() {
                return Err("WinHttpOpenRequest failed".to_string());
            }
            // Enable automatic redirect following: WINHTTP_OPTION_REDIRECT_POLICY (88) = 6 (ALWAYS)
            let setopt = winhttp_set_redirect(request);
            let _ = setopt;
            if WinHttpSendRequest(request, std::ptr::null(), 0, std::ptr::null_mut(), 0, 0, 0) == 0 {
                return Err("WinHttpSendRequest failed".to_string());
            }
            if WinHttpReceiveResponse(request, std::ptr::null_mut()) == 0 {
                return Err("WinHttpReceiveResponse failed".to_string());
            }
            // HTTP status code: WINHTTP_QUERY_STATUS_CODE (19) | WINHTTP_QUERY_FLAG_NUMBER (0x20000000)
            let mut code: u32 = 0;
            let mut code_len = 4u32;
            if WinHttpQueryHeaders(
                request,
                19 | 0x2000_0000,
                std::ptr::null(),
                &mut code as *mut u32 as *mut c_void,
                &mut code_len,
                std::ptr::null_mut(),
            ) != 0
                && code != 200
            {
                return Err(format!("HTTP {code}"));
            }
            let mut out: Vec<u8> = Vec::new();
            let mut buf = [0u8; 32 * 1024];
            loop {
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(request, &mut avail) == 0 {
                    break;
                }
                if avail == 0 {
                    break;
                }
                let want = avail.min(buf.len() as u32);
                let mut got: u32 = 0;
                if WinHttpReadData(request, buf.as_mut_ptr() as *mut c_void, want, &mut got) == 0 {
                    break;
                }
                if got == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..got as usize]);
                if out.len() > 64 * 1024 * 1024 {
                    return Err("response too large".to_string());
                }
            }
            Ok(out)
        }
    })();
    unsafe {
        if !request.is_null() {
            WinHttpCloseHandle(request);
        }
        if !connect.is_null() {
            WinHttpCloseHandle(connect);
        }
        if !session.is_null() {
            WinHttpCloseHandle(session);
        }
    }
    result
}

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpSetOption(handle: *mut c_void, option: u32, buffer: *mut c_void, buffer_len: u32) -> i32;
}

unsafe fn winhttp_set_redirect(request: *mut c_void) -> bool {
    // WINHTTP_OPTION_REDIRECT_POLICY = 88, WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS = 6
    let policy: u32 = 6;
    WinHttpSetOption(request, 88, &policy as *const u32 as *mut c_void, 4) != 0
}

/// Release unused pages of this process back to Windows so the idle working set shrinks.
pub fn trim_working_set() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> Hwnd;
        fn SetProcessWorkingSetSize(process: Hwnd, min: usize, max: usize) -> i32;
    }
    unsafe {
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

// -------------------------------------------------------------------- parallel HTTP download (32x)

/// One open WinHTTP request; handles close on drop.
struct WinReq {
    session: *mut c_void,
    connect: *mut c_void,
    request: *mut c_void,
}

impl Drop for WinReq {
    fn drop(&mut self) {
        unsafe {
            if !self.request.is_null() {
                WinHttpCloseHandle(self.request);
            }
            if !self.connect.is_null() {
                WinHttpCloseHandle(self.connect);
            }
            if !self.session.is_null() {
                WinHttpCloseHandle(self.session);
            }
        }
    }
}

unsafe fn winreq_open(url: &str, headers: &str, timeout_ms: i32) -> Result<WinReq, String> {
    let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
    let https = parsed.scheme() == "https";
    let host = parsed.host_str().ok_or_else(|| "no host".to_string())?.to_string();
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if https { 443 } else { 80 });
    let mut path = match parsed.query() {
        Some(q) => format!("{}?{}", parsed.path(), q),
        None => parsed.path().to_string(),
    };
    if path.is_empty() {
        path = "/".to_string();
    }
    let w_agent = wide("Rave/0.1");
    let w_host = wide(&host);
    let w_path = wide(&path);
    let w_verb = wide("GET");
    let w_headers = wide(headers);
    let mut req = WinReq {
        session: std::ptr::null_mut(),
        connect: std::ptr::null_mut(),
        request: std::ptr::null_mut(),
    };
    unsafe {
        req.session = WinHttpOpen(w_agent.as_ptr(), 0, std::ptr::null(), std::ptr::null(), 0);
        if req.session.is_null() {
            return Err("WinHttpOpen failed".to_string());
        }
        WinHttpSetTimeouts(req.session, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
        req.connect = WinHttpConnect(req.session, w_host.as_ptr(), port, 0);
        if req.connect.is_null() {
            return Err("WinHttpConnect failed".to_string());
        }
        let flags = if https { 0x0080_0000u32 } else { 0 };
        req.request = WinHttpOpenRequest(
            req.connect,
            w_verb.as_ptr(),
            w_path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        );
        if req.request.is_null() {
            return Err("WinHttpOpenRequest failed".to_string());
        }
        let _ = winhttp_set_redirect(req.request);
        // headers_len = -1 tells WinHTTP the header string is null-terminated.
        if WinHttpSendRequest(
            req.request,
            w_headers.as_ptr(),
            u32::MAX,
            std::ptr::null_mut(),
            0,
            0,
            0,
        ) == 0
        {
            return Err("WinHttpSendRequest failed".to_string());
        }
        if WinHttpReceiveResponse(req.request, std::ptr::null_mut()) == 0 {
            return Err("WinHttpReceiveResponse failed".to_string());
        }
    }
    Ok(req)
}

fn winreq_status(req: &WinReq) -> u32 {
    let mut code: u32 = 0;
    let mut len = 4u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            req.request,
            19 | 0x2000_0000,
            std::ptr::null(),
            &mut code as *mut u32 as *mut c_void,
            &mut len,
            std::ptr::null_mut(),
        )
    };
    if ok != 0 { code } else { 0 }
}

fn winreq_header(req: &WinReq, name: &str) -> String {
    let w = wide(name);
    let mut buf = [0u16; 256];
    let mut len = (buf.len() * 2) as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            req.request,
            65535, // WINHTTP_QUERY_CUSTOM
            w.as_ptr(),
            buf.as_mut_ptr() as *mut c_void,
            &mut len,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return String::new();
    }
    let chars = ((len as usize) / 2).min(buf.len());
    String::from_utf16_lossy(&buf[..chars]).trim().to_string()
}

/// Stream a GET response into `sink`. Returns (status, Content-Range, bytes read).
fn http_stream(
    url: &str,
    headers: &str,
    timeout_ms: i32,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
) -> Result<(u32, String, u64), String> {
    let req = unsafe { winreq_open(url, headers, timeout_ms)? };
    let status = winreq_status(&req);
    let cr = winreq_header(&req, "Content-Range");
    let mut total: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let mut avail: u32 = 0;
        if unsafe { WinHttpQueryDataAvailable(req.request, &mut avail) } == 0 || avail == 0 {
            break;
        }
        let want = avail.min(buf.len() as u32);
        let mut got: u32 = 0;
        if unsafe { WinHttpReadData(req.request, buf.as_mut_ptr() as *mut c_void, want, &mut got) } == 0
            || got == 0
        {
            break;
        }
        sink(&buf[..got as usize])?;
        total += got as u64;
    }
    Ok((status, cr, total))
}

fn parse_content_range_total(cr: &str) -> Option<u64> {
    let after = cr.rsplit('/').next()?.trim();
    if after == "*" {
        return None;
    }
    after.parse::<u64>().ok()
}

fn part_path(dest: &std::path::Path, i: usize) -> std::path::PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(format!(".ravepart{i}"));
    std::path::PathBuf::from(s)
}

fn parallel_parts(
    url: &str,
    dest: &std::path::Path,
    total: u64,
    n: usize,
) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let failed = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();
    for i in 0..n {
        let start = total * i as u64 / n as u64;
        let end = total * (i as u64 + 1) / n as u64 - 1;
        let want = end - start + 1;
        let url = url.to_string();
        let pp = part_path(dest, i);
        let failed = failed.clone();
        handles.push(std::thread::spawn(move || -> Result<std::path::PathBuf, String> {
            let mut f = std::fs::File::create(&pp).map_err(|e| e.to_string())?;
            let mut written: u64 = 0;
            let headers = format!("Range: bytes={start}-{end}\r\nAccept-Encoding: identity\r\n");
            let res = http_stream(&url, &headers, 30000, &mut |chunk| {
                if failed.load(Ordering::Relaxed) {
                    return Err("cancelled".to_string());
                }
                f.write_all(chunk).map_err(|e| e.to_string())?;
                written += chunk.len() as u64;
                if written > want {
                    return Err("range overrun".to_string());
                }
                Ok(())
            });
            let bad = match &res {
                Ok((206, _, got)) if *got == want => None,
                Ok((206, _, got)) => Some(format!("short part ({got}/{want})")),
                Ok((status, _, _)) => Some(format!("HTTP {status}")),
                Err(e) => Some(e.clone()),
            };
            match bad {
                None => Ok(pp),
                Some(e) => {
                    failed.store(true, Ordering::Relaxed);
                    let _ = std::fs::remove_file(&pp);
                    Err(e)
                }
            }
        }));
    }
    let mut parts: Vec<std::path::PathBuf> = Vec::new();
    let mut err: Option<String> = None;
    for h in handles {
        match h.join() {
            Ok(Ok(p)) => parts.push(p),
            Ok(Err(e)) => {
                if err.is_none() {
                    err = Some(e);
                }
            }
            Err(_) => {
                if err.is_none() {
                    err = Some("download thread panicked".to_string());
                }
            }
        }
    }
    if let Some(e) = err {
        for p in &parts {
            let _ = std::fs::remove_file(p);
        }
        // Remove part files that failed threads could not clean up themselves.
        for i in 0..n {
            let _ = std::fs::remove_file(part_path(dest, i));
        }
        return Err(e);
    }
    // Merge the parts in order into the final file.
    let merge = (|| -> Result<(), String> {
        let mut out = std::fs::File::create(dest).map_err(|e| e.to_string())?;
        for p in &parts {
            let mut pf = std::fs::File::open(p).map_err(|e| e.to_string())?;
            std::io::copy(&mut pf, &mut out).map_err(|e| e.to_string())?;
        }
        out.sync_all().map_err(|e| e.to_string())?;
        Ok(())
    })();
    for i in 0..n {
        let _ = std::fs::remove_file(part_path(dest, i));
    }
    if let Err(e) = merge {
        let _ = std::fs::remove_file(dest);
        return Err(e);
    }
    let got = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    if got != total {
        let _ = std::fs::remove_file(dest);
        return Err(format!("size mismatch ({got}/{total})"));
    }
    Ok(())
}

fn single_stream(url: &str, dest: &std::path::Path) -> Result<(), String> {
    use std::io::Write;
    let mut f = std::fs::File::create(dest).map_err(|e| e.to_string())?;
    let res = http_stream(url, "Accept-Encoding: identity\r\n", 30000, &mut |chunk| {
        f.write_all(chunk).map_err(|e| e.to_string())
    });
    match res {
        Ok((200, _, _)) | Ok((206, _, _)) => {
            let _ = f.sync_all();
            Ok(())
        }
        Ok((status, _, _)) => {
            drop(f);
            let _ = std::fs::remove_file(dest);
            Err(format!("HTTP {status}"))
        }
        Err(e) => {
            drop(f);
            let _ = std::fs::remove_file(dest);
            Err(e)
        }
    }
}

/// Download `url` into `dest` using up to `parts` (max 32) parallel HTTP Range
/// connections, like a segmented download manager. Falls back to one stream
/// when the server does not support ranges or a part fails.
pub fn download_parallel(url: &str, dest: &std::path::Path, parts: usize) -> Result<(), String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("unsupported url".to_string());
    }
    let want_parts = parts.clamp(1, 32);
    let probe = unsafe { winreq_open(url, "Range: bytes=0-0\r\nAccept-Encoding: identity\r\n", 20000) };
    if let Ok(req) = probe {
        let status = winreq_status(&req);
        let cr = winreq_header(&req, "Content-Range");
        drop(req);
        if status == 206 {
            if let Some(total) = parse_content_range_total(&cr) {
                if total > 0 {
                    // One part per 512 KiB, at most `want_parts`, one part minimum.
                    let n = ((total / (512 * 1024)).max(1) as usize).min(want_parts);
                    if n > 1 && parallel_parts(url, dest, total, n).is_ok() {
                        return Ok(());
                    }
                }
            }
        }
    }
    single_stream(url, dest)
}

// ---------------------------------------------------------------------------
// Display adapter inventory (GPU detection)
// ---------------------------------------------------------------------------

/// True when an adapter description/vendor pair looks like a discrete GPU
/// (dGPU), as opposed to an integrated one. NVIDIA is always discrete; AMD
/// dGPUs say "Radeon RX"/"Radeon PRO"; Intel dGPUs say "Arc".
#[cfg(windows)]
fn is_discrete_gpu(desc: &str, vendor_id: &str) -> bool {
    let v = vendor_id.to_ascii_uppercase();
    if v.contains("VEN_10DE") {
        return true;
    }
    let d = desc.to_ascii_lowercase();
    d.contains("geforce") || d.contains("nvidia") || d.contains("radeon rx")
        || d.contains("radeon pro") || d.contains("arc")
}

/// Display adapter inventory from the PnP display class registry
/// (`Control\Class\{4d36e968-...}`). Returns `(adapter_count, has_discrete)`.
///
/// Rave uses this to pick a safe browser flag set per machine:
/// - Normal machines (iGPU, hybrid iGPU+dGPU, dGPU-only) keep the full GPU
///   acceleration flags; `--force_high_performance_gpu` already biases
///   Chromium toward the discrete GPU on hybrid laptops.
/// - Machines with no display adapter at all (VMs without drivers, headless
///   rigs) drop the GPU flags so Chromium never spawns a GPU process that
///   can only fail.
///
/// Fail-safe: any registry read error returns `(1, true)` — keeping the full
/// flag set. A false "no GPU" verdict would be worse than a false "has GPU".
#[cfg(windows)]
pub fn display_adapter_info() -> Result<(usize, bool), String> {
    use std::ptr;

    const KEY_READ: u32 = 0x2001F;
    const ERROR_NO_MORE_ITEMS: i32 = 259;
    const REG_SZ: u32 = 1;
    const DISPLAY_CLASS: &str =
        "SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}";
    const HKEY_LOCAL_MACHINE: *mut c_void = 0x8000_0002 as *mut c_void;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            key: *mut c_void,
            sub_key: *const u16,
            reserved: u32,
            options: u32,
            result: *mut *mut c_void,
        ) -> i32;
        fn RegEnumKeyExW(
            key: *mut c_void,
            index: u32,
            name: *mut u16,
            name_len: *mut u32,
            reserved: *mut u32,
            class: *mut u16,
            class_len: *mut u32,
            last_write: *mut i64,
        ) -> i32;
        fn RegQueryValueExW(
            key: *mut c_void,
            value_name: *const u16,
            reserved: *mut u32,
            value_type: *mut u32,
            buffer: *mut u8,
            buffer_size: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: *mut c_void) -> i32;
    }

    unsafe fn read_string(key: *mut c_void, name: &str) -> Option<String> {
        let mut buf = vec![0u8; 512];
        let mut size = buf.len() as u32;
        let mut vtype = REG_SZ;
        let wname = wide(name);
        let rc = RegQueryValueExW(
            key,
            wname.as_ptr(),
            ptr::null_mut(),
            &mut vtype,
            buf.as_mut_ptr(),
            &mut size,
        );
        if rc != 0 || vtype != REG_SZ {
            return None;
        }
        let len = (size as usize).min(buf.len());
        let wchars: Vec<u16> = buf[..len]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let s = String::from_utf16_lossy(&wchars)
            .trim_end_matches('\0')
            .to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    let path = wide(DISPLAY_CLASS);
    let mut hkey = ptr::null_mut();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            path.as_ptr(),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if rc != 0 || hkey.is_null() {
        return Err(format!("display class key unavailable (rc={rc})"));
    }

    let mut count = 0usize;
    let mut discrete = false;
    let mut name_buf = [0u16; 260];
    let mut idx = 0u32;
    loop {
        let mut name_len = 0u32;
        let rc = unsafe {
            RegEnumKeyExW(
                hkey,
                idx,
                name_buf.as_mut_ptr(),
                &mut name_len,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if rc == ERROR_NO_MORE_ITEMS {
            break;
        }
        if rc != 0 {
            break;
        }
        idx += 1;
        // Adapter subkeys are named "0000".."000F" (4 hex chars).
        let sub: Vec<u16> = name_buf[..name_len as usize].iter().copied().collect();
        let sub_str = String::from_utf16_lossy(&sub);
        let looks_like_adapter =
            sub_str.len() == 4 && sub_str.chars().all(|c| c.is_ascii_hexdigit());
        if !looks_like_adapter {
            continue;
        }
        count += 1;
        let mut subkey = ptr::null_mut();
        let sw = wide(&sub_str);
        let rc2 = unsafe { RegOpenKeyExW(hkey, sw.as_ptr(), 0, KEY_READ, &mut subkey) };
        if rc2 == 0 && !subkey.is_null() {
            let (desc, vendor) = unsafe {
                (
                    read_string(subkey, "DriverDesc").unwrap_or_default(),
                    read_string(subkey, "VendorId").unwrap_or_default(),
                )
            };
            if is_discrete_gpu(&desc, &vendor) {
                discrete = true;
            }
            unsafe { RegCloseKey(subkey) };
        }
    }
    unsafe { RegCloseKey(hkey) };
    Ok((count, discrete))
}

#[cfg(not(windows))]
pub fn display_adapter_info() -> Result<(usize, bool), String> {
    Ok((1, true))
}

