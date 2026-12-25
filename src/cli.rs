//! The command line: the commands the exe runs without its window, how each
//! is used, and what a first argument is taken for.
//!
//! One table says which commands there are, so that none can be run and be
//! missing from `hoyomi help`, or be listed there and not run. What the
//! commands print is English, as all of the command line is.

use crate::{bench, channel, gamecfg, manifest, setup, task, update, version, video};
use anyhow::{bail, Result};

/// A command: `hoyomi <name> <arguments>`.
pub struct Command {
    pub name: &'static str,
    /// What follows the name, and what the command does, in a line. `None`
    /// for one that is run and not listed: those are for whoever builds,
    /// tests and releases the launcher, and say themselves how they are used.
    listed: Option<(&'static str, &'static str)>,
    run: fn(&[String]) -> Result<()>,
}

impl Command {
    pub fn run(&self, args: &[String]) -> Result<()> {
        (self.run)(args)
    }
}

/// What the four tasks on a game's folder take.
const TASK: &str = "<biz> --dir <folder> [--region global|cn|bilibili] [--server <game id>] [--lang zh-cn] [--conns N]";

const COMMANDS: &[Command] = &[
    Command {
        name: "install",
        listed: Some((
            "<biz> --dir <folder> [--region global|cn|bilibili] [--server <game id>] [--lang zh-cn] [--conns N] [--reuse <folder>]",
            "install a game, or go on with an install",
        )),
        run: |args| bench::run_task(args, task::TaskKind::Install),
    },
    Command { name: "update", listed: Some((TASK, "update an installed game")), run: |args| bench::run_task(args, task::TaskKind::Update) },
    Command { name: "repair", listed: Some((TASK, "verify a game's files and repair them")), run: |args| bench::run_task(args, task::TaskKind::Repair) },
    Command { name: "preload", listed: Some((TASK, "pre-download the next version")), run: |args| bench::run_task(args, task::TaskKind::Preload) },
    Command { name: "uninstall", listed: Some(("--dir <game folder>", "remove what the launcher installed in a folder")), run: uninstall },
    Command {
        name: "servers",
        listed: Some(("[--lang zh-cn|en-us|ja-jp|ko-kr]", "list every game, its servers and the id it has on each")),
        run: bench::servers,
    },
    Command {
        name: "gamecfg",
        listed: Some(("<biz> [--region global|cn] [--undo] [--set name=value ...] [--text-lang code] [--voice-lang code]", "show or change a game's own settings")),
        run: gamecfg::cli,
    },
    Command {
        name: "channel-sdk",
        listed: Some(("<biz, e.g. hk4e_cn> --dir <game folder> [--fresh]", "bring the sign-in component of a Bilibili edition up to date")),
        run: channel::cli,
    },
    Command { name: "move-folder", listed: Some(("<from> <to>", "move a folder the way a game is moved")), run: task::move_cli },
    Command {
        name: "bench",
        listed: Some((
            "<biz e.g. hk4e_global> [--region global|cn] [--secs N] --dir <folder> [--conns N] [--no-adaptive] [--limit-mb N] [--lang zh-cn]",
            "download for a while and report how fast it went",
        )),
        run: bench::run,
    },
    Command {
        name: "self-install",
        listed: Some(("<folder> [--no-shortcuts]", "install the launcher itself, without the window (no shortcuts either while HOYOMI_DATA_DIR is set)")),
        run: setup::cli,
    },
    Command {
        name: "self-uninstall",
        listed: Some(("[--ask]", "uninstall the launcher; games and settings are kept (--ask: ask first, in a window)")),
        run: setup::uninstall_cli,
    },
    Command { name: "self-update", listed: Some(("[--check]", "update the launcher (--check: only look for a newer one)")), run: update::cli },
    Command { name: "version", listed: Some(("", "print the launcher's version")), run: print_version },
    Command { name: "video-test", listed: None, run: video::cli },
    // For whoever releases the launcher: see `manifest`.
    Command { name: "new-update-key", listed: None, run: manifest::new_key_cli },
    Command { name: "sign-update", listed: None, run: manifest::sign_cli },
];

/// `hoyomi uninstall --dir <game folder>`: remove what the launcher put there.
fn uninstall(args: &[String]) -> Result<()> {
    match args {
        [flag, dir] if flag == "--dir" => task::uninstall(std::path::Path::new(dir)).map(|left| match left.files {
            0 => println!("uninstalled"),
            files => println!("uninstalled; what the launcher did not install is still in {}: {} in {} file(s)", dir, crate::util::fmt_bytes(left.bytes), files),
        }),
        _ => bail!("{}", usage("uninstall")),
    }
}

fn print_version(_args: &[String]) -> Result<()> {
    println!("{}", version::CURRENT);
    Ok(())
}

