#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod access;
mod api;
mod app;
mod awake;
mod bench;
mod channel;
mod failure;
mod fsx;
mod gamecfg;
mod gfx;
mod handover;
mod i18n;
mod installer;
mod instance;
mod launch;
mod log;
mod manifest;
mod news;
mod reg;
mod reuse;
mod settings;
mod shell;
mod setup;
mod sophon;
mod task;
mod textures;
mod titles;
mod tray;
mod ui;
mod update;
mod util;
mod version;
mod video;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Headless commands: `hoyomi bench|install|update|repair <biz> --dir <folder> ...`
    // The steps the launcher runs itself for with administrator rights: see `access`.
    let step = |done: anyhow::Result<()>| if done.is_ok() { 0 } else { 1 };
    let code = match args.first().map(|s| s.as_str()) {
        Some(access::GRANT_CMD) => Some(step(access::grant_dir_cli(&args[1..]))),
        Some(setup::INSTALL_CMD) => Some(step(setup::install_elevated(&args[1..]))),
        Some(setup::REMOVE_CMD) => Some(step(setup::remove_here())),
        Some(setup::PROTECT_CMD) => Some(step(setup::protect_elevated(&args[1..]))),
        Some(update::APPLY_CMD) => Some(update::apply_elevated(&args[1..]) as i32),
        _ => None,
    };
    if let Some(code) = code {
        std::process::exit(code);
    }
    let is_cli = matches!(
        args.first().map(|s| s.as_str()),
        Some("bench" | "install" | "update" | "repair" | "preload" | "uninstall" | "servers" | "channel-sdk" | "gamecfg" | "move-folder" | "video-test" | "self-install" | "self-uninstall" | "self-update" | "new-update-key" | "sign-update" | "version")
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
        // `hoyomi uninstall --dir <game folder>`: remove what the launcher put there.
        Some("uninstall") => Some(match &args[1..] {
            [flag, dir] if flag == "--dir" => task::uninstall(std::path::Path::new(dir)),
            _ => Err(anyhow::anyhow!("usage: hoyomi uninstall --dir <game folder>")),
        }),
        Some("gamecfg") => Some(gamecfg::cli(&args[1..])),
        Some("channel-sdk") => Some(channel::cli(&args[1..])),
        Some("servers") => Some(bench::servers(&args[1..])),
        Some("move-folder") => Some(task::move_cli(&args[1..])),
        Some("video-test") => Some(video::cli(&args[1..])),
        Some("self-install") => Some(setup::cli(&args[1..])),
        Some("self-uninstall") => Some(setup::uninstall_cli(&args[1..])),
        Some("self-update") => Some(update::cli(&args[1..])),
        // For whoever releases the launcher: see `manifest`.
        Some("new-update-key") => Some(manifest::new_key_cli(&args[1..])),
        Some("sign-update") => Some(manifest::sign_cli(&args[1..])),
        Some("version") => {
            println!("{}", version::CURRENT);
            Some(Ok(()))
        }
        _ => None,
    };
    if let Some(res) = cli {
        if let Err(e) = res {
            eprintln!("error: {:#}", e);
            std::process::exit(1);
        }
        return;
    }
    // HOYOMI_DEBUG_PAGE=installer shows the installer window whatever is
    // installed (used for UI testing).
    let startup = match std::env::var("HOYOMI_DEBUG_PAGE").as_deref() {
        Ok("installer") => setup::Startup::Installer,
        _ => setup::on_startup(),
    };
    let window = match startup {
        // The installed copy has been started in this one's place.
        setup::Startup::Exit => return,
        setup::Startup::Installer => installer::run(),
        setup::Startup::Run => {
            if !instance::acquire() {
                // Already running (perhaps hidden behind its tray icon).
                instance::show_running();
                return;
            }
            log::start();
            let how = if setup::is_installed_copy() { "installed" } else { "not installed" };
            note!("hoyoMI Launcher {} started ({})", version::CURRENT, how);
            // From before there was a log to say it in: see `setup::on_startup`.
            if let Some(why) = setup::entry_failure() {
                note!("{}", why);
            }
            let window = ui::run();
            note!("closed");
            window
        }
    };
    if let Err(e) = window {
        note!("could not start: {:#}", e);
        attach_console();
        eprintln!("error: {:#}", e);
        // Started by a double click there is no console to read that on.
        setup::message_box(&format!("hoyoMI Launcher could not start.\n\n{:#}", e));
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
