# Changelog

What a user notices in each version ([中文](CHANGELOG.zh-CN.md)). The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/) as [VERSIONING.md](VERSIONING.md) spells it out.

## Unreleased

### Added

- Installing a game that is installed on another server already copies the files the two have in common from that install instead of downloading them; each copied file is checked. A Bilibili edition has the official one's game files, so next to nothing is downloaded for it.
- The launcher keeps a log of what it did in `%APPDATA%\hoyoMILauncher\logs\launcher.log`, with a button under Settings → About that opens its folder. At most two files of about 1 MB are kept, and nothing is sent anywhere.
- An unfinished install shows how much of it is there and how much it is in all, and can be discarded from the home page.
- The launcher is listed among the installed apps of Windows (Settings → Apps), and can be uninstalled from there. One installed by an earlier version gets its entry the first time this version starts.
- While a game is being downloaded, checked or moved, Windows is kept from going to sleep for want of a key press: an install left running overnight is done in the morning. The screen turns off as usual, and a paused download lets the PC sleep.
- Each game's icon on the left shows what its task is doing, whichever game or page is open: a ring that fills as the download, check or move goes on, an exclamation mark when it has failed, a tick when it has finished and the game's page has not been looked at since. That a task has finished or failed is said on whatever page is open, with the game's name, and the server's where the game has several. A click on an icon whose exclamation mark or tick is about another server of the game than the one on show opens that server.
- A task that fails for one of the usual reasons says what to do about it, in the language of the interface: not enough disk space (with how much is needed and how much is free), a file in use by another program, a write that Windows refused, the administrator prompt answered with No, no connection to the servers, another launcher at work in the same folder. The error itself stays below it, and a link opens the log folder.
- While it is in the tray or minimized, the launcher goes on asking for the versions of the installed games every half hour, and for a newer launcher every six hours, and says so in a tray notification when an installed game has a new version, when the pre-download of its next version has opened, or when a newer launcher is out. Each is said once, also across restarts, and not at all if the window has shown it already. What one look finds goes into one notification, which names the server where two of the games in it go by the same name; what does not fit into it is told at the next look. Clicking the notification opens the launcher at that game, or at the update. It costs one small request per half hour and nothing on screen, and can be turned off under Settings → Behaviour.

### Changed

- Going on with an unfinished install asks first if the game is installed on another server already.
- The launcher's exe is more than 1 MB smaller: every text is drawn with the fonts Windows has, and none are carried in the exe.
- `hoyomi self-uninstall` closes the launcher first if it is running, so that nothing of it is left behind. If the uninstall then does not happen (the administrator prompt answered with No, say), the launcher is started again.
- The lists of files a download is planned from are let go before the download starts, and no longer kept in memory until it ends.
- The first time it starts, the launcher shows the games on their mainland China servers where Windows is in Simplified Chinese, and on the global ones everywhere else. Before, it always began on the global ones. Settings that exist are left as they are.
- The installed game can be started while its pre-download runs, is paused or has failed: the pre-download takes a few lines above the Start Game button, with its progress, its speed and buttons to pause and cancel it. Before, it took the place of the whole card, and the game could only be played by cancelling it.
- The gear button that opens a game's settings stays on the card during an install, update, repair or move, and after one that failed.
- The "Update x.y.z" button in the top bar opens the launcher's settings at the update itself, and shows how far its download has got. Before, it opened the settings at their top, with the update at the very bottom of the page.
- "Update and restart" no longer leaves downloads stopped. An install, update, repair or pre-download that is at work pauses for the restart and goes on by itself in the launcher that starts, and the settings say so beside the button. One that was paused stays paused. The same holds when a newer `hoyomi.exe` is run by hand and updates the installed launcher. While a game is being moved the launcher cannot be updated, because the restart would undo the move; the button says so. A game that is being played goes on counting as running in the launcher that starts: its files are not offered for repair, move or uninstall while it runs, and its play time is counted to the end.

### Fixed

