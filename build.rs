//! Gives the exe what Windows shows of it without running it (its icon, and
//! on the Details page of its properties and in Task Manager its name and
//! version) and has Media Foundation loaded late.

use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    // The version is Cargo.toml's.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let target = env::var("TARGET").unwrap();
    if !target.ends_with("-windows-msvc") {
        return;
    }

    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let script = out.join("hoyomi.rc");
    fs::write(&script, resources()).expect("could not write the resource script");
    let res = out.join("hoyomi.res");
    let status = find_msvc_tools::find(&target, "rc.exe")
        .unwrap_or_else(|| Command::new("rc.exe"))
        // The icon is named from the folder Cargo.toml is in.
        .args(["/nologo", "/i"])
        .arg(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .arg("/fo")
        .arg(&res)
        .arg(&script)
        .status()
        .expect("Windows SDK resource compiler (rc.exe) required");
    assert!(status.success(), "failed to compile {}", script.display());
    println!("cargo:rustc-link-arg-bin=hoyomi={}", res.display());

    // Media Foundation plays the video wallpaper and nothing else, and the
    // N and KN editions of Windows come without it: an exe that names its
    // DLLs among those to load at start is refused there by Windows before
    // a line of it has run. They are loaded when first called instead
    // (`delayimp.lib` holds the code that does it), and `video` asks
    // whether they are there before it calls.
    for dll in ["mfplat.dll", "mfreadwrite.dll"] {
        println!("cargo:rustc-link-arg-bin=hoyomi=/DELAYLOAD:{}", dll);
    }
    println!("cargo:rustc-link-arg-bin=hoyomi=delayimp.lib");
}

/// The resource script: the icon, and the version as Windows keeps it.
///
/// The icon is resource 1 because the tray loads it by that number
/// (`src/tray.rs`). The version is there twice, as Windows wants it: four
/// numbers, which have no room for `-beta` (the flag for a pre-release
/// stands in for it), and the text, which is the version as the launcher
/// itself gives it. A loose hoyomi.exe (in Downloads, attached to a report)
/// then says what it is; without this only an installed one does, through
/// its entry in the list of installed apps.
fn resources() -> String {
    let var = |name: &str| env::var(name).unwrap();
    let version = var("CARGO_PKG_VERSION");
    let numbers = format!("{},{},{},0", var("CARGO_PKG_VERSION_MAJOR"), var("CARGO_PKG_VERSION_MINOR"), var("CARGO_PKG_VERSION_PATCH"));
    // VS_FF_PRERELEASE.
    let flags = if var("CARGO_PKG_VERSION_PRE").is_empty() { "0x0L" } else { "0x2L" };
    // 0x40004 is VOS_NT_WINDOWS32, file type 1 an application; 040904B0 and
    // its twin at the end say the texts are English, in Unicode.
    format!(
        r#"1 ICON "assets/icon.ico"

1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEFLAGSMASK 0x3fL
FILEFLAGS {flags}
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "hoyoMI Launcher"
            VALUE "ProductName", "hoyoMI Launcher"
            VALUE "FileVersion", "{version}"
            VALUE "ProductVersion", "{version}"
            VALUE "InternalName", "hoyomi"
            VALUE "OriginalFilename", "hoyomi.exe"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    )
}
