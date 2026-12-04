use std::env;
use std::fs;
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
    println!("cargo:rerun-if-env-changed=KHITMEE_GIT_SHA");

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
    emit_git_rerun_hints(&manifest_dir);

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

    let rc_exe = match find_rc_exe() {
        Some(path) => path,
        None => {
            println!("cargo:warning=rc.exe not found; skipping Windows icon/manifest/version embedding");
            return;
        }
    };

    let shell_res = out_dir.join("khitmee-desktop.res");
    if compile_rc(&rc_exe, &assets_dir, &rc_file, &shell_res) {
        println!(
            "cargo:rustc-link-arg-bin=khitmee-desktop={}",
            shell_res.display()
        );
    }

    let version_rc = out_dir.join("khitmee-version.rc");
    let version_res = out_dir.join("khitmee-version.res");
    let version_source = render_version_resource(&manifest_dir);
    match fs::write(&version_rc, version_source) {
        Ok(()) => {
            if compile_rc(&rc_exe, &out_dir, &version_rc, &version_res) {
                println!(
                    "cargo:rustc-link-arg-bin=khitmee-desktop={}",
                    version_res.display()
                );
            }
        }
        Err(error) => {
            println!(
                "cargo:warning=failed to write generated version resource {}: {}",
                version_rc.display(),
                error
            );
        }
    }
}

fn compile_rc(rc_exe: &Path, current_dir: &Path, rc_file: &Path, res_file: &Path) -> bool {
    let status = Command::new(rc_exe)
        .current_dir(current_dir)
        .arg("/nologo")
        .arg("/fo")
        .arg(res_file)
        .arg(rc_file)
        .status();

    match status {
        Ok(status) if status.success() && res_file.is_file() => true,
        Ok(status) => {
            println!(
                "cargo:warning=rc.exe exited with status {} while compiling {}; resource embedding skipped",
                status,
                rc_file.display()
            );
            false
        }
        Err(error) => {
            println!(
                "cargo:warning=failed to launch rc.exe ({}): {}; resource embedding skipped",
                rc_exe.display(),
                error
            );
            false
        }
    }
}

fn render_version_resource(manifest_dir: &Path) -> String {
    let package_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let (major, minor, patch) = version_parts(&package_version);
    let numeric_version = format!("{major},{minor},{patch},0");
    let file_version = format!("{major}.{minor}.{patch}.0");
    let git_sha = git_sha(manifest_dir);
    let product_version = format!("{package_version}+{git_sha}");

    format!(
        r#"1 VERSIONINFO
FILEVERSION {numeric_version}
PRODUCTVERSION {numeric_version}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "Khitmee"
            VALUE "FileDescription", "Khitmee ERPNext Native Desktop"
            VALUE "FileVersion", "{file_version}"
            VALUE "InternalName", "khitmee-desktop"
            VALUE "OriginalFilename", "khitmee-desktop.exe"
            VALUE "ProductName", "Khitmee Desktop"
            VALUE "ProductVersion", "{product_version}"
            VALUE "GitCommit", "{git_sha}"
            VALUE "BuildMetadata", "git-commit={git_sha}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    )
}

fn version_parts(version: &str) -> (u64, u64, u64) {
    let core_end = version
        .find(|character| character == '-' || character == '+')
        .unwrap_or(version.len());
    let mut parts = version[..core_end]
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn git_sha(manifest_dir: &Path) -> String {
    if let Ok(value) = env::var("KHITMEE_GIT_SHA") {
        let value = sanitize_git_sha(&value);
        if !value.is_empty() {
            return value;
        }
    }

    git_output(manifest_dir, &["rev-parse", "HEAD"])
        .map(|value| sanitize_git_sha(&value))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn sanitize_git_sha(value: &str) -> String {
    value
        .trim()
        .chars()
        .filter(|character| character.is_ascii_hexdigit())
        .take(40)
        .collect()
}

fn git_output(manifest_dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(manifest_dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn emit_git_rerun_hints(manifest_dir: &Path) {
    let Some(git_dir) = git_output(manifest_dir, &["rev-parse", "--absolute-git-dir"]) else {
        return;
    };
    let git_dir = absolutize(manifest_dir, &git_dir);
    println!("cargo:rerun-if-changed={}", git_dir.join("HEAD").display());

    let Some(reference) = git_output(manifest_dir, &["symbolic-full-name", "HEAD"]) else {
        return;
    };
    if !reference.starts_with("refs/") {
        return;
    }
    let common_dir = git_output(manifest_dir, &["rev-parse", "--git-common-dir"])
        .map(|path| absolutize(&git_dir, &path))
        .unwrap_or_else(|| git_dir.clone());
    println!(
        "cargo:rerun-if-changed={}",
        common_dir.join(reference).display()
    );
}

fn absolutize(base: &Path, path: &str) -> PathBuf {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        path
    } else {
        base.join(path)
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
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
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