- The launcher starts on a PC that has no Visual C++ runtime installed. Before, Windows refused to start it there for want of `VCRUNTIME140.dll`.
- The launcher no longer needs Media Foundation to start. On the N and KN editions of Windows, which come without it, Windows refused to start the launcher for want of `mfplat.dll`. There the still wallpaper is shown in place of the video, and the settings say that the Media Feature Pack is needed for it.
- A file that another program (a virus scanner, a backup) holds for a moment no longer ends the whole download: the launcher tries again a few times over about two seconds, and fails only if that does not help.
- A game whose folder cannot be reached (an external or network drive that is not connected, a folder that was deleted or moved) no longer shows as not installed, with an Install button that made the launcher forget where the game was. It says that the folder cannot be reached and where it is, and offers to retry, to locate the game again or to forget the folder. The folder is looked at again each time the window comes back to the front, and each time the game comes on show.
- Settings that another program (a backup, a virus scanner) holds for a moment as the launcher starts are waited for. Before, the launcher started as if for the first time, and the next setting that was changed replaced them all. If they still cannot be read, the launcher starts with the defaults and keeps the old file as `settings.json.unread` before it saves anything in its place.
- A game folder that was located and not yet imported can be forgotten on the game's settings page. Before, it offered an Uninstall that always failed.
- An install that fails or is cancelled before it has written anything no longer leaves the game on record in a folder where it is not.
- The window no longer stays away at start-up, or freezes later, for the seconds a hard disk that has gone to sleep or a slow network drive takes to answer: the game folders are read behind the interface.
- Play time is counted when the launcher is quit, restarts to update itself or has its window closed while a game is still running. Before, that whole session counted for nothing. The time Windows takes asking whether the game may be started is no longer counted.
- Switching to another game no longer shows a dark window for a moment: the wallpaper on show stays until the next game's is ready, for a second at most.
- A news banner no longer shows as a grey box the first time its turn comes: the next one is loaded ahead of time.
- The video wallpaper no longer plays on a PC whose graphics card cannot decode it (VP9). Windows decoded it on the processor there without a word, which kept most of a core busy for a background. Such a PC shows the still wallpaper, and the settings say why. So does a PC whose card lists the decoder and then hands the frames back in memory: the first video is tried, and from then on the still wallpaper stays.

## [0.7.0-beta] - 2026-12-24

