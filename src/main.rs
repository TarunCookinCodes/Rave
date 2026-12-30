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
use std::time::{Duration, Instant};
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
    let args: Vec<String> = std::env::args().skip(1).collect();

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
        None => return,
    };

    if let Err(e) = run_browser(&args) {
        platform::message_box_error(&format!("{WINDOW_TITLE} couldn't start"), &e);
        std::process::exit(1);
    }
}

fn run_browser(args: &[String]) -> Result<(), String> {
    let paths = store::AppPaths::discover();
    paths.ensure()?;

    let state = store::load_state(&paths);
    let bookmarks = store::load_bookmarks(&paths);
    let history = store::load_history(&paths);
    let (credentials, vault_error) = match store::load_vault(&paths) {
        Ok(v) => (v, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    let session = store::load_session(&paths);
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
    app.show_window();

    event_loop.run(move |event, _elwt, control_flow| {
        // Wake every 20 seconds so Memory Saver can put idle tabs to sleep.
        *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_secs(20));
        match event {
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                app.memory_saver_tick();
                app.update_tick();
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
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
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::LoopDestroyed => {
                app.shutdown();
            }
            _ => {}
        }
    });
}
