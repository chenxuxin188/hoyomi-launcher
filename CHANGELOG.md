# Changelog

What a user notices in each version ([中文](CHANGELOG.zh-CN.md)). The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/) as [VERSIONING.md](VERSIONING.md) spells it out.

## Unreleased

## [0.11.2-beta] - 2026-12-28

### Fixed

- Unlock 120 FPS did nothing for a Honkai: Star Rail whose graphics are set to one of the game's presets (very low to very high), whatever was changed in the game or ticked again. The game keeps a frame rate only with custom graphics settings. They are now made from the preset, with 120 FPS and otherwise the preset's values, so the game shows its graphics quality as custom from then on. For the same reason the settings page and `hoyomi gamecfg` now have the graphics settings of such a game as well.
- In-game settings saved on a game's page are applied again before each start from the launcher, for every game that has them there (Genshin Impact, Honkai: Star Rail, Honkai Impact 3rd). Before, they were written once, and a menu, a preset or an update of the game could change them for good. Their names are blue, and "Stop applying before each start" leaves them to the game again. Settings saved with an earlier version have to be changed and saved once more. For a game that runs on a preset of its own, its graphics become custom when one of them is applied.
- Start Game also saves changes made to the in-game settings and not saved yet. Before, they were lost.

## [0.11.1-beta] - 2026-12-26

### Fixed

- The video wallpaper no longer keeps the drive busy while it plays. The whole video was read from the drive again each time it began anew, about 3 MB/s for a video of five seconds; Windows now answers those reads from memory.

## [0.11.0-beta] - 2026-12-26

### Added

- "Locate existing install" is on the home page as well, under the Install button of a game that is not installed. Before, it was only on the game's settings page.
- Display mode among the launch options: as set in the game, fullscreen, windowed or borderless window, each with or without a custom resolution. Before, fullscreen could only be ticked together with a custom resolution, and borderless could be ticked on top of it. What was ticked is carried over, and two combinations start differently now: borderless without a custom resolution also tells the game not to start in fullscreen, and a custom resolution with both fullscreen and borderless ticked starts in plain fullscreen.

### Changed

- The launcher's settings are in four sections instead of seven: General, Downloads, Storage, and About and updates. The language and the window size are each chosen from a list, "Free (drag the edges)" being one of the window sizes. The number of connections, their automatic adjustment and the buffer memory are folded away under Downloads → Advanced. The notifications about new versions are set under About and updates.
- A game's settings page has the play time in its Installation section, and repair, move and uninstall in a row of their own, apart from the buttons that open the game's folders. Of a game that is not installed it no longer shows voice packs and in-game settings: the install dialog asks for the voice packs.
- The card of a download shows its connections, CDN edges, disk speed and retries only after a click on Details. Whether they are shown is remembered.
- The top bar shows the download speed only when the card on show does not say the same already, and no longer names a game while the launcher's own settings are open.
- Moving a game to another drive copies up to four files at a time where both drives say that they are solid-state. Hard disks, and drives that do not say what they are, get one file at a time as before.
- An update is done as soon as the game is. Where a game has files kept from a conversion, "finishing…" used to wait for the lists of its other servers, up to a minute for each; those files are now looked through afterwards.
- Less processor use at the end of a download, where connections with nothing left to fetch sleep instead of looking for work 25 times a second, and while a video wallpaper is being downloaded, where the window did the same.

### Fixed

