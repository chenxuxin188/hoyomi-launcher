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
}
