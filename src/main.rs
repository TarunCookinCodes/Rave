#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adblock;
mod app;
mod appicon;
mod crypto;
mod inject;
mod migration;
mod model;
mod platform;
mod sqlite;
mod store;
mod update;
mod url_utils;
mod util;

use app::{App, UserEvent};
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event::StartCause;
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder};
use std::time::Instant;
use tao::platform::windows::WindowBuilderExtWindows;
use tao::window::{Window, WindowBuilder};

const WINDOW_TITLE: &str = "Rave";

#[cfg(windows)]
fn attach_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    unsafe {
        AttachConsole(0xFFFF_FFFF);
    }
}

#[cfg(not(windows))]
fn attach_console() {}

fn print_help() {
    if !cfg!(debug_assertions) {
        attach_console();
    }
    println!("Rave {}", app::APP_VERSION);
    println!("A fast, private desktop browser shell written in Rust, powered by WebView2.");
    println!();
    println!("USAGE:");
    println!("    rave [options] [url | search terms...]");
    println!();
    println!("OPTIONS:");
    println!("    -h, --help         Show this help");
    println!("    -V, --version      Show the version");
    println!("        --probe-import Inspect the installed Brave profile and print what would be");
    println!("                       imported. Reads only; nothing is changed.");
    println!();
    println!("ENVIRONMENT:");
    println!("    RAVE_DATA_DIR      Override the Rave data folder (default: %LOCALAPPDATA%\\Rave)");
}

fn probe_import() -> i32 {
    if !cfg!(debug_assertions) {
        attach_console();
    }
    let root = migration::default_brave_user_data();
    match migration::import_from_brave(&root) {
        Ok(bundle) => {
            println!("{}", migration::summary_json(&bundle.report));
            0
        }
        Err(e) => {
            eprintln!("import probe failed: {e}");
            1
        }
    }
}

fn startup_input(args: &[String]) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for a in args {
        let t = a.trim();
        if t.is_empty() || t.starts_with('-') {
            continue;
        }
        parts.push(t);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn center_on_primary(window: &Window, event_loop: &EventLoop<UserEvent>) {
    let Some(monitor) = event_loop.primary_monitor() else {
        return;
    };
    let msize = monitor.size();
    let mpos = monitor.position();
    let wsize = window.outer_size();
    if msize.width == 0 || msize.height == 0 || wsize.width == 0 || wsize.height == 0 {
        return;
    }
    let x = mpos.x as f64 + ((msize.width as f64 - wsize.width as f64) * 0.5).max(0.0);
    let y = mpos.y as f64 + ((msize.height as f64 - wsize.height as f64) * 0.5).max(0.0);
    window.set_outer_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
}

fn main() {
    util::mark_process_start();
    platform::set_high_priority();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Engine swap: RAVE_ENGINE_DIR points at ANY folder containing a full
    // Chromium/WebView2 engine (msedgewebview2.exe). When set, Rave loads that
    // engine instead of the system Evergreen runtime - this is how you replace
    // Chromium with a newer/faster build without recompiling.
    if let Ok(dir) = std::env::var("RAVE_ENGINE_DIR") {
        let p = std::path::PathBuf::from(&dir);
        if p.join("msedgewebview2.exe").is_file() {
            std::env::set_var("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", &dir);
        } else {
            eprintln!("RAVE_ENGINE_DIR ignored: no msedgewebview2.exe in {dir}");
        }
    }
    // Also support an engine folder next to the Rave executable.
    if std::env::var_os("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER").is_none() {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(engine) = exe.parent().map(|d| d.join("engine")) {
                if engine.join("msedgewebview2.exe").is_file() {
                    std::env::set_var(
                        "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER",
                        engine.to_string_lossy().as_ref(),
                    );
                }
            }
        }
    }

    if args.iter().any(|a| a == "--help" || a == "-h" || a == "/?") {
        print_help();
        return;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        if !cfg!(debug_assertions) {
            attach_console();
        }
        println!("Rave {}", app::APP_VERSION);
        return;
    }
    if args.iter().any(|a| a == "--probe-import") {
        std::process::exit(probe_import());
    }

    // Only one Rave window at a time; a second launch brings the first to the front.
    let _instance_guard = match platform::acquire_single_instance() {
        Some(handle) => handle,
        None => {
            util::dbg_log("exit: second instance detected (single-instance mutex held)");
            return;
        }
    };
    util::dbg_log("single-instance acquired; starting browser");

    if let Err(e) = run_browser(&args) {
        util::dbg_log(&format!("run_browser FAILED: {e}"));
        platform::message_box_error(&format!("{WINDOW_TITLE} couldn't start"), &e);
        std::process::exit(1);
    }
    util::dbg_log("run_browser returned normally (event loop ended)");
}

fn run_browser(args: &[String]) -> Result<(), String> {
    let paths = store::AppPaths::discover();
    paths.ensure()?;

    // Load every profile file at once on scoped worker threads: they are
    // independent, and the encrypted vault plus a large history can each take
    // tens of milliseconds. Doing them sequentially used to sit in front of the
    // whole startup; in parallel the slowest file sets the floor.
    let (state, bookmarks, history, session, vault_result) = std::thread::scope(|s| {
        let h1 = s.spawn(|| store::load_state(&paths));
        let h2 = s.spawn(|| store::load_bookmarks(&paths));
        let h3 = s.spawn(|| store::load_history(&paths));
        let h4 = s.spawn(|| store::load_session(&paths));
        let h5 = s.spawn(|| store::load_vault(&paths));
        (
            h1.join().expect("state load panicked"),
            h2.join().expect("bookmark load panicked"),
            h3.join().expect("history load panicked"),
            h4.join().expect("session load panicked"),
            h5.join().expect("vault load panicked"),
        )
    });
    let (credentials, vault_error) = match vault_result {
        Ok(v) => (v, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    let initial_input = startup_input(args);
    let auto_import = !state.imported_once;

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title(WINDOW_TITLE)
        .with_decorations(false)
        .with_undecorated_shadow(true)
        .with_visible(false)
        .with_resizable(true)
        .with_inner_size(LogicalSize::new(1280.0, 820.0))
        .with_min_inner_size(LogicalSize::new(760.0, 500.0))
        .with_window_icon(appicon::rave_icon())
        .build(&event_loop)
        .map_err(|e| format!("Could not create the Rave window: {e}"))?;

    center_on_primary(&window, &event_loop);

    let mut app = App::new(
        window,
        proxy,
        paths,
        state,
        bookmarks,
        history,
        credentials,
        vault_error,
        session,
        initial_input,
    )?;

    if auto_import {
        app.spawn_import();
    }

    util::dbg_log("entering event_loop.run");
    event_loop.run(move |event, _elwt, control_flow| {
        // Sleep until the next Memory Saver tick or a pending save.
        *control_flow = ControlFlow::WaitUntil(Instant::now() + app.time_until_next_wake());
        match event {
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                app.on_timer();
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                util::dbg_log("EXIT PATH: CloseRequested");
                app.shutdown();
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. },
                ..
            } => {
                app.on_window_resized();
            }
            Event::UserEvent(ev) => {
                app.handle_event(ev);
                if app.should_exit {
                    util::dbg_log("EXIT PATH: should_exit (chrome IPC quit/close)");
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::LoopDestroyed => {
                util::dbg_log("EXIT PATH: LoopDestroyed");
                app.shutdown();
            }
            _ => {}
        }
    });
    util::dbg_log("event_loop.run returned");
}