- A game that was started from its own shortcut or by another launcher is shown as running on the home page. Before, Start Game stayed lit there and started the game a second time. It is also asked at the click whether the game runs already.
- On a slow line a download could not begin: each attempt at the lists of a game's files was given one minute, too little for ten megabytes at less than about 165 KB/s. They are now waited for as long as something keeps arriving, for up to half an hour. Wallpapers and other pictures are waited for in the same way, for up to a quarter of an hour.
- Cancel works at once while the lists of files are being fetched. Before, it waited for the server to answer or for the attempts to run out.
- What a cancelled or failed pre-download has fetched is kept when the game is repaired or updated or its voice packs are changed, as long as that version is still the one offered. Before, it was deleted, and the pre-download began anew.
- After a power cut, files could be empty or incomplete while the launcher took them for whole: files copied from another server's install, the sign-in component of a Bilibili edition, and files copied within the game's folder by a conversion. They are now on the disk before the game counts as installed.
- When the graphics driver was updated or restarted, the launcher could close, and its downloads with it. It now goes on without its window until the window can be made again, and goes back to the graphics card if that returns within about ten minutes.
- An update of the launcher that was cut short, by a power cut for example, could leave no launcher that starts. The new version is now written in full beside the old one before it takes its place. Only on drives formatted with FAT or exFAT is there still a brief moment without one; the old version is then put back when a downloaded `hoyomi.exe` is run.
- Opening the launcher a second time while it was updating itself could delete the update that was being downloaded.
- A launcher that runs as administrator is recognised when the launcher is opened again without those rights: its window comes up. Before, a second launcher started and worked with the same settings and games.
- `config.ini`, which tells a game and other launchers its version and server, is written whole or not at all, and what others have put in it is kept also where it is not UTF-8. Where a Bilibili edition or a converted game cannot be told its server, the task fails and says so; before, the game counted as installed and could sign in with the accounts of the wrong one.
- Locating an installed game recognises the voice packs it has, if none had been chosen for it in the launcher before. Before, the pack of the launcher's language was selected whatever was there, and the import downloaded it.
- Play time is noted every five minutes while a game runs, so that a crash or a power cut costs five minutes at most. Before, it cost the whole session.
- A download that had been paused, or held back while a game ran, for more than a minute could fail over a few dozen refusals by the server right after it went on, as the pause was counted as time in which nothing had arrived.
- Moving a game to another drive now needs 256 MB more than the game takes, as installing one does. Before, it could fill the drive to the last byte.
- The download of a video wallpaper goes on where it stopped, instead of beginning anew each time the page was left or a game started. A damaged video is fetched once more; before, the wallpaper stayed a still picture.
- The wallpaper is no longer blurry in a window that is tall for its width, and a video wallpaper no longer begins anew over and over while the window is dragged larger or smaller.
- Choosing a game or a server no longer makes the window stutter while the choice is saved, which showed on hard disks.
- Enter, pressed while a list was open in the install dialog, began the install instead of choosing from the list. And Escape, pressed to close a list or to leave a field, also left the settings page. Both now go to the list or the field alone.
- A download of which only a few pieces were left could fail within a second or two of the server being busy. It now goes on trying for 45 seconds, as it does in the middle of a download.
- A disk that says only at the very end that it is full, as some network shares and virtual disks do, ends the task with that reason. Before, the game counted as installed with files that were not all there.
- On the card of a failed task the link to the log folder is no longer cut off by the gear button in German and Portuguese.

## [0.10.1-beta] - 2026-12-25

### Fixed

- The size a game starts at was set in two places on its page: the custom resolution among the launch options, and width, height and fullscreen again in the in-game settings below. It is set among the launch options only. Zenless Zone Zero, of which nothing else could be set there, has no in-game settings section any more.
- Unlock 120 FPS did nothing for a Honkai: Star Rail that had not saved its graphics settings yet, and said nothing of it. The page now says so under the option, and what to do: change any graphics setting in the game once.

## [0.10.0-beta] - 2026-12-25

### Added

- Genshin Impact, Honkai: Star Rail and Petit Planet can be converted from one server to another where they are installed (marked as beta), instead of being installed a second time: the install dialog of a server offers it when the game is installed on another one. Only the files that differ between the two servers are downloaded (well under a gigabyte for these three; nothing but the sign-in component between the official and the Bilibili edition), files that only have another name on the other server are renamed, and the game takes up the disk once. The game is then installed on the server converted to and no longer on the other, and is converted back the same way. A conversion that was stopped is gone on with from the home page.
- The files a conversion replaces are kept in the game folder, so that converting back downloads little or nothing. They are used by what they hold, never by their version: converting back puts a kept file in place only if the server's current version still has a file of exactly that content, and reads it to make sure. When the game is updated to a new version, what was kept for another server and is no longer part of that server's current version is deleted; what is left over after converting back is deleted as well. Uninstalling the game removes them, and moving it takes them along.
- An option to unlock 120 FPS for Honkai: Star Rail, among the launch options on the game's page. The game takes 120 from its settings while its own menu on Windows stops at 60; with the option ticked the launcher sets the frame rate to 120 before each start, as the game puts it back to 60 whenever its graphics settings are changed. Nothing in the game is altered: this is a value of its own settings. The other games are not offered it: Honkai Impact 3rd and Zenless Zone Zero go beyond 60 in their own menus, and Genshin Impact keeps to 60 whatever its settings say.

