<p align="center">
  <img src="vender/rave-logo.png" width="104" alt="Rave logo">
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="vender/rave-wordmark.png">
    <source media="(prefers-color-scheme: light)" srcset="vender/rave-wordmark-black.png">
    <img src="vendor/rave-wordmark.png" width="80" alt="Rave">
  </picture>
</p>

<p align="center">
  <b>A fast, private desktop browser for Windows, written in Rust.</b><br>
  Rave uses the WebView2 engine that comes with Windows. It does not ship its own copy of Chromium.
</p>

<p align="center">
  <a href="../../releases"><img src="https://img.shields.io/badge/version-0.3.0-turbo-e11d2e?style=for-the-badge" alt="Version 0.3.0-turbo"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT-2ea44f?style=for-the-badge" alt="License: MIT"></a>
  <a href="#download"><img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D6?style=for-the-badge&logo=windows&logoColor=white" alt="Platform: Windows 10 and 11"></a>
</p>
<p align="center">
  <img src="https://img.shields.io/badge/built%20with-Rust-DEA584?style=for-the-badge&logo=rust&logoColor=white" alt="Built with Rust">
  <img src="https://img.shields.io/badge/render%20engine-WebView2-0078D4?style=for-the-badge&logo=microsoftedge&logoColor=white" alt="Render engine: WebView2">
  <a href="#download"><img src="https://img.shields.io/badge/download-1.9%20MB-brightgreen?style=for-the-badge&logo=windows&logoColor=white" alt="Download size: 1.9 MB"></a>
</p>

---

## What is Rave?

Rave is a small browser with the layout you already know: tabs on top, a clean address bar,
a bookmarks bar, and a New Tab page with shortcuts. It looks like Brave on purpose. Under the
hood it is a Rust shell around the WebView2 runtime from Microsoft, so the whole browser is
one 1.9 MB executable instead of a 150 MB Chromium bundle.

It is made for people who want a fast, light browser that blocks ads and trackers, does not
need an account, and can bring their Brave bookmarks, history, passwords, and extensions along
in one click.

## Highlights

- **Tiny and fast.** One 1.9 MB exe and the WebView2 runtime that is already on your PC.
- **Private by default.** Rave Shields block ads and trackers with Brave's `adblock-rust`
  engine using EasyList and EasyPrivacy filters, and clean tracking parameters from links.
- **Bring your Brave data.** Import bookmarks, history, saved logins, cookies, search
  engines, and extensions from Brave. Brave is only read, never changed.
- **Easy on RAM.** Memory Saver puts inactive tabs to sleep and frees their memory.
- **Clean full screen.** Press F11 and the page fills the whole screen with no browser UI.
  A short hint shows for 3 seconds, Esc exits full screen, and F11 again brings the tabs
  and address bar back.
- **Saved logins that stay on your PC.** Passwords sit in a Windows DPAPI vault, not in the
  cloud.
- **No sync, no account.** All data stays in `%LOCALAPPDATA%\Rave` on this PC.

## Features

### Browsing

- Tab strip with close, duplicate, close others, and reopen closed tab.
- Private tabs (`Ctrl+Shift+N`): no history, no autofill, separate cookie jar.
- Address bar with suggestions from history, bookmarks, and search engines.
- Search engines: Brave Search by default, plus others and your own custom engines.
- Bookmarks bar with folders, history page, downloads page with progress and controls.
- Reopen tabs on startup (optional), one running Rave window at a time.
- New Tab page with a search box, top sites row, and a round shortcut dock.
- First-run setup wizard (`rave://welcome`): theme, search engine, and Brave import.

### Privacy and security

- Rave Shields panel in the address bar with per-site and global switches.
- Ad and tracker blocking with EasyList and EasyPrivacy, refreshed in the background.
- Tracking parameter cleanup (`utm_*`, `fbclid`, `gclid`, `msclkid`, `igshid`, and more).
- Camera and microphone access is off unless you turn it on in Settings.
- Saved passwords are encrypted with Windows DPAPI and offered by autofill in normal tabs.

### Brave import

From the menu or the setup wizard, Rave copies:

