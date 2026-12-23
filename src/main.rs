#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod access;
mod api;
mod app;
mod bench;
mod fsx;
mod launch;
mod settings;
mod sophon;
mod task;
mod textures;
mod ui;
mod util;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Headless commands: `hoyomi bench|install|update|repair <biz> --dir <folder> ...`
    // Elevated helper run: see `access::ensure_writable`.
    if args.first().map(|s| s.as_str()) == Some(access::GRANT_CMD) {
        std::process::exit(match access::grant_dir_cli(&args[1..]) {
            Ok(()) => 0,
            Err(_) => 1,
        });
    }
    let is_cli = matches!(
        args.first().map(|s| s.as_str()),
        Some("bench" | "install" | "update" | "repair" | "preload")
    );
    if is_cli {
        attach_console();
    }
    let cli = match args.first().map(|s| s.as_str()) {
        Some("bench") => Some(bench::run(&args[1..])),
        Some("install") => Some(bench::run_task(&args[1..], task::TaskKind::Install)),
        Some("update") => Some(bench::run_task(&args[1..], task::TaskKind::Update)),
        Some("repair") => Some(bench::run_task(&args[1..], task::TaskKind::Repair)),
        Some("preload") => Some(bench::run_task(&args[1..], task::TaskKind::Preload)),
        _ => None,
    };
    if let Some(res) = cli {
        if let Err(e) = res {
            eprintln!("error: {:#}", e);
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = ui::run() {
        attach_console();
        eprintln!("error: {:#}", e);
        std::process::exit(1);
    }
}

/// Release builds are GUI-subsystem; attach to the parent console for CLI use.
/// Output that is already redirected to a pipe or file is left alone: attaching
/// then would send it to the console instead.
fn attach_console() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{
            AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        };
        let h = GetStdHandle(STD_ERROR_HANDLE);
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}
