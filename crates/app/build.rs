//! Embeds the application manifest (per-monitor-v2 DPI awareness, Common
//! Controls v6, `asInvoker`) through the MSVC linker, and — when the Windows
//! SDK's `rc.exe` can be found — the exe icon and version info. No extra
//! crates: a missing `rc.exe` only skips the icon (with a build warning).

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let manifest = dir.join("assets").join("commandeer.manifest");
    let icon = dir.join("assets").join("icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-env-changed=RC");

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        println!("cargo:warning=not an MSVC target: manifest and icon are not embedded");
        return;
    }

    // Our manifest carries the UAC level, so the linker must not add its own.
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    match find_rc() {
        Some(rc) => match compile_resources(&rc, &icon, &out) {
            Ok(res) => println!("cargo:rustc-link-arg-bins={}", res.display()),
            Err(e) => println!("cargo:warning=exe icon not embedded: {e}"),
        },
        None => println!("cargo:warning=rc.exe (Windows SDK) not found: exe icon not embedded"),
    }
}

fn compile_resources(rc: &Path, icon: &Path, out: &Path) -> Result<PathBuf, String> {
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let mut parts: Vec<u16> = version
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    parts.resize(4, 0);
    let commas = format!("{},{},{},{}", parts[0], parts[1], parts[2], parts[3]);
    let icon_path = icon.display().to_string().replace('\\', "\\\\");
    let script = format!(
        r#"#include <winver.h>
1 ICON "{icon_path}"
VS_VERSION_INFO VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEOS VOS_NT_WINDOWS32
FILETYPE VFT_APP
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Commandeer"
      VALUE "FileDescription", "Commandeer"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "commandeer"
      VALUE "OriginalFilename", "commandeer.exe"
      VALUE "ProductName", "Commandeer"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let rc_file = out.join("commandeer.rc");
    let res_file = out.join("commandeer.res");
    std::fs::write(&rc_file, script).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(rc);
    cmd.arg("/nologo");
    // rc needs the SDK include dirs for <winver.h>.
    for inc in sdk_include_dirs(rc) {
        cmd.arg("/I").arg(inc);
    }
    let status = cmd
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .map_err(|e| format!("running {}: {e}", rc.display()))?;
    if !status.success() {
        return Err(format!("{} failed ({status})", rc.display()));
    }
    Ok(res_file)
}

/// `rc.exe` from `%RC%`, `PATH`, or the newest Windows 10/11 SDK.
fn find_rc() -> Option<PathBuf> {
    if let Some(rc) = std::env::var_os("RC").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(rc);
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let root = sdk_root()?.join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("10."))
        })
        .collect();
    versions.sort_by_key(|p| version_key(p));
    for ver in versions.iter().rev() {
        for host in ["x64", "x86", "arm64"] {
            let candidate = ver.join(host).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn sdk_root() -> Option<PathBuf> {
    let pf86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from)?;
    let root = pf86.join("Windows Kits").join("10");
    root.is_dir().then_some(root)
}

fn version_key(p: &Path) -> Vec<u32> {
    p.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .split('.')
        .map(|s| s.parse().unwrap_or(0))
        .collect()
}

/// `Include\<ver>\{um,shared}` matching the `bin\<ver>\<host>\rc.exe` we found.
fn sdk_include_dirs(rc: &Path) -> Vec<PathBuf> {
    let Some(ver) = rc.parent().and_then(Path::parent).and_then(Path::file_name) else {
        return Vec::new();
    };
    let Some(root) = sdk_root() else { return Vec::new() };
    ["um", "shared"]
        .iter()
        .map(|d| root.join("Include").join(ver).join(d))
        .filter(|p| p.is_dir())
        .collect()
}