Version numbers follow a new scheme from here on, described in [VERSIONING.md](https://github.com/chenxuxin188/hoyomi-launcher/blob/main/VERSIONING.md): this is the version after 0.1.0-beta.6.1.

### Added

- A button under Settings → About that opens the launcher's page on GitHub.

### Fixed

- A game with no server chosen could open on a server where its install was only begun, offering to go on downloading, while the game was installed on another server. It opens where it is installed. The list of servers marks an unfinished install as such.

## [0.1.0-beta.6.1] - 2026-12-24

### Added

- Bilibili servers of Genshin Impact, Honkai: Star Rail and Zenless Zone Zero. What the game needs to sign in with a Bilibili account is installed with it, kept up to date and removed with it.
- The Japanese, Korean, Southeast Asian and Traditional Chinese servers of Honkai Impact 3rd, beside the Europe and Americas one. Each has its own install, news and game settings.
- `hoyomi servers` lists every game with its servers. Command-line installs take `--region bilibili` and `--server <id>`.

### Changed

- The server is chosen for each game, in a box next to the game's name, in place of one switch between global and mainland China for all games. A game for which none has been chosen opens on a server it is installed on.
- A game appears once on the rail, whichever of its servers it is shown on.
- When the launcher service of one side cannot be reached, the games still show, with the servers of the side that can.

### Fixed

- Games taken off the rail were back on it after switching between global and mainland China. A hidden game stays hidden, and what an earlier version hid is carried over.
- Switching between global and mainland China went to another game. Choosing a server no longer changes which game is shown.

## [0.1.0-beta.6] - 2026-12-24

### Added

- "Lock the window size" under Settings → Window. Locked, the window is 1280×720, 1600×900 or 1920×1080; unlocked, its edges can be dragged to any size.
- A minimize button next to the close button.
- A download that is getting nothing says why ("No connection, retrying: …") after 15 seconds, looks the server's addresses up again, and goes on by itself when the connection is back, however long that takes. It stops with an error only where the server itself refuses the files.
- Escape leaves the settings pages.
- Launcher updates where GitHub does not answer. The launcher asks GitHub first, through the proxy set in Windows if there is one, and then public mirrors of GitHub (gh-proxy.com, ghproxy.net and others, listed in `update-mirrors.txt`), both for what the latest version is and for the exe. The latest version is read from a small list the project signs (Ed25519) and publishes on the `update` branch; what a mirror hands out is used only if the signature and the checksum in the list say it is the release. Later versions can change the mirrors through that list. Games and everything else are still downloaded directly, never through the proxy or a mirror.
- `hoyomi new-update-key` and `hoyomi sign-update`, for releasing: they make the signing key and the signed list. The release workflow publishes the list when the repository secret `UPDATE_SIGNING_KEY` is set.

### Changed

- The first start is in the Windows display language where the launcher has it (Chinese, English, Japanese, Korean), and in English otherwise. It used to be Simplified Chinese. A language already chosen stays.
- The window is locked to 1280×720 by default (it used to be a freely resizable 1280×730). To resize it by its edges as before, turn the lock off in the settings.
- The grid button moved from under the game icons to just above the settings button.
- The README is in English, with the Chinese one next to it as `README.zh-CN.md`.
- The games, their versions and the news are kept from the last start: the launcher shows them at once and without a connection, so an installed game can be started offline. They are refreshed when the window is used and they are more than half an hour old; launcher updates are looked for every six hours, not only at start.
- A locked window is never larger than the screen has room for: on a small or scaled-up screen it takes the largest size that fits, and it always opens wholly on screen. A size the screen has no room for is not offered.
- An unlocked window opens at the size it was last dragged to.
- Downloads start at up to 32 connections and double while that brings more, also when the game goes from large files to small ones or the server is slow to answer at first. On a slow line they go down to as few as 4 instead of crowding it.
- A game cannot be uninstalled while it is running or a task for it is in progress.
- Clearing the cache clears the wallpaper videos as well as the images. Images not used for 30 days are removed by themselves.
- The launcher minimizes for a game only once the game has started.
- An idle launcher does nothing at all: no timer runs in the window or in the tray while no download does.
- A game is not moved while a folder in it is a link to another place (a junction or symbolic link): the move says which, and leaves everything where it is.
- Pictures, pages and files are fetched over HTTPS only.

### Security

- Names that come from the servers are no longer trusted as file names. A chunk's name in a manifest, a version, a game's id, the name of the game's exe and of its screenshot folder went into paths as they were; one containing `..\` could have had the launcher write, replace or start a file outside the game's folder or its own cache. They are checked, and what is not a plain name is refused.
- Administrator rights are no longer asked for on more than the launcher needs. With the folder for games (or for the launcher) set to a folder such as `C:\Program Files` or a drive itself, the one-time prompt gave the user modify rights on all of it. Rights are now given on the folder for games, or one game's own folder, at most, and never on a drive, the Windows folder, `Program Files`, `ProgramData` or a user's whole profile; the helper that runs with administrator rights refuses those as well.
- The launcher's own folder is no longer opened up for the user. Installed in `C:\Program Files` (the default) it takes administrator rights to change anything in it, so no other program can replace the exe that is run at the administrator prompts. Installing the launcher, each launcher update and uninstalling it ask for those rights (one prompt each). The step that puts an update in place checks the signed update list and the exe against it itself (for a release on no list, it asks GitHub for the checksum), and puts nothing else there. The `Games` folder in it stays the user's to write in, and installing games asks once, as before. A launcher installed in a folder of the user's own updates without a prompt, as before.
- A launcher folder that an earlier version opened up is closed again at the next launcher update, or at once with "Protect the folder" under Settings → About.
- The steps run with administrator rights find Windows' folders and tools by asking Windows, not by the environment they were started with.
- Sizes a server gives are bounded: a chunk, a manifest, a picture, a video and a launcher update larger than they can be are refused instead of being held in memory or written to disk, and a manifest whose sizes and offsets do not add up is refused instead of crashing the launcher.
- The launcher update is taken only from this project's releases on github.com.
- A link in the news is opened only if it is a web address, and the titles shown for banners are no longer looked up at bare IP addresses or on the local computer.

### Fixed

- An update interrupted after a file had been deleted or shortened could leave empty stretches in that file that counted as downloaded. What a resumed download takes for granted is now only what its own record says was written; after a crash or power cut of the computer the files are read and checked again.
- Uninstalling a game whose install had never finished removed its record but left its files. They are removed; where some cannot be, the game stays listed and the message names them.
- A file whose name changed only in upper and lower case between versions was deleted by the update.
- An interrupted file check or import started from the beginning. Files it had found whole are not read again.
- A new version arriving during an unfinished install made the install start over. The files already there are checked and kept.
- Closing a minimized window did nothing, and closed it later when it was restored.
- One value the launcher could not read in `settings.json` reset every setting. Now only that value falls back to its default, and the file as it was is kept as `settings.json.bad`.
- Settings were written to disk at every step of a slider and every key in a text field.
- After enlarging the window the wallpaper stayed at the resolution of the smaller one.
- The game icons were loaded again at every change of game.
- A damaged image in the cache stayed blank for good. It is downloaded again.
- A wallpaper video that took more than a minute to download never played.
- Messages were cut off at one line, and a message about a game that did not start went by unseen behind the minimized window.
- The install dialog waited for ever when the download size could not be queried. It says so and offers to try again.
- An install folder given as a relative path was accepted.
- A launcher update whose download stalled showed its progress bar for ever.
- A launcher that could not start said so only to a console nobody sees.
- Moving a game into a folder inside its own, written in other upper and lower case or reached through a link, was not caught, and on some setups ended with the game deleted. The check goes by the folders themselves, and is made again before the old folder is removed.
- A game moved to another drive was recorded at its new place only after the old folder had been deleted; closing the launcher meanwhile left it pointing at the half-deleted one.
- After a power cut, a normal restart in between made the next resume trust the files again. Windows' own record of unexpected shutdowns is asked as well.
- Repairing a game or changing its voice packs threw away a finished pre-download of the next version.
- A connection lost near the end of a download ended it with an error after 45 seconds; earlier in the download it waited. It waits either way.
- While nothing arrived, the number of connections went up to the maximum.
- While a game was being uninstalled it could still be started, repaired or moved.
- Enter pressed in the folder field of the install and move dialogs started the install or move.
- Voice packs deselected during an unfinished download left their files behind.
- A picture that failed to load at a larger size was not tried again.
- A game setting stored outside the range the launcher offers was changed just by opening the page.
- Closing the launcher without the tray did not wait for downloads to write their records.

## [0.1.0-beta.5] - 2026-12-24

### Added

- A grid button on the left rail for choosing which games the rail shows. Each region keeps its own choice, at least one game stays, and games new to the official catalog are shown by default.

## [0.1.0-beta.4] - 2026-12-24

### Added

- Japanese and Korean interface.
- Game names, banners, events, notices and news for the global servers come in the interface language, and HoYoLAB and HoYoverse pages open in it.

### Changed

- The interface is drawn with Direct3D 11 instead of OpenGL: memory on the home page went from about 120 MB to about 30 MB, video memory from about 200 MB to about 40 MB.
- Closing to the tray gives up the window and the graphics device: memory in the tray went from about 127 MB to 1–2 MB.
- Video wallpaper frames stay on the graphics card: CPU use while it plays went from about 12% to about 2%.
- The video wallpaper pauses while the window is in the background and stops while it is minimized.
- Where the graphics card cannot decode the wallpaper video, the still wallpaper is shown; the video is no longer decoded on the CPU.

### Fixed

- Each start and stop of the video wallpaper leaked a few system handles.

## [0.1.0-beta.3] - 2026-12-23

### Added

- Video wallpaper.
- Moving an installed game to another folder.
- Titles on the banners.
- Text and voice language settings for games, also offered when installing.

### Changed

- No Windows title bar or frame: the top bar is dragged to move the window, and the close button sits right of the server selector.

### Fixed

- A resolution set in the launcher was ignored by Honkai: Star Rail and Honkai Impact 3rd until the game had saved resolution settings of its own. The launcher now writes them in the game's format.

## [0.1.0-beta.2] - 2026-12-23

### Changed

- The "Home" and "Game" tabs on the left rail are gone, and launcher settings are behind a gear icon.
- Game settings open from a gear icon next to the start button, and both settings pages have a back button.

## [0.1.0-beta.1] - 2026-12-23

First public version.

### Added

- Every game in the HoYoPlay catalog, on the global or the mainland China servers, with wallpaper, banners, events, notices and news on the home page.
- Install, update, pre-download, verify and repair over the Sophon chunk protocol, with resumable downloads and taking over existing installs.
- Download engine: one queue for all chunks, several CDN nodes, connections that follow the throughput, slow connections dropped, optional speed limit.
- Starting games with a custom resolution, fullscreen or borderless, extra arguments, and play time.
- Editing in-game settings (resolution, graphics quality, frame rate, volume) and managing voice packs.
- Tray icon: downloads carry on after the window is closed.
- The launcher installs, uninstalls and updates itself from GitHub Releases.
- Simplified Chinese and English interface.
- Command-line mode.

[0.7.0-beta]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.7.0-beta
[0.1.0-beta.6.1]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.6.1
[0.1.0-beta.6]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.6
[0.1.0-beta.5]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.5
[0.1.0-beta.4]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.4
[0.1.0-beta.3]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.3
[0.1.0-beta.2]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.2
[0.1.0-beta.1]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.1
