use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let target = env::var("TARGET").unwrap();
    if !target.ends_with("-windows-msvc") {
        return;
    }

    let res = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("icon.res");
    let status = find_msvc_tools::find(&target, "rc.exe")
        .unwrap_or_else(|| Command::new("rc.exe"))
        .args(["/nologo", "/fo"])
        .arg(&res)
        .arg("assets/icon.rc")
        .status()
        .expect("Windows SDK resource compiler (rc.exe) required");
    assert!(status.success(), "failed to compile assets/icon.rc");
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