| Copied from Brave | Not copied |
| --- | --- |
| Bookmarks and folders | Brave Sync and sync chain |
| Browsing history | Brave Rewards, Wallet, VPN, Leo, Talk |
| Saved logins (re-sealed in Rave's vault) | Open tabs, tab groups, reading list |
| Cookies and signed-in sessions, when Brave is closed | Chrome Web Store installs |
| Search engine and browsing preferences | Brave branding, icons, and artwork |
| Installed extensions | Deep browser settings with no safe equivalent |

### Extensions

- Runs unpacked extensions in the same format Brave and Chrome use.
- Extensions imported from Brave are copied into Rave's extensions folder.
- Add, switch off, switch on, or remove extensions in `rave://extensions`.
- Extensions load when Rave starts. Some extensions that need browser APIs WebView2 does
  not provide may not work fully.

### Downloads

- Built-in downloads page (`Ctrl+J`) with progress, file path, status, and open, show,
  remove, and clear actions.
- Parallel downloads split files into parts with HTTP Range requests, then join them
  (on by default, up to 32 parts, configurable in `rave://flags`).
- If a server blocks parts, needs a sign-in cookie, or the link expires, Rave retries with
  one stream and then lets WebView2 download the file the normal browser way.
- Downloads that were cut off by closing Rave are shown as failed, not stuck on
  "Downloading".

### Performance and customization

- **Memory Saver:** sleeping tabs reload when you open them again.
- **Themes:** System, Light, or Dark.
- **Flags page** (`rave://flags`): parallel downloads, part count, smooth animations,
  Memory Saver delay, favicon service, and reset all.
- **Bookmarks bar:** show or hide with `Ctrl+Shift+B`.

## Download

Rave runs on **Windows 10 and Windows 11 (x64)**. It needs the **Microsoft Edge WebView2
Runtime**, which is already installed on Windows 10 and 11.

1. Download `Rave-0.3.0-turbo-windows-x64.zip` from [Releases](https://github.com/TarunCookinCodes/Rave/releases) or from the
   [`dist/`](dist/) folder.
2. Unzip it. Keep `Rave.exe` and `WebView2Loader.dll` in the same folder.
3. Run `Rave.exe`. The exe is packed with UPX, so it is about 1.9 MB on disk.

You can also pass a URL or search text:

```text
Rave.exe https://example.com
Rave.exe best rust tutorials
```

## Build from source

```sh
git clone https://github.com/TarunCookinCodes/Rave.git
cd Rave
```

Requirements:

- Windows 10 or 11 x64
- Rust with the GNU toolchain (`stable-x86_64-pc-windows-gnu`, set in `rust-toolchain.toml`)
- MinGW-w64 (`gcc` and `windres`) on your `PATH`, for example MSYS2's `mingw64/bin`
- Microsoft Edge WebView2 Runtime

```sh
cargo build --release
cargo test
```

The build creates `target/release/rave.exe` and copies `WebView2Loader.dll` next to it.
`build.rs` also embeds the Rave icon into the exe.

Rave patches `wry` for a few Windows details. The patched copy is in `vendor/wry` and is
wired in through `[patch.crates-io]` in `Cargo.toml`.

## Command line

```text
rave [options] [url | search terms...]

  -h, --help         Show help
  -V, --version      Show the version
      --probe-import Inspect the installed Brave profile and print what would be
                     imported. Read-only: nothing is changed.
```

Environment variables:

| Variable | Purpose |
| --- | --- |
| `RAVE_DATA_DIR` | Use a different data folder instead of `%LOCALAPPDATA%\Rave`. |
| `RAVE_BROWSER_ARGS` | Override the arguments passed to WebView2 (testing and debugging). |
| `RAVE_UPDATE_URL` | Update feed URL. See [Updates](#updates). |

## Internal pages

| Page | What it does |
| --- | --- |
| `rave://newtab` | New Tab with search, top sites, and shortcuts |
| `rave://history` | Browsing history with search and clear |
| `rave://bookmarks` | All bookmarks and folders |
| `rave://downloads` | Downloads |
| `rave://passwords` | Saved logins |
| `rave://extensions` | Extensions: add, switch, remove |
| `rave://settings` | Theme, search, privacy, Memory Saver, startup, Brave import |
| `rave://flags` | Experimental settings |
| `rave://about` | Version, WebView2 version, shortcuts, Brave import details |
| `rave://privacy` | Privacy page |
| `rave://terms` | Terms page |
| `rave://welcome` | Setup wizard |

## Keyboard shortcuts

| Action | Shortcut |
| --- | --- |
| New tab | `Ctrl+T` |
| New private tab | `Ctrl+Shift+N` |
| Close tab | `Ctrl+W` |
| Reopen closed tab | `Ctrl+Shift+T` |
| Next / previous tab | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Focus address bar | `Ctrl+L` |
| Reload page | `Ctrl+R` or `F5` |
| Back / forward | `Alt+Left` / `Alt+Right` |
| Home | `Alt+Home` |
| Bookmark page | `Ctrl+D` |
| History | `Ctrl+H` |
| Bookmarks | `Ctrl+Shift+O` |
| Downloads | `Ctrl+J` |
| Show bookmarks bar | `Ctrl+Shift+B` |
| Full screen | `F11` |
| Exit full screen | `Esc` or `F11` |
| Developer tools | `F12` or `Ctrl+Shift+I` |

Mouse back and forward buttons also work on pages.

## Updates

Rave can look for a newer version at startup and every 6 hours. It understands a simple
JSON feed (`{ "version", "url", "notes" }`) and the GitHub Releases API.

Update checks are off by default. Set the feed URL in `src/update.rs` (`UPDATE_FEED_URL`)
or with the `RAVE_UPDATE_URL` environment variable. A GitHub example:

```text
https://api.github.com/repos/TarunCookinCodes/Rave/releases/latest
```

When a newer version is found, Settings shows an **Update now** button that opens the
download.

## How it works

```text
+--------------------------------------------------------------+
| Chrome WebView (tab strip, address bar, bookmarks bar, pages) |
+--------------------------------------------------------------+
| One WebView2 child view per web tab                           |
| (hidden when inactive, sleeping when Memory Saver parks it)   |
+--------------------------------------------------------------+
| Rust host: tao window, wry/WebView2, IPC, storage, ad blocking |
+--------------------------------------------------------------+
```

- The browser UI in `ui/` is compiled into the exe and shown in a WebView that sits
  above the page area. In F11 full screen this WebView is hidden and the page WebView
  fills the whole window; a 3 second "Press Esc to exit full screen" hint shows on the
  page, and Esc exits full screen. Outside full screen the OS window region clips the
  chrome to the top bar and any open menu.
- Each web tab is its own WebView2 child view. Hidden tabs use the low memory usage
  level; the visible tab uses normal.
- Tabs, settings, bookmarks, history, passwords, and the session are stored as JSON files
  in `%LOCALAPPDATA%\Rave`.
- Ad blocking uses the `adblock` crate (Brave's `adblock-rust`) and injects cosmetic
  filtering into pages.

## Project layout

```text
src/         Rust source: window, tabs, IPC, storage, ad blocking, Brave import, updates
ui/          Browser UI and pages: HTML, CSS, JS (inlined into the exe at build time)
vendor/      Patched wry, WebView2Loader.dll, logos, app icon
dist/        Ready build: Rave.exe, WebView2Loader.dll, Rave-0.3.0-turbo-windows-x64.zip
build.rs     Copies WebView2Loader.dll and embeds the app icon
```

## Tech stack

- [Rust](https://www.rust-lang.org/) with [`tao`](https://crates.io/crates/tao) for the
  native window and [`wry`](https://crates.io/crates/wry) for WebView2 (vendored and patched).
- [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/) for page rendering.
- [`adblock`](https://crates.io/crates/adblock) (Brave's `adblock-rust`) for Shields.
- `serde`, `serde_json`, `url`, `aes-gcm`, `sha2`, `zip`, and Windows APIs through FFI.
- No bundled Chromium, no Electron, no web framework.

## Known limits

- Windows 10/11 x64 only.
- No sync, account, or mobile app. Data stays on this PC.
- Extension support depends on WebView2. Some Chrome APIs are missing.
- Brave-specific services (Rewards, Wallet, VPN, Leo, Talk) are not included.
- Some Brave data (open tabs, tab groups, reading list, deep settings) is not imported.
- Update checks need a feed URL.
- Cookies can only be imported while Brave is fully closed.

##  Build By STYK.DEV

## License

MIT. See `Cargo.toml` for the license field.

Rave is an independent project. It is not affiliated with, endorsed by, or derived from
Brave Software. Brave is a trademark of Brave Software, Inc. Microsoft Edge and WebView2 are
trademarks of Microsoft Corporation.

