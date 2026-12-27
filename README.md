# hoyoMI Launcher

**English** | [简体中文](README.zh-CN.md)

A third-party launcher for miHoYo / HoYoverse games, written in Rust. The interface is native (laid out by egui, drawn with Direct3D 11, no WebView), and downloads use the official Sophon chunk protocol, built to fill the available bandwidth at a steady speed.

> Unofficial project, not affiliated with miHoYo / HoYoverse. Its features and its Sophon implementation draw on [Collapse Launcher](https://github.com/CollapseLauncher/Collapse).

The launcher is in beta. What changed in each version is in [CHANGELOG.md](CHANGELOG.md).

## Download and install

Download `hoyomi.exe` from [Releases](https://github.com/chenxuxin188/hoyomi-launcher/releases) (one file, about 8 MB, no runtime needed) and run it.

- **First run** opens an install window; the default folder is `C:\Program Files\hoyoMI Launcher`. Installing into Program Files asks for administrator rights, and so does each launcher update: the launcher's own folder stays closed to other programs. Installing games asks once, for the `Games` folder, and not again.
- **Updates**: the launcher checks for new versions by itself and updates from its settings (About and updates). Running a newly downloaded exe also works: it replaces the installed copy. Where GitHub does not answer, the launcher goes through the proxy set in Windows, and then asks public mirrors of GitHub (listed in [`update-mirrors.txt`](update-mirrors.txt)); what a mirror hands out is used only if it matches the update list the project signs. A mirror learns no more than that somebody is fetching the launcher.
- **Without installing**: start it with `--portable`.
- **Uninstall**: under Settings → About and updates, or from the installed apps of Windows (Settings → Apps). The launcher, its shortcuts and its cache of pictures and wallpaper videos are removed; games, settings, backups and the log stay.

## Features

- **Games**: every game in the HoYoPlay catalog (Genshin Impact, Honkai: Star Rail, Zenless Zone Zero, Honkai Impact 3rd and others). Each game has its own choice of server, in a box next to its name: global, mainland China, Bilibili where the game has a Bilibili edition (Genshin Impact, Honkai: Star Rail, Zenless Zone Zero), and each of the five servers Honkai Impact 3rd has outside China. Install, update, pre-download, verify and repair, move, uninstall. Games installed by another launcher can be taken over ("Locate existing install" under the Install button).
- **Downloads**: an update fetches only the chunks that changed. After a pause, a lost connection or closing the launcher, a download continues from the chunks it already has; after a crash or power cut of the computer, or when the drive or network share went from under a download, the files are checked first. While nothing gets through, the download says why and keeps trying. A speed limit (for all downloads together), the connections and the buffer memory (both under Advanced) can be set under Settings → Downloads, and what downloads do while a game started from the launcher runs: carry on, keep to a speed, or pause.
- **A second server of a game**: the files it shares with a server that is installed already are copied from there, each one checked, and only the rest is downloaded. A Bilibili edition needs next to nothing downloaded beside the official one.
- **Converting a game to another server**: Genshin Impact, Honkai: Star Rail and Petit Planet can instead be converted where they are installed, so that the game is on the disk once: only the files that differ between the two servers are downloaded, and those replaced are kept in the game folder for converting back. They are only used where the server's current version still has a file of exactly that content, and are cleared out as new versions leave them behind.
- **Starting a game**: display mode (as set in the game, fullscreen, windowed or borderless), custom resolution, extra arguments, play time.
- **In-game settings**: text language, voice language, graphics quality, frame rate and volume can be changed without starting the game, and voice packs added or removed, which happens when Apply is pressed (what each game supports is under Notes). What was saved is applied again before each start, and the last save can be undone.
- **Home page**: the game's wallpaper (as video where the game has one), banners with their titles, events, notices and news.
- **In the tray**: while it is in the tray or minimized, the launcher asks for new versions every half hour and says in a notification when an installed game has one, when a pre-download has opened or when a newer launcher is out; a click opens it there (can be turned off under Settings → About and updates). A task that ends meanwhile is announced with the name of its game. The icon's tooltip has a line for each task, and its menu starts an installed game and pauses or resumes all downloads.
- **Interface**: in the fifteen text languages of the games: 简体中文, 繁體中文, English, 日本語, 한국어, Français, Deutsch, Español, Português, Русский, ภาษาไทย, Tiếng Việt, Bahasa Indonesia, Türkçe and Italiano. The first start follows the Windows display language, falling back to English. Content and links for the global servers come in the chosen language. You choose which games the left rail shows. The window size can be locked to 1280×720, 1600×900 or 1920×1080 (locked to 1280×720 by default, and never larger than the screen) or left free to resize. Closing the window keeps the launcher in the tray, where downloads carry on. The games and news of the last start are shown at once, so an installed game can be started without a connection.

Not implemented, compared with Collapse: cache updates and server conversion for Honkai Impact 3rd, Discord presence, plugins, and hdiff patches (chunk-level comparison is used instead).

## Notes

- **In-game settings** live in each game's own registry key. Before its first change the launcher backs the original values up to `%APPDATA%\hoyoMILauncher\backups`, and it leaves fields it does not know untouched. Nothing can be saved while the game is running, and a game that has never run has no settings to show. Update, repair, move and uninstall are refused as well while the game runs, whoever started it. Of the languages, Honkai Impact 3rd offers only that of the voices. Zenless Zone Zero has no in-game settings here, because its graphics settings are encrypted; the size a game starts at is among its launch options. The formats follow Collapse and have not been checked value by value against real graphics data from every game.
- **The video wallpaper** needs the "VP9 Video Extensions" and "Web Media Extensions" that come with Windows, and a graphics card that decodes VP9. Without them the still wallpaper is shown. The video plays on the home page only, pauses while the window is in the background, and can be turned off under Settings → General.
- **A game language chosen while installing** can only be written once the game has run for the first time, so it takes effect from the start after that.
- **Bugs and suggestions** go to the [issues](https://github.com/chenxuxin188/hoyomi-launcher/issues/new/choose), where there is a form for each.

## Performance

All figures were measured on one test machine (Ryzen 7 9850X3D, Radeon RX 9070 XT, official CDN). Yours depend on your connection, disk and graphics card.

**Downloads.** The chunks of all files share one queue, downloading never waits for decompression or the disk, connections are spread over several CDN nodes, the number of connections follows the throughput, and a slow connection is dropped and its chunk queued again.

| Case | Result |
| --- | --- |
| Genshin Impact (global), 64 connections, 20 seconds | 207 MB/s on average, varying by 4.1% |
| Honkai Impact 3rd (global), full install, 34.17 GB | 196 seconds, no errors in a full verification |

**Memory.** Drawing uses Direct3D 11 (on the same machine an OpenGL context alone costs about 100 MB), the interface is redrawn only when something changes, and in the tray the window and the graphics device are given up altogether.

| State | Memory | Video memory | CPU (one core) |
| --- | --- | --- | --- |
| Home page, still wallpaper | about 30 MB | about 40 MB | 0% |
| Home page, video wallpaper | about 60 MB | about 150 MB | about 2% |
| In the tray, no download | 1–2 MB | 0 | 0% |

A running download uses more, up to the download buffer limit in the settings (256 MB by default).

## Command line

The same exe runs without a window. `biz` names the game, for example `hk4e_global`, `hkrpg_cn`, `nap_global`, `bh3_global`.

```powershell
hoyomi install hk4e_global --dir "D:\Games\Genshin Impact game" --lang zh-cn
hoyomi update  hk4e_global --dir "D:\Games\Genshin Impact game"
hoyomi repair  hk4e_global --dir "D:\Games\Genshin Impact game"
hoyomi preload hk4e_global --dir "D:\Games\Genshin Impact game"
hoyomi uninstall --dir "D:\Games\Genshin Impact game"
hoyomi bench   hk4e_global --dir "D:\bench" --secs 30
hoyomi install hk4e_cn --region bilibili --dir "D:\Games\Genshin Impact Bilibili"
hoyomi servers
hoyomi gamecfg hkrpg_cn --set FPS=120
hoyomi self-update --check
```

`hoyomi help` lists every command with its options, and a command it does not know is reported (exit code 2) instead of opening the window. `hoyomi servers` lists every game with the servers it has and the id the game has on each. Options for the tasks: `--region global|cn|bilibili` (by default the one `biz` ends in), `--server <id>` for one of several servers a game has in a region, `--conns N`, and for `install` `--reuse <folder>` to copy what another server of the game, installed in that folder by this launcher, has in common. The release build is a windowed program, so to see its output in PowerShell run it as `cmd /c "hoyomi ..."`.

## Where things are kept

- **The launcher**: the folder chosen when installing, `C:\Program Files\hoyoMI Launcher` by default.
- **Games**: `Games\<game>\<server>` inside the launcher's folder by default; Settings → Storage can point elsewhere.
- **Settings, picture cache, backups, the log** (`logs\launcher.log`, what the launcher did of late; Settings → About and updates opens its folder): `%APPDATA%\hoyoMILauncher`, or wherever the environment variable `HOYOMI_DATA_DIR` points. While that variable is set, the launcher adds no entry to the installed apps of Windows (uninstall it under Settings → About and updates), and `hoyomi self-install` makes no shortcuts: there is one Desktop and one Start menu, and they would take the place of those of a launcher installed without the variable. The install window makes the shortcuts that are ticked in it.
- **Install state and the resume journal**: `.hoyomi` inside each game's folder.

## Building

You need Rust 1.100 or newer and the MSVC build tools (the "Desktop development with C++" workload of Visual Studio Build Tools).

```powershell
cargo build --release
```

The result is `target\release\hoyomi.exe`. What is published is built with `cargo build --profile dist` instead (`target\dist\hoyomi.exe`): a tenth smaller and quicker to start, and three times as slow to link. If the project sits in a very long path and linking fails, point the environment variable `CARGO_TARGET_DIR` at a short one. `.cargo/config.toml` has the C runtime linked into the exe, so that it runs where no Visual C++ redistributable is installed; a `RUSTFLAGS` environment variable would replace that setting, so build without one.

Each file under `src` starts with a comment saying what it is for. The shaders are precompiled: after changing `assets/shaders/ui.hlsl`, rebuild them as the top of that file describes.

## Branches and releases

`develop` is where work happens, `main` is what gets released, and every release has a `v<version>` tag. [VERSIONING.md](VERSIONING.md) says what a version looks like and which number goes up when: `0.MINOR.PATCH-beta` during the beta, `PATCH` for a release of fixes only, `MINOR` for one that adds or changes something.

1. On `develop`, set `version` in `Cargo.toml`, move what is under "Unreleased" in `CHANGELOG.md` and `CHANGELOG.zh-CN.md` to the new version, and commit. The tests fail on a version of another form, or one the changelog has no section for.
2. Merge into `main`, tag it and push, for example `git tag v0.7.0-beta` and `git push origin main v0.7.0-beta`.
3. GitHub Actions checks the tag against the version and that its commit is on `main`, builds, and creates the release with that section of both changelogs as its text, English first; a version with a `-` in it is marked as a pre-release. It then signs the update list and publishes it on the `update` branch, which is what launchers read through the mirrors.

The update list is signed with a key made once by `hoyomi new-update-key --key <file>`: the private half goes into the repository secret `UPDATE_SIGNING_KEY` (and somewhere safe), the public half is `update-key.pub` in the repository. Without the secret the release is made without a list (the run ends with a warning that says so), and launchers find it through GitHub's own listing only. A release run that failed part of the way can be run again from the Actions page: what is published is left, what is missing is added.

A beta is offered newer betas and final versions; a final version is offered final versions only.
