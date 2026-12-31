//! Rave Setup Wizard — a small interactive first-run configurator.
//!
//! As a standalone binary (RaveSetup.exe) it asks the user a few questions,
//! writes %LOCALAPPDATA%\Rave\state.json, and can launch Rave afterwards.
//! Every answer is written through the same JSON shape Rave itself uses, so
//! the browser picks the settings up on its next start.
//!
//! Flags:
//!   --quick    accept all recommended defaults, no questions
//!   --reset    restore recommended defaults for the questions asked
//!   --launch   start Rave.exe right after finishing (looks next to this exe)
//!   --help     show usage

use std::io::{BufRead, Write};
use std::path::PathBuf;

fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("RAVE_DATA_DIR") {
        return PathBuf::from(d);
    }
    std::env::var_os("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("Rave"))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn read_state(path: &std::path::Path) -> serde_json::Value {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return serde_json::json!({}),
    };
    // Tolerate a UTF-8 BOM: editors and other tools sometimes write one, and
    // serde_json rejects it. Skip the 3 BOM bytes and try again before giving up.
    let parsed = serde_json::from_slice::<serde_json::Value>(&bytes).ok().or_else(|| {
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            serde_json::from_slice::<serde_json::Value>(&bytes[3..]).ok()
        } else {
            None
        }
    });
    parsed.unwrap_or_else(|| serde_json::json!({}))
}

fn flush() {
    let _ = std::io::stdout().flush();
}

fn ask_line(stdin: &mut dyn BufRead, prompt: &str) -> String {
    print!("{prompt}");
    flush();
    let mut line = String::new();
    if stdin.read_line(&mut line).unwrap_or(0) == 0 {
        return String::new();
    }
    line.trim().to_string()
}

fn ask<'a>(stdin: &mut dyn BufRead, prompt: &str, options: &[&'a str], current: Option<&'a str>) -> &'a str {
    loop {
        println!("{prompt}");
        for (i, o) in options.iter().enumerate() {
            let mark = if Some(*o) == current { " (current)" } else { "" };
            println!("  {:>2}. {o}{mark}", i + 1);
        }
        let def = current.unwrap_or(options[0]);
        let t = ask_line(stdin, &format!("Choice [1-{}] (default {def}): ", options.len()));
        if t.is_empty() {
            return def;
        }
        if let Some(n) = t.parse::<usize>().ok() {
            if n >= 1 && n <= options.len() {
                return options[n - 1];
            }
        }
        println!("Please type a number from 1 to {}.", options.len());
    }
}