## [0.9.0-beta] - 2026-12-25

### Added

- The interface comes in eleven more languages, and with them in every text language the games have: 繁體中文, Français, Deutsch, Español, Português (as the games have it: Brazilian), Русский, ภาษาไทย, Tiếng Việt, Bahasa Indonesia, Türkçe and Italiano. Settings → Language lists all fifteen, each under its own name. On the global servers the news, banners and links of a game come in the chosen language as well. Every translation was read a second time against the Chinese, English and Japanese texts, and the names of the in-game settings were compared with the games' own menus where those could be looked up.
- Thai is written as it should be: vowel signs and tone marks stand over one another and no longer into one another, in the launcher's texts and in the titles of a game's news.

### Changed

- The first time it starts on a Windows in Traditional Chinese, the launcher is in 繁體中文; before, it was in 简体中文. On a Windows in one of the other new languages it starts in that language, where it used to start in English. Settings that exist are left as they are.
- Settings pages: a name or sentence that is longer than its place, as some are in some languages, goes on in a second line. Before, it pushed the row, and the frame around it, wider than the page.

## [0.8.0-beta] - 2026-12-25

### Added

- Installing a game that is installed on another server already copies the files the two have in common from that install instead of downloading them; each copied file is checked. A Bilibili edition has the official one's game files, so next to nothing is downloaded for it.
- The launcher keeps a log of what it did in `%APPDATA%\hoyoMILauncher\logs\launcher.log`, with a button under Settings → About that opens its folder. At most two files of about 1 MB are kept, and nothing is sent anywhere.
- An unfinished install shows how much of it is there and how much it is in all, and can be discarded from the home page.
- The launcher is listed among the installed apps of Windows (Settings → Apps), and can be uninstalled from there. One installed by an earlier version gets its entry the first time this version starts.
- While a game is being downloaded, checked or moved, Windows is kept from going to sleep for want of a key press: an install left running overnight is done in the morning. The screen turns off as usual, and a paused download lets the PC sleep.
- Each game's icon on the left shows what its task is doing, whichever game or page is open: a ring that fills as the download, check or move goes on, an exclamation mark when it has failed, a tick when it has finished and the game's page has not been looked at since. That a task has finished or failed is said on whatever page is open, with the game's name, and the server's where the game has several. A click on an icon whose exclamation mark or tick is about another server of the game than the one on show opens that server.
- A task that fails for one of the usual reasons says what to do about it, in the language of the interface: not enough disk space (with how much is needed and how much is free), a file in use by another program, a write that Windows refused, the administrator prompt answered with No, no connection to the servers, another launcher, or a game move, at work in the same folder. The error itself stays below it, and a link opens the log folder.
- While it is in the tray or minimized, the launcher goes on asking for the versions of the installed games every half hour, and for a newer launcher every six hours, and says so in a tray notification when an installed game has a new version, when the pre-download of its next version has opened, or when a newer launcher is out. Each is said once, also across restarts, and not at all if the window has shown it already. What one look finds goes into one notification, which names the server where two of the games in it go by the same name; what does not fit into it is told at the next look. Clicking the notification opens the launcher at that game, or at the update. It costs one small request per half hour and nothing on screen, and can be turned off under Settings → Behaviour.
- Settings → Downloads: choose what downloads do while a game started from the launcher runs: carry on (as before), limit to a speed, or pause. A download paused this way says so on its card and can still be resumed there.
- The game's settings page shows how large each voice pack is, and next to Apply how much the change would download and free.
- When a server did not answer the last time it was asked, the top bar says "Not refreshed" for the games shown from what was kept; hovering it shows when that data is from and what went wrong. The launcher keeps trying, and the note goes away when the server answers.
- Undo last save for in-game settings: the values changed by the last save go back to what they were (also `hoyomi gamecfg <game> --undo`). It waits while there are unsaved changes, and says to save or reload them first.
- The games list says under each game whether it is installed, unfinished, left by an uninstall that was not finished, or has a task running.
- Tray menu: start an installed game, and pause or resume all downloads, without opening the window. "Pause all downloads" also pauses a download that is only held back while a game runs, so that it does not start by itself when the game exits.
- `hoyomi help` (also `--help`, `-h`, `/?`) lists the commands and how each is used; `--version` prints the version.
- `hoyomi.exe` says what it is: its Properties page and Task Manager show the name hoyoMI Launcher and the version, also for a copy that is not installed.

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
- An install that is gone on with shows the whole of it from the first moment: the bar, the percentage, the figures under it and the ring on the game's icon go on from where they stood. Before, they began again at 0 % of what was left.
- The time left of a download is worked out from the last twenty seconds, and no longer jumps with every run of small or large files.
- A paused download leaves the processor alone: its connections sleep until it goes on, and the window is laid out once a second instead of four times. Before, a download left paused woke the processor several hundred times a second, for as long as the pause lasted.
- Bilibili editions: while the sign-in component (85 MB) is downloaded at the end of an install or a repair, the card shows how far it has got and offers Cancel. A connection that drops is gone on with from where it dropped, for as long as each attempt brings something. Before, there was only "finishing…", each attempt began the archive anew, and the third that failed failed the task. The archive keeps to the speed limit as the game's download does, also to the one set for while a game runs; it is not paused while a game runs.
- Under a speed limit a download begins with about one connection for every 0.5 MB/s of the limit (two at least) and stays there while the limit is being reached. Where it is not, as over thousands of small files, more connections are added as without a limit, and let go again when large files come back. Before, 32 connections shared even a limit of 1 MB/s, each of them crawling. With "adjust connections automatically" off, the number of connections is the one set, limit or not.
- On a hard disk, verifying a game reads two files at a time and copying from another server one, instead of up to twelve and four: the disk no longer spends its time moving between them. Drives that say they are solid-state, and drives that do not say, are read as before.
- "Uninstalled" says how much the launcher did not install is still in the game's folder (what the game downloaded for itself, screenshots), and where. An uninstall that fails says what to do about it in the language of the interface instead of showing the English error.
- While a game's files are being deleted (an uninstall, or an unfinished install that is discarded), its card and its settings page say so. Before, Start Game or Resume stayed lit and did nothing.
- Voice packs of an installed game change only when Apply is pressed: ticking a box and leaving the page no longer makes the next update or repair download or delete a pack. While a game's first install is at work its packs cannot be ticked: the install took them as it began; to change them, cancel the install, tick the packs, and resume.
- Voice packs ticked on a game's page before installing it are the ones the install dialog proposes.
- The games kept from last time are on show the moment the window opens, also when one of the five launchers asked at the start has never answered. Before, a single one without a kept answer held everything back for 1 to 2.5 seconds at every start. The launcher still waits where the answer could change which game or server is shown.
- "Could not reach the server" tries again by itself every minute and shows the games as soon as a server answers, without a click on Retry. It says what to check in the language of the interface, with the error itself below, and a wait of more than three seconds says "Connecting to the server…" under the spinner.
- The connections opened for the requests at start-up are closed after 15 seconds instead of 90, and pictures that are already on the disk no longer wait behind name look-ups that hang on a network without internet.
- The check for a newer launcher asks the place that last answered first (GitHub, one of its mirrors, or jsDelivr): where GitHub does not answer, a check no longer waits for it each time before the first mirror is asked. A mirror is put first for three days only; after that one check asks GitHub first again. A mirror that hands out an older update list than the one already seen is passed over.
- The wallpaper and the picture over it are unpacked one after the other and take far less memory on the way, at a start, a return from the tray or a change of game. Clicking quickly through the games no longer unpacks the wallpapers of those clicked past.
- While the launcher is behind other windows, a running download is redrawn once a second instead of four times.
- After 30 seconds behind other windows the video wallpaper is released and the still picture shown (about 80 MB of video memory); it plays again from its start when the launcher is back in front.
- The install dialog says by how much the drive may fall short, and does not start an install on a drive or location that is not there, or in a folder that a game is being moved into at that moment.
- Resetting playtime takes a second click, and the button is hidden when nothing has been played.
- A game taken off the game bar stays on it while it has a task or is running, and while its page is open.
- "Check for updates at startup" is now "Check for launcher updates automatically", which is what it always did.
- The installer window is taller, so its text is no longer cut off in Japanese.
- A task that ends while the window is minimized or in the tray is announced in one notification that names the game and how it ended; clicking it opens that game. The taskbar button flashes when the window is behind others.
- Uninstalling the launcher also removes its cache of pictures and wallpaper videos; games, settings, backups and the log are kept.
- Desktop and Start menu shortcuts are created by the launcher itself, without running PowerShell. If one cannot be created, the installer says so and where the launcher is, and the launcher opens once that window is closed.
- `hoyomi self-install` makes no Desktop or Start menu shortcuts while `HOYOMI_DATA_DIR` is set, and says so: they would take the place of those of the launcher installed without that variable. The install window still makes the ones ticked in it.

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
- Installing an update that was pre-downloaded no longer reads "downloading, 0 B/s, ETA --:--" for the minutes it takes. The card says that the pre-downloaded data is being applied, with the speed it is written at and the time left.
- Before a download begins, the files it writes into are created, which takes a while for a game of tens of thousands of files, more so with a virus scanner looking at each. The card shows how many are made, and Cancel works meanwhile. Before, it read "downloading, 0.0 %, 0 B/s", and Cancel did nothing until the last file was made.
- When a download ends, the card says "finishing…" while what was written last is made safe on the disk. Before, it stayed at "downloading, 100 %, 0 B/s", for many seconds after a run of small files.
- The tray icon's tooltip tells these cases apart as the card does: "Creating files…", "Applying pre-download" with the speed it is written at, "Finishing…", and how far a Bilibili edition's sign-in component has got. Before, it read "Downloading, 0 B/s" through each of them, and "Preparing…" while a task finished.
- Quitting the launcher during a download could leave the last second of it to be downloaded again at the next start. What has arrived is put on record before anything else is done.
- Moving a game to another drive shows the time left. Before, it always read 00:00.
- The speed limit holds for all downloads together. Before, each download had the limit to itself: two at once took twice what was set.
- Taking a speed limit away during a download (in the settings, or when the game it was set for exits) no longer throws away what each connection had fetched of its chunk. Before, the requests that had been held to the limit were taken for stalled ones a moment later and begun again.
- A very low speed limit set while many connections were at work (0.1 MB/s under 64 requests) left every download owing all that the requests in flight took beyond it. For a long while afterwards each connection got one piece every two seconds: the limit was undershot at first, and then kept only by many crawling connections in place of two. Now no more than two seconds' worth is owed. Until those requests have finished, more than the limit still arrives.
- With the download buffer set to 64 MB, or with 128 connections at the default 256 MB, the number of connections stayed where it began for the whole download: the launcher took a buffer in full use for a slow disk. It now tells the two apart.
- Files copied from another server of the game are no longer read a second time when the folder is then verified.
- A drive that is unplugged, or a network share that drops, during a download: the next install, update or repair of that game reads the files first, also when the drive comes back under another letter or the game is moved first. Before, it went on by a record that could name data Windows had never written to the disk, and the game counted as whole with damaged files.
- A "Verify & repair" that was stopped goes on where it stopped only if it is resumed within six hours; after that it reads every file again. Before, it skipped what a verification cancelled long ago had read.
- An uninstall that is cut short (a file in use, the launcher closed, the PC shut down) no longer leaves the game showing as installed, with a Start Game that fails. The game says "Uninstall unfinished" and offers to finish it; Verify & repair on its settings page brings it back instead. Closing the launcher waits a few seconds for an uninstall that is under way.
- Uninstalling no longer says "Uninstalled" with the whole game still on the disk when the launcher's list of the game's files is missing, damaged or held by another program. Nothing is deleted then, and the message says what to do.
- A game move that was cut short (the launcher closed, a crash, a power cut) no longer blocks the next try with "not empty": what it left in the new folder is cleared before the move begins, but only if the folder holds nothing else; a folder with anything else in it is refused, and nothing in it is deleted.
- Moving a game into a folder that another move is still copying into is refused, and so is installing a game there. An install that is refused for this lets go of the folder and says to install again in another one; and Retry of an install that failed is refused once another game has been moved into its folder. Otherwise both games would be on record in one folder, and the install would write into the files of the game moved there.
- After a move, files of the old folder that could not be deleted are no longer left behind without a word: the notice names the folder they are in.
- Moving a game within one drive stays instant when another program (a virus scanner) has a file of it open for a moment: the move is tried again for about two seconds before the launcher falls back to copying the whole game.
- A folder that another game, or the same game on another server, is installed in can no longer be chosen for an install, located as an existing install or used as the target of a move; nor can a folder inside it or around it. Before, two servers could share one folder, and a repair or an uninstall from one changed or deleted the other's game.
- Update, repair, move and uninstall are not begun while the game is running, also when it was started from its own shortcut, by another launcher, or before the launcher was closed and opened again; the game's page disables these buttons then, and Apply for voice packs with them.
- Answering No at Windows' administrator prompt when starting a game is no longer reported as an error, and a game whose program is missing or blocked gives one notice in the launcher's language, not a Windows message box behind the window.
- Starting a game no longer fails with "in use by another process" when another program has the game's program open at that moment: the start is tried once more.
- Files a new version no longer needs are waited for when another program holds them for a moment, and listed in the log when they cannot be deleted.
- An update or repair whose record in the game folder cannot be read (another program holds it) fails with a message and can be retried. Before, the game was taken for one with no record, which could delete or fetch a voice pack nobody asked for.
- A banner whose title could not be looked up for a moment is asked for again a minute later. Before, it stayed without a title until the launcher was restarted or brought back from the tray.
- A server that does not answer, or answers only in part, and news that cannot be fetched are noted in the log, once when it begins and once when it is over.
- Settings that could not be saved because another program held the file for a moment are saved again when the launcher closes, and the failure is noted in the log.
- On a PC where an antivirus, a GitHub accelerator or a company proxy reads HTTPS with a certificate of its own, the launcher could not load the games, download or update, while a browser on the same PC worked. It now trusts the certificate authorities in the Windows certificate store as well as its built-in ones. A launcher that runs with administrator rights (started as administrator, or on a PC where the Windows prompt is switched off) goes by the authorities of the PC's own store when it looks for and downloads its own update, not by those in the user's store alone, which any program can add to.
- The game icons in the list behind the grid button looked rough at 100 % and 125 % display scaling.
- A paused download no longer has the window redrawn four times a second: once its figures have settled the window is not redrawn until it is resumed.
- Each timed change on screen (the next news banner, a notice going away) redrew the window about ten times in a row; now once.
- The install and move dialogs no longer freeze while typing a folder on a network share that does not answer, a disconnected drive or a sleeping disk: the folder is checked in the background, and the dialog says "Checking the folder…" where that takes more than a moment.
- A window locked to a size is fitted again when it is moved to a smaller monitor or the display scaling or resolution changes, and returns to the chosen size when there is room. A free-size window made smaller to fit a monitor gets the size you left it at back as well.
- Ctrl with +, - or 0 no longer zooms the whole interface.
- The folder picker stays in front of the launcher window, which can no longer hide it and look frozen.
- In-game settings changed but not saved were lost without a word when the page was left; they are now marked as unsaved and kept until saved or reloaded.
- A launcher update that failed had to be checked for and downloaded again; the Update button and the reason now stay until you retry or check again, the top bar shows the failure, and declining the Windows prompt leaves the update on offer.
- Update and installer failures were shown in English only; the common ones (prompt declined, no connection, wrong file) are now said in the interface language.
- The Cancel tooltip while moving a game promised the copied part would be kept; it now says it is removed and the game stays where it is.
- Nothing said that Custom resolution in the launch options overrides the resolution set under In-game settings; a line there now says so.
- Playtime read "12h 5m" in every language, and the start-up failure message was English only.
- The tray tooltip showed a paused download as downloading, a move as a download, and only one of several tasks, picked at random: it now has a line for each task.
- Starting the launcher again right after quitting it, while downloads were still being stopped, did nothing: it now waits for the old one to go and opens.
- After closing the launcher for good, its window stayed on screen without responding until its downloads had stopped.
- A mistyped command (`hoyomi instal ...`) opened the window or the installer without a word: it now says the command is unknown, lists the commands and exits with code 2.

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

[0.11.2-beta]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.11.2-beta
[0.11.1-beta]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.11.1-beta
[0.11.0-beta]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.11.0-beta
[0.10.1-beta]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.10.1-beta
[0.10.0-beta]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.10.0-beta
[0.9.0-beta]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.9.0-beta
[0.8.0-beta]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.8.0-beta
[0.7.0-beta]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.7.0-beta
[0.1.0-beta.6.1]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.6.1
[0.1.0-beta.6]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.6
[0.1.0-beta.5]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.5
[0.1.0-beta.4]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.4
[0.1.0-beta.3]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.3
[0.1.0-beta.2]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.2
[0.1.0-beta.1]: https://github.com/chenxuxin188/hoyomi-launcher/releases/tag/v0.1.0-beta.1
