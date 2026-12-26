#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod access;
mod api;
mod app;
mod awake;
mod bench;
mod cache;
mod channel;
mod convert;
mod cli;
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
mod thai;
mod titles;
mod tray;
mod trust;
mod ui;
mod update;
mod util;
mod version;
mod video;

use i18n::Text;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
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
    // What the first argument asks for: see `cli`. Anything that is neither
    // a command nor an option used to open the window without a word.
    match cli::classify(args.first().map(|s| s.as_str())) {
        cli::First::Window => {}
        cli::First::Help => {
            attach_console();
            print!("{}", cli::help());
            return;
        }
        cli::First::Run(command) => {
            attach_console();
            if let Err(e) = command.run(&args[1..]) {
                eprintln!("error: {:#}", e);
                std::process::exit(1);
            }
            return;
        }
        cli::First::Unknown(asked) => {
            let console = attach_console();
            eprintln!("error: unknown command: {}\n\n{}", asked, cli::help());
            if !console {
                // Started from a shortcut someone edited, say: nowhere to
                // read that, and the launcher would simply not come up.
                let lang = settings::Settings::load().language;
                setup::message_box(&i18n::tr1(
                    lang,
                    Text::HoyomiLauncherDoesNotKnow,
                    asked,
                ));
            }
            std::process::exit(2);
        }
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
            // Already running (perhaps hidden behind its tray icon): that
            // one shows its window. Unless it is on its way out, as when it
            // was quit a moment ago to be started again: then this one
            // takes its place once it has gone (see `instance`).
            let found = std::time::Instant::now();
            let waited = !instance::acquire();
            if waited && !instance::show_or_take_over(std::time::Duration::from_secs(8)) {
                return;
            }
            // Not before: until here there may be another launcher, in the
            // middle of updating itself.
            setup::clean_up();
            log::start();
            let how = if setup::is_installed_copy() { "installed" } else { "not installed" };
            note!("hoyoMI Launcher {} started ({})", version::CURRENT, how);
            if waited {
                note!("the launcher before this one was on its way out: waited {} ms for it to go", found.elapsed().as_millis());
            }
            if let Some(why) = instance::trouble() {
                note!("{}", why);
            }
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
        // Started by a double click there is no console to read that on:
        // a box, in the language of the interface that did not come up.
        let lang = settings::Settings::load().language;
        let lead = i18n::tr(lang, Text::HoyomiLauncherCouldNotStart);
        setup::message_box(&format!("{}\n\n{:#}", lead, e));
        std::process::exit(1);
    }
}

/// Release builds are GUI-subsystem; attach to the parent console for CLI use.
/// Output that is already redirected to a pipe or file is left alone: attaching
/// then would send it to the console instead. Returns whether there is
/// anywhere for output to go: not when the launcher was started by a double
/// click or a shortcut.
fn attach_console() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{
            AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        };
        let h = GetStdHandle(STD_ERROR_HANDLE);
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return AttachConsole(ATTACH_PARENT_PROCESS) != 0;
        }
    }
    true
}
