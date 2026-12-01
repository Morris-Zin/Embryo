use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    std::env::set_var("SLINT_ENABLE_EXPERIMENTAL_FEATURES", "testable");
    let config = slint_build::CompilerConfiguration::new().with_debug_info(true);
    slint_build::compile_with_config("ui/app.slint", config).expect("compile Slint UI");

    embed_windows_resources();
}

fn embed_windows_resources() {
    println!("cargo:rerun-if-changed=assets/khitmee.ico");
    println!("cargo:rerun-if-changed=assets/khitmee-desktop.manifest");
    println!("cargo:rerun-if-changed=assets/khitmee-desktop.rc");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }

    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => return,
    };
    let assets_dir = manifest_dir.join("assets");
    let rc_file = assets_dir.join("khitmee-desktop.rc");
    if !rc_file.is_file() {
        println!(
            "cargo:warning=Windows resource script not found at {}; skipping icon/manifest embedding",
            rc_file.display()
        );
        return;
    }

    let out_dir = match env::var("OUT_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => return,
    };
    let res_file = out_dir.join("khitmee-desktop.res");

    let rc_exe = match find_rc_exe() {
        Some(path) => path,
        None => {
            println!("cargo:warning=rc.exe not found; skipping Windows icon/manifest embedding");
            return;
        }
    };

    let status = Command::new(&rc_exe)
        .current_dir(&assets_dir)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    match status {
        Ok(s) if s.success() && res_file.is_file() => {
            println!(
                "cargo:rustc-link-arg-bin=khitmee-desktop={}",
                res_file.display()
            );
        }
        Ok(s) => {
            println!(
                "cargo:warning=rc.exe exited with status {}; skipping Windows icon/manifest embedding",
                s
            );
        }
        Err(err) => {
            println!(
                "cargo:warning=failed to launch rc.exe ({}): {}; skipping Windows icon/manifest embedding",
                rc_exe.display(),
                err
            );
        }
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = std::fs::read_dir(kits_bin).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.is_dir())
        .collect();
    versions.sort();
    versions.reverse();

    for version_dir in versions {
        let candidate = version_dir.join("x64").join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}
