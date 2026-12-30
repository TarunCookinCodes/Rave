use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=vendor/WebView2Loader.dll");

    // WebView2Loader.dll is loaded at process start by the WebView2 bindings.
    // Copy our vendored loader next to every produced executable (including test binaries).
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let loader = manifest_dir.join("vendor").join("WebView2Loader.dll");
    if !loader.exists() {
        return;
    }

    let out_dir = match env::var("OUT_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => return,
    };

    // OUT_DIR is inside target/<profile>/build/...; the profile dir is the
    // ancestor named after the active profile (debug/release/custom).
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());
    let Some(profile_dir) = out_dir
        .ancestors()
        .skip(1)
        .find(|a| a.file_name().and_then(|n| n.to_str()) == Some(profile.as_str()))
        .map(Path::to_path_buf)
    else {
        return;
    };
    copy_if_needed(&loader, &profile_dir.join("WebView2Loader.dll"));
    let deps = profile_dir.join("deps");
    let _ = fs::create_dir_all(&deps);
    copy_if_needed(&loader, &deps.join("WebView2Loader.dll"));

    // Embed the Rave logo as the executable's icon resource (Explorer/taskbar).
    println!("cargo:rerun-if-changed=vendor/rave.ico");
    println!("cargo:rerun-if-changed=vendor/rave.rc");
    let rc = manifest_dir.join("vendor").join("rave.rc");
    let ico = manifest_dir.join("vendor").join("rave.ico");
    if rc.exists() && ico.exists() && env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let res_obj = out_dir.join("rave_icon.res.o");
        let windres = env::var("WINDRES").unwrap_or_else(|_| "windres".to_string());
        let ok = std::process::Command::new(&windres)
            .arg("-i")
            .arg(&rc)
            .arg("-O")
            .arg("coff")
            .arg("-o")
            .arg(&res_obj)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok && res_obj.exists() {
            println!("cargo:rustc-link-arg-bins={}", res_obj.display());
        }
    }
}

fn copy_if_needed(src: &Path, dst: &Path) {
    if let Ok(meta) = fs::metadata(dst) {
        if meta.len() == fs::metadata(src).map(|m| m.len()).unwrap_or(0) {
            return;
        }
    }
    let _ = fs::copy(src, dst);
}