fn command(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// How the command `name` is used, for it to say when it is given
/// something else: `usage: hoyomi uninstall --dir <game folder>`.
pub fn usage(name: &str) -> String {
    let arguments = command(name).and_then(|c| c.listed).map_or("", |(arguments, _)| arguments);
    format!("usage: hoyomi {} {}", name, arguments).trim_end().to_string()
}

/// `usage` for the command that runs a task of `kind` on a game's folder.
pub fn task_usage(kind: task::TaskKind) -> String {
    usage(match kind {
        task::TaskKind::Install => "install",
        task::TaskKind::Update => "update",
        task::TaskKind::Repair => "repair",
        task::TaskKind::Preload => "preload",
        task::TaskKind::Move => "move-folder",
    })
}

/// What the first argument of a start asks for.
pub enum First<'a> {
    /// The launcher's window: no argument, or an option of the window's.
    Window,
    /// The list of commands.
    Help,
    Run(&'static Command),
    /// Nothing the launcher knows: a command mistyped, most likely.
    Unknown(&'a str),
}

pub fn classify(first: Option<&str>) -> First<'_> {
    match first {
        None => First::Window,
        Some("help" | "--help" | "-h" | "/?") => First::Help,
        Some("--version" | "-V") => command("version").map_or(First::Help, First::Run),
        Some(name) => match command(name) {
            Some(command) => First::Run(command),
            // An option is the window's to make something of (`--portable`),
            // and so is one that a later version knows and this one does not.
            None if name.starts_with("--") => First::Window,
            None => First::Unknown(name),
        },
    }
}

/// What `hoyomi help` prints.
pub fn help() -> String {
    let mut text = format!(
        "hoyoMI Launcher {}\n\n\
         usage: hoyomi [--portable]\n\
         \x20   Open the launcher. --portable: run it where the exe is, without installing it.\n\
         usage: hoyomi <command> [arguments]\n\
         \x20   Run one of the commands below, without the window.\n\ncommands:\n",
        version::CURRENT
    );
    for (name, arguments, about) in COMMANDS.iter().filter_map(|c| c.listed.map(|(arguments, about)| (c.name, arguments, about))) {
        text.push_str(format!("  {} {}", name, arguments).trim_end());
        text.push_str(&format!("\n      {}\n", about));
    }
    text.push_str(
        "  help\n      print this list\n\n\
         <biz> names a game and its region, such as hk4e_global, hkrpg_cn, nap_global or bh3_global;\n\
         `hoyomi servers` lists them all.\n\
         The launcher is a windowed program: PowerShell shows what a command prints only when it is\n\
         run as  cmd /c \"hoyomi <command> ...\"\n",
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(first: Option<&str>) -> &'static str {
        match classify(first) {
            First::Window => "window",
            First::Help => "help",
            First::Run(command) => command.name,
            First::Unknown(_) => "unknown",
        }
    }

    #[test]
    fn a_first_argument_is_a_command_a_wish_for_help_or_a_mistake() {
        // Every command is run by its name, and by no other.
        for command in COMMANDS {
            assert_eq!(kind(Some(command.name)), command.name);
        }
        for asked in ["help", "--help", "-h", "/?"] {
            assert_eq!(kind(Some(asked)), "help", "{}", asked);
        }
        assert_eq!(kind(Some("--version")), "version");
        assert_eq!(kind(Some("-V")), "version");
        // The window: nothing asked, or one of its own options.
        assert_eq!(kind(None), "window");
        assert_eq!(kind(Some("--portable")), "window");
        assert_eq!(kind(Some("--an-option-of-a-later-version")), "window");
        // A command mistyped, where the window used to open without a word.
        for mistyped in ["instal", "Install", "self_update", "-portable", "/h", "", "D:\\Games"] {
            assert_eq!(kind(Some(mistyped)), "unknown", "{:?}", mistyped);
        }
        // What the launcher runs itself with, with administrator rights,
        // is seen to before any of this and is nobody's to type.
        for own in [crate::access::GRANT_CMD, setup::INSTALL_CMD, setup::REMOVE_CMD, setup::PROTECT_CMD, update::APPLY_CMD] {
            assert_eq!(kind(Some(own)), "unknown", "{}", own);
        }
    }

    #[test]
    fn the_help_lists_what_a_user_runs_and_nothing_else() {
        let help = help();
        for command in COMMANDS {
            let line = format!("\n  {}", command.name);
            let found = help.match_indices(&line).any(|(at, _)| help[at + line.len()..].starts_with([' ', '\n']));
            assert_eq!(found, command.listed.is_some(), "{}", command.name);
        }
        assert!(help.contains("--portable") && help.contains("cmd /c"));
        assert!(help.is_ascii(), "a console need not show anything else");
        // No name twice: the second would never be run.
        let mut names: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), COMMANDS.len());
    }

    #[test]
    fn a_command_says_how_it_is_used_in_the_words_of_the_list() {
        assert_eq!(usage("uninstall"), "usage: hoyomi uninstall --dir <game folder>");
        assert_eq!(usage("move-folder"), "usage: hoyomi move-folder <from> <to>");
        assert_eq!(usage("version"), "usage: hoyomi version");
        assert!(usage("install").ends_with("[--reuse <folder>]") && usage("update").starts_with("usage: hoyomi update <biz> --dir <folder>"));
        assert!(help().contains(usage("bench").trim_start_matches("usage: hoyomi ")));
    }
}