fn ask_bool(stdin: &mut dyn BufRead, prompt: &str, current: bool) -> bool {
    let def = if current { "y" } else { "n" };
    loop {
        let t = ask_line(stdin, &format!("{prompt} [y/n] (default {def}): "));
        match t.to_lowercase().as_str() {
            "y" | "yes" => return true,
            "n" | "no" => return false,
            "" => return current,
            _ => println!("Type y or n."),
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let quick = args.iter().any(|a| a == "--quick");
    let reset = args.iter().any(|a| a == "--reset");
    let launch = args.iter().any(|a| a == "--launch");

    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("Rave Setup Wizard");
        println!("Usage: RaveSetup.exe [--quick] [--reset] [--launch]");
        println!("  --quick   Apply recommended defaults without questions");
        println!("  --reset   Reset the wizard questions to recommended values");
        println!("  --launch  Start Rave when the wizard finishes");
        return;
    }

    let dir = data_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        eprintln!("Could not create the Rave data folder: {}", dir.display());
        std::process::exit(1);
    }
    let state_path = dir.join("state.json");

    println!("Rave Setup Wizard");
    println!("Data folder: {}\n", dir.display());

    let mut state = read_state(&state_path);
    let mut settings = state
        .get("settings")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));

    let mut stdin = std::io::BufReader::new(std::io::stdin());

    // ---- Theme ----
    // --quick fills missing values with defaults and keeps anything the user
    // already configured; --reset forces the recommended defaults instead.
    let cur_theme = settings.get("theme").and_then(|v| v.as_str()).unwrap_or("dark");
    let theme = if reset {
        "dark".to_string()
    } else if quick {
        cur_theme.to_string()
    } else {
        ask(&mut stdin, "\nTheme?", &["dark", "light", "system"], Some(cur_theme)).to_string()
    };

    // ---- Search engine ----
    let engines: [&str; 5] = ["google", "duckduckgo", "bing", "brave", "ecosia"];
    let cur_engine = settings.get("search_engine").and_then(|v| v.as_str()).unwrap_or("google");
    let engine = if reset {
        "google".to_string()
    } else if quick {
        cur_engine.to_string()
    } else {
        ask(&mut stdin, "\nDefault search engine?", &engines, Some(cur_engine)).to_string()
    };

    // ---- Privacy & speed toggles ----
    let mut flags = settings.get("flags").cloned().unwrap_or_else(|| serde_json::json!({}));
    let (adblock, strip, mem_saver, restore, parallel, smooth) = if reset {
        (true, true, true, true, true, true)
    } else if quick {
        let cur = |v: Option<&serde_json::Value>, d: bool| v.and_then(|x| x.as_bool()).unwrap_or(d);
        (
            cur(settings.get("adblock_enabled"), true),
            cur(settings.get("strip_tracking_params"), true),
            cur(settings.get("memory_saver"), true),
            cur(settings.get("restore_tabs"), true),
            cur(flags.get("parallel_downloads"), true),
            cur(flags.get("smooth_animations"), true),
        )
    } else {
        let cur = |v: Option<&serde_json::Value>, d: bool| v.and_then(|x| x.as_bool()).unwrap_or(d);
        (
            ask_bool(&mut stdin, "\nAd-block the web (Shields)?", cur(settings.get("adblock_enabled"), true)),
            ask_bool(&mut stdin, "Strip tracking parameters from URLs?", cur(settings.get("strip_tracking_params"), true)),
            ask_bool(&mut stdin, "Memory Saver (sleep idle tabs)?", cur(settings.get("memory_saver"), true)),
            ask_bool(&mut stdin, "Restore tabs from last session?", cur(settings.get("restore_tabs"), true)),
            ask_bool(&mut stdin, "Parallel downloads (faster)?", cur(flags.get("parallel_downloads"), true)),
            ask_bool(&mut stdin, "Smooth animations?", cur(flags.get("smooth_animations"), true)),
        )
    };

    settings["theme"] = serde_json::json!(theme);
    settings["search_engine"] = serde_json::json!(engine);
    settings["adblock_enabled"] = serde_json::json!(adblock);
    settings["shields_enabled"] = serde_json::json!(adblock);
    settings["strip_tracking_params"] = serde_json::json!(strip);
    settings["memory_saver"] = serde_json::json!(mem_saver);
    settings["restore_tabs"] = serde_json::json!(restore);
    settings["bookmark_bar_visible"] = serde_json::json!(false);
    settings["allow_media_permissions"] = serde_json::json!(false);
    settings["migration_banner_dismissed"] = serde_json::json!(true);
    if settings.get("custom_engines").is_none() {
        settings["custom_engines"] = serde_json::json!([]);
    }
    flags["parallel_downloads"] = serde_json::json!(parallel);
    flags["smooth_animations"] = serde_json::json!(smooth);
    if flags.get("zoom_sites").is_none() {
        flags["zoom_sites"] = serde_json::json!({});
    }
    settings["flags"] = flags;

    state["settings"] = settings;
    state["setup_done"] = serde_json::json!(true);
    state["prefs_applied"] = serde_json::json!(true);
    state["defaults_migrated"] = serde_json::json!(true);
    if state.get("imported_once").is_none() {
        state["imported_once"] = serde_json::json!(false);
    }

    match serde_json::to_string_pretty(&state) {
        Ok(bytes) => {
            if let Err(e) = std::fs::write(&state_path, bytes) {
                eprintln!("Could not write {}: {e}", state_path.display());
                std::process::exit(1);
            }
            println!("\nSetup complete. Saved to {}", state_path.display());
            println!("  Theme:          {theme}");
            println!("  Search engine:  {engine}");
            println!("  Ad-blocking:    {}", if adblock { "on" } else { "off" });
            println!("  Memory Saver:   {}", if mem_saver { "on" } else { "off" });
            println!("  Restore tabs:   {}", if restore { "on" } else { "off" });
        }
        Err(e) => {
            eprintln!("Could not encode settings: {e}");
            std::process::exit(1);
        }
    }

    if launch {
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("Rave.exe")))
            .filter(|p| p.is_file());
        if let Some(exe) = exe {
            println!("Launching {}...", exe.display());
            let _ = std::process::Command::new(exe).spawn();
        } else {
            println!("(Rave.exe not found next to this wizard; start it manually.)");
        }
    } else {
        println!("\nStart Rave now: double-click Rave-Turbo.cmd (or Rave.exe).");
    }
}