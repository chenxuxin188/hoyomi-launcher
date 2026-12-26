//! Moving an installed game to another folder.

use super::*;
use std::sync::atomic::AtomicUsize;

/// `path` as the disk has it: the part of it that exists with every link
/// followed and in the spelling it was made with, the rest as given. `None`
/// if that cannot be told (a `..` in it, or nothing of it exists).
pub(super) fn resolved(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return None;
    }
    let there = path.ancestors().find(|p| p.exists())?;
    Some(there.canonicalize().ok()?.join(path.strip_prefix(there).ok()?))
}

/// A path to compare by: Windows takes `D:\Games` and `d:/games/` for one folder.
pub(super) fn folded(path: &Path) -> String {
    format!("{}\\", path.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase())
}

/// Whether one of two folders is the other or lies inside it, going by
/// the paths as they are written and nothing else: the disk is not asked,
/// so this misses what `overlap` finds, and never waits for a drive. A
/// path that is not a full one (nothing at all, a name alone) is written
/// as no folder in particular, and is neither in nor around any.
pub fn overlap_as_written(a: &Path, b: &Path) -> bool {
    if !a.is_absolute() || !b.is_absolute() {
        return false;
    }
    let (a, b) = (folded(a), folded(b));
    a.starts_with(&b) || b.starts_with(&a)
}

/// Whether one of two folders is the other or lies inside it. Windows
/// takes `D:\Games` and `d:\games` for one folder, and a folder can be
/// reached by other names than its own (a link, a short name); comparing
/// the paths as written misses all of that. `None`: it cannot be told (see
/// `resolved`), as of a folder on a drive that is not connected.
pub fn overlap(a: &Path, b: &Path) -> Option<bool> {
    let (a, b) = (resolved(a)?, resolved(b)?);
    Some(overlap_as_written(&a, &b))
}

/// `overlap`, for a move: or that cannot be ruled out. Moving a game into
/// a folder of its own ends with both gone.
pub fn overlapping(a: &Path, b: &Path) -> bool {
    overlap(a, b).unwrap_or(true)
}

/// Whether two folders are on one drive, so that a rename can move between them.
pub(super) fn same_volume(a: &Path, b: &Path) -> bool {
    use std::path::Component;
    let volume = |p: &Path| match resolved(p)?.components().next()? {
        Component::Prefix(prefix) => Some(prefix.as_os_str().to_string_lossy().to_lowercase()),
        _ => None,
    };
    volume(a).is_some_and(|va| Some(va) == volume(b))
}

/// The folders below a folder, and its files with their sizes.
pub(super) type Listing = (Vec<PathBuf>, Vec<(PathBuf, u64)>);

/// Every folder and file below `dir`, relative to it; files with their size.
pub(super) fn list_files(dir: &Path) -> Result<Listing> {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(rel) = pending.pop() {
        for entry in std::fs::read_dir(dir.join(&rel)).with_context(|| format!("cannot read {}", dir.join(&rel).display()))? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let rel = rel.join(entry.file_name());
            if kind.is_dir() {
                dirs.push(rel.clone());
                pending.push(rel);
            } else if kind.is_file() {
                files.push((rel, entry.metadata()?.len()));
            } else {
                // A link to somewhere else. Left out, it would be missing
                // from the copy and deleted with the original.
                bail!(
                    "{} is a link to another place; move or remove it first, then move the game",
                    dir.join(&rel).display()
                );
            }
        }
    }
    Ok((dirs, files))
}

/// Copies one file, reporting progress. Returns the copy, which is not yet
/// known to be on the disk (see `settle`), or `None` where `task` is
/// cancelled or `stop` is set before the end of it. During a pause one
/// thread, the one that has `watch`, looks whether it is over; the others
/// sleep until that one lets go of it.
fn copy_file(task: &GameTask, from: &Path, to: &Path, buf: &mut [u8], stop: &AtomicBool, watch: &Mutex<()>) -> Result<Option<std::fs::File>> {
    use std::io::{Read, Write};
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut src = std::fs::File::open(from).with_context(|| format!("cannot read {}", from.display()))?;
    let mut dst = std::fs::File::create(to).with_context(|| format!("cannot write {}", to.display()))?;
    let stopped = || task.control.cancel.is_cancelled() || stop.load(Ordering::Relaxed);
    loop {
        if task.is_paused() {
            let _watching = watch.lock();
            while task.is_paused() && !stopped() {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        if stopped() {
            return Ok(None);
        }
        let n = src.read(buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).with_context(|| format!("cannot write {}", to.display()))?;
        task.progress.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    // Keep the timestamp: the game and its patcher may look at it.
    if let Ok(time) = src.metadata().and_then(|m| m.modified()) {
        let _ = dst.set_modified(time);
    }
    Ok(Some(dst))
}

/// A thread that copies puts its files on the disk when it has this many of
/// them, or this many bytes in them: by the time it asks, Windows has begun
/// to write them by itself, and what is left takes the disk fewer rounds
/// than one after each file would. Few enough that a copy that is stopped
/// ends soon.
const SETTLE_FILES: usize = 64;
const SETTLE_BYTES: u64 = 64 << 20;
/// What all the threads together read into at a time.
const COPY_BUFFER: usize = 4 << 20;

/// Puts a file on the disk, given with its path.
pub(super) type SeeTo<'a> = &'a (dyn Fn(&std::fs::File, &Path) -> std::io::Result<()> + Sync);

/// Copies `files` from below `from` to below `to`, `hands` at a time. Once
/// it returns `Completed`, all of them are whole at `to` and on the disk:
/// `sync` has said so of each. Only then may the originals go, which until
/// then are the only copies that would survive a power cut.
///
/// Each copy is put on the disk through the handle it was written by, and
/// whatever goes wrong with that ends the move. `engine::sync_files` lets a
/// file pass that is held or gone, or that the disk has no room for after
/// all: a download can fetch it again, and a move deletes the original.
pub(super) fn copy_files(task: &GameTask, from: &Path, to: &Path, files: &[(PathBuf, u64)], hands: usize, sync: SeeTo) -> Result<Outcome> {
    let hands = hands.min(files.len()).max(1);
    let next = AtomicUsize::new(0);
    // Set with the first error, which ends it for the other threads too.
    let stop = AtomicBool::new(false);
    let watch = Mutex::new(());
    let failed: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let settle = |fresh: &mut Vec<(std::fs::File, &PathBuf, u64)>| -> Result<()> {
        for (file, rel, size) in fresh.drain(..) {
            if task.control.cancel.is_cancelled() || stop.load(Ordering::Relaxed) {
                break;
            }
            let target = to.join(rel);
            sync(&file, &target).with_context(|| format!("cannot write {}", target.display()))?;
            drop(file);
            if std::fs::metadata(&target)?.len() != size {
                bail!("{} was not copied completely", rel.display());
            }
        }
        Ok(())
    };
    let copy = || -> Result<()> {
        let mut buf = vec![0u8; COPY_BUFFER / hands];
        let (mut fresh, mut bytes) = (Vec::new(), 0);
        while let Some((rel, size)) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
            let Some(file) = copy_file(task, &from.join(rel), &to.join(rel), &mut buf, &stop, &watch)? else {
                return Ok(());
            };
            fresh.push((file, rel, *size));
            bytes += size;
            if fresh.len() >= SETTLE_FILES || bytes >= SETTLE_BYTES {
                settle(&mut fresh)?;
                bytes = 0;
            }
        }
        settle(&mut fresh)
    };
    let hand = || {
        if let Err(e) = copy() {
            stop.store(true, Ordering::Relaxed);
            failed.lock().get_or_insert(e);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..hands {
            scope.spawn(hand);
        }
        hand();
    });
    match failed.into_inner() {
        Some(e) => Err(e),
        // Asked here, not of the threads: one that found it cancelled has
        // left files that are not on the disk, or not there at all.
        None if task.control.cancel.is_cancelled() => Ok(Outcome::Cancelled),
        None => Ok(Outcome::Completed),
    }
}

/// `copy_files` for all of a game, whose record comes last in `files` (see
/// `record_last`): it is copied by itself once everything else is on the
/// disk, so that it is never found beside files that are not whole.
pub(super) fn copy_game(task: &GameTask, from: &Path, to: &Path, files: &[(PathBuf, u64)], hands: usize, sync: SeeTo) -> Result<Outcome> {
    let (rest, record) = files.split_at(files.len().saturating_sub(1));
    match copy_files(task, from, to, rest, hands, sync)? {
        Outcome::Completed => copy_files(task, from, to, record, 1, sync),
        stopped => Ok(stopped),
    }
}

/// How many files a move copies at a time from one disk to another, on a
/// computer with `cores` processors: what each disk says of itself, whether
/// it has a head to move (see `fsx::seeks`). One that does not say is taken
/// to have one: a hard disk behind a USB adapter often is such a disk, and
/// what games are moved to. Several files written to it at once would not
/// only take longer, they would lie there in pieces ever after.
pub(super) fn hands(from: Option<bool>, to: Option<bool>, cores: usize) -> usize {
    crate::reuse::workers([from, to] != [Some(false); 2], cores)
}

/// An error where a disk with `free` bytes has no room for a copy of
/// `total`, and for what every task leaves free on it.
pub(super) fn room_for(total: u64, free: u64) -> Result<()> {
    let need = total + failure::SPARE_BYTES;
    if free < need {
        return Err(failure::no_space(need, free));
    }
    Ok(())
}

/// What a move puts into the folder it copies to for as long as the copy
/// is not whole: a file that names where the game is moved from, and every
/// folder and file the move puts there. A copy that was cut short with no
/// chance to remove it again (the launcher ended, the power went) is known
/// by it, and makes way for the move when that is tried again; without it,
/// tens of gigabytes would stay in a folder the move refuses for not being
/// empty.
pub(super) const MOVING: &str = ".hoyomi-moving";

/// The line a mark begins with.
pub(super) const MOVING_HEAD: &str = "hoyomi move 1";

/// Whether `dir` carries the mark of a move: of one that was cut short, or
/// of one that is copying into it now (see `being_moved_into`). The mark
/// is only ever put into a folder that was empty or new, and is gone
/// before the game is on record there: what it lists is no one's only copy
/// of anything. What else such a folder holds was put there since, by
/// someone else, and is not the launcher's to delete: see `make_way`.
pub fn left_by_a_move(dir: &Path) -> bool {
    dir.join(MOVING).is_file()
}

/// Whether a move is copying into `dir` at this moment, in this launcher
/// or another: it holds the mark open, and lets nobody else write to it.
/// What such a folder holds is not left behind by anything.
pub fn being_moved_into(dir: &Path) -> bool {
    let open = std::fs::OpenOptions::new().write(true).open(dir.join(MOVING));
    open.is_err_and(|e| failure::of_io(&e) == Some(Cause::InUse))
}

/// The folder a move is copying a game into at this moment, if `dir` is
/// that folder or lies in it. Nothing else is to be installed there: the
/// game being moved is on record in the folder it comes from until it has
/// arrived, so the folder it goes to looks like nobody's, and the two
/// would end up in each other's files.
pub fn move_under_way_around(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|folder| being_moved_into(folder))
}

/// An error where a task of `kind` is about to put a game into a folder
/// that a move is copying another into (see `move_under_way_around`).
pub(super) fn not_moved_into(dir: &Path, kind: TaskKind) -> Result<()> {
    match move_under_way_around(dir) {
        Some(target) => Err(moved_into(kind, target)),
        None => Ok(()),
    }
}

/// The error of a task of `kind` whose folder is `target`, which a move is
/// copying another game into, or lies in it. An install has put nothing
/// there yet, for the move took the folder empty: the folder is the moved
/// game's, and the install is told that it has none (`Cause::Taken`), not
/// to wait and try again in it. Any other task is of a game that has the
/// folder on record as the one it is in, and waits.
pub(super) fn moved_into(kind: TaskKind, target: &Path) -> anyhow::Error {
    let cause = if kind == TaskKind::Install { Cause::Taken } else { Cause::Busy };
    failure::marked(cause, format!("a game is being moved into {}: nothing else is put there until that is done", target.display()))
}

/// What a mark says: where its move copied from, and the folders and files
/// it was putting into the folder, each relative to that folder.
#[derive(Debug, PartialEq)]
pub(super) struct Left {
    pub(super) from: String,
    pub(super) dirs: Vec<PathBuf>,
    pub(super) files: Vec<PathBuf>,
}

impl Left {
    /// What a mark is to say of a move from `from` that copies these.
    pub(super) fn text(from: &Path, dirs: &[PathBuf], files: &[(PathBuf, u64)]) -> String {
        use std::fmt::Write;
        let mut text = format!("{}\nfrom\t{}\n", MOVING_HEAD, from.display());
        for dir in dirs {
            let _ = writeln!(text, "d\t{}", dir.display());
        }
        for (file, _) in files {
            let _ = writeln!(text, "f\t{}", file.display());
        }
        // How many there were, last: a mark that was not written to its
        // end (the power went) lacks it, and is no list to delete by.
        let _ = writeln!(text, "end\t{}", dirs.len() + files.len());
        text
    }

    /// What `text` says, if it is a whole mark and every path in it is one
    /// below the folder: a list to delete by is not to reach outside it,
    /// whoever wrote it.
    pub(super) fn read(text: &str) -> Option<Left> {
        let below = |rel: &str| {
            let path = Path::new(rel);
            let inside = path.components().all(|c| matches!(c, std::path::Component::Normal(_)));
            (!rel.is_empty() && inside).then(|| path.to_path_buf())
        };
        let mut lines = text.lines();
        if lines.next()? != MOVING_HEAD {
            return None;
        }
        let from = lines.next()?.strip_prefix("from\t")?.to_string();
        let (mut dirs, mut files) = (Vec::new(), Vec::new());
        while let Some(line) = lines.next() {
            match line.split_once('\t')? {
                ("d", rel) => dirs.push(below(rel)?),
                ("f", rel) => files.push(below(rel)?),
                ("end", count) => {
                    let whole = count.parse() == Ok(dirs.len() + files.len()) && lines.next().is_none() && text.ends_with('\n');
                    return whole.then_some(Left { from, dirs, files });
                }
                _ => return None,
            }
        }
        None
    }
}

/// The mark of a move, held open: by the move that copies, for as long as
/// it does, and by the one that clears away what another left. Nobody else
/// can write to it meanwhile, which is how a move under way is told from
/// one that was cut short. Deleting it is not shut out: whoever holds it
/// takes it away while still holding it, so that at no moment a folder
/// carries a mark that nobody holds and that is not true of it.
pub(super) struct Mark {
    path: PathBuf,
    file: std::fs::File,
}

impl Mark {
    fn options() -> std::fs::OpenOptions {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ and FILE_SHARE_DELETE, not FILE_SHARE_WRITE.
            opts.share_mode(1 | 4);
        }
        opts
    }

    /// The error for a folder another move is at work in.
    fn taken(to: &Path) -> anyhow::Error {
        anyhow!("another move is copying into {}", to.display())
    }

    /// Marks `to`, which is empty, as what the move from `from` copies
    /// these folders and files into. On the disk before the first of them
    /// is: what is there after a power cut is on the list.
    pub(super) fn begin(from: &Path, to: &Path, dirs: &[PathBuf], files: &[(PathBuf, u64)]) -> Result<Mark> {
        use std::io::Write;
        let path = to.join(MOVING);
        let file = Self::options().create_new(true).open(&path).map_err(|e| match e.kind() {
            // Not there a moment ago: another move has just begun here.
            std::io::ErrorKind::AlreadyExists => Self::taken(to),
            _ => anyhow::Error::new(e).context(format!("cannot write {}", path.display())),
        })?;
        let mut mark = Mark { path, file };
        // Asked again now that the mark is there, which keeps the folder
        // from being taken away: since it was found empty, listing the game
        // took its time, and another move may have put its game here by a
        // rename meanwhile. That game is not to be copied into.
        if std::fs::read_dir(to).is_ok_and(|entries| entries.count() > 1) {
            let _ = mark.remove();
            bail!("{} already exists and is not empty", to.display());
        }
        let text = Left::text(from, dirs, files);
        if let Err(e) = mark.file.write_all(text.as_bytes()).and_then(|_| mark.file.sync_all()) {
            let _ = mark.remove();
            return Err(e).with_context(|| format!("cannot write {}", mark.path.display()));
        }
        Ok(mark)
    }

    /// Takes hold of the mark a move left in `to`, with what it says, if
    /// that can be read. Not to be had while that move is still copying.
    pub(super) fn take(to: &Path) -> Result<(Mark, Option<Left>)> {
        use std::io::Read;
        let path = to.join(MOVING);
        // Waited for a moment: the window that looks whether the mark is
        // held has it open as it looks.
        let mut file = crate::fsx::patiently("opening", &path, || Self::options().open(&path)).map_err(|e| match failure::of_io(&e) {
            Some(Cause::InUse) => Self::taken(to),
            // There a moment ago, and taken away while it was waited for:
            // by a move that cleared the folder for itself, or ended.
            _ if e.kind() == std::io::ErrorKind::NotFound => Self::taken(to),
            _ => anyhow::Error::new(e).context(format!("cannot open {}", path.display())),
        })?;
        let mut text = String::new();
        let left = file.read_to_string(&mut text).ok().and_then(|_| Left::read(&text));
        Ok((Mark { path, file }, left))
    }

    /// Takes the mark away. It is let go of when `self` is dropped: on a
    /// disk where a file that is open goes only then, it goes then.
    pub(super) fn remove(&self) -> std::io::Result<()> {
        crate::fsx::patiently("removing", &self.path, || std::fs::remove_file(&self.path))
    }
}

/// Clears away what a move that was cut short left in `to`, so that the
/// folder is empty for the next: the folders and files its mark lists, and
/// the mark last, so that a clearing that is cut short itself, or meets a
/// file it cannot delete, leaves a folder that is still known for what it
/// is. Nothing is deleted from a folder that holds anything the mark does
/// not list, or whose mark cannot be read: that was put there since by
/// someone else (the folder was taken into use for other things, another
/// launcher went on with the half copy), and the folder is refused as any
/// other that is not empty.
pub(super) fn make_way(to: &Path) -> Result<()> {
    let (mark, left) = Mark::take(to)?;
    let full = || anyhow!("{} already exists and is not empty", to.display());
    // What is there now. A link among it is nothing a move put there.
    let Ok((dirs, mut files)) = list_files(to) else {
        return Err(full());
    };
    files.retain(|(rel, _)| !rel.as_os_str().eq_ignore_ascii_case(MOVING));
    let Some(left) = left else {
        // A mark and nothing else: a move that got no further than that.
        if dirs.is_empty() && files.is_empty() {
            return mark.remove().with_context(|| format!("cannot remove {}", mark.path.display()));
        }
        crate::note!("{} carries the mark of a move, which does not say what that move put there: nothing is removed", to.display());
        return Err(full());
    };
    // Windows takes `Data` and `data` for one name.
    let key = |rel: &PathBuf| rel.to_string_lossy().replace('/', "\\").to_lowercase();
    let listed = |of: &[PathBuf]| of.iter().map(key).collect::<HashSet<String>>();
    let (listed_dirs, listed_files) = (listed(&left.dirs), listed(&left.files));
    let other = (dirs.iter().find(|rel| !listed_dirs.contains(&key(rel)))).or_else(|| files.iter().map(|(rel, _)| rel).find(|rel| !listed_files.contains(&key(rel))));
    if let Some(other) = other {
        crate::note!(
            "{} holds what a move from {} left unfinished, and what that move did not put there ({}): nothing is removed",
            to.display(),
            left.from,
            other.display()
        );
        return Err(full());
    }
    crate::note!("{} holds what a move from {} that was cut short left there: removed first", to.display(), left.from);
    let kept = remove_listed(to, &dirs, files.iter().map(|(rel, _)| rel));
    if kept > 0 {
        return Err(failure::marked(
            Cause::InUse,
            format!("cannot remove what an unfinished move left in {}: {} of {} files are in use", to.display(), kept, files.len()),
        ));
    }
    mark.remove().with_context(|| format!("cannot remove {}", mark.path.display()))
}

/// Delete the files and folders listed below `root`, one by one, so that a
/// file that will not go costs that file and not the rest of the folder.
/// `root` itself stays. Returns how many files stayed.
pub(super) fn remove_listed<'a>(root: &Path, dirs: &[PathBuf], files: impl Iterator<Item = &'a PathBuf>) -> usize {
    let gone = |res: std::io::Result<()>| res.err().is_none_or(|e| e.kind() == std::io::ErrorKind::NotFound);
    let held: Vec<PathBuf> = files.map(|rel| root.join(rel)).filter(|path| !gone(std::fs::remove_file(path))).collect();
    // A file that was just read or written for the copy may be held for a
    // moment by whatever looks at such files (a virus scanner): waited for,
    // until the first that stays held. The rest of them get one more try.
    let mut patient = true;
    let mut kept = 0;
    for path in &held {
        let again = || std::fs::remove_file(path);
        if !gone(if patient { crate::fsx::patiently("deleting", path, again) } else { again() }) {
            patient = false;
            kept += 1;
        }
    }
    // Deepest folders first; only empty ones go.
    let mut dirs: Vec<&PathBuf> = dirs.iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for dir in dirs {
        let _ = std::fs::remove_dir(root.join(dir));
    }
    kept
}

/// Delete what was copied from `from`: the files and folders listed there
/// before the copy, and the folder itself if nothing is left in it.
/// Returns how many files stayed.
pub(super) fn remove_original(from: &Path, dirs: &[PathBuf], files: &[(PathBuf, u64)]) -> usize {
    let kept = remove_listed(from, dirs, files.iter().map(|(rel, _)| rel));
    let _ = std::fs::remove_dir(from);
    kept
}

/// Puts the launcher's record of the game at the end of the files a move
/// copies: a copy that is not whole is then never taken for an installed
/// game, whoever finds it.
pub(super) fn record_last(files: &mut [(PathBuf, u64)]) {
    let record = GameFolder(Path::new("")).state();
    files.sort_by_key(|(rel, _)| *rel == record);
}

/// `moved` is called once the game is whole at `to`, before what is left
/// of it at `from` is deleted: from then on `to` is where it lives.
pub(super) fn move_install(task: &GameTask, from: &Path, to: &Path, grant: &Path, moved: &dyn Fn()) -> Result<Outcome> {
    if !from.is_dir() {
        bail!("{} does not exist", from.display());
    }
    if overlapping(from, to) {
        bail!("the new folder must be outside the current one, and the current one outside it");
    }
    // The game's own folder is nothing a move left unfinished, whatever
    // it was before it was located and taken for the game: the mark does
    // not travel with it.
    let _ = std::fs::remove_file(from.join(MOVING));
    if left_by_a_move(to) {
        make_way(to)?;
    }
    if to.exists() && (!to.is_dir() || std::fs::read_dir(to)?.next().is_some()) {
        bail!("{} already exists and is not empty", to.display());
    }
    // Creates the folder, asking for administrator rights where needed.
    crate::access::ensure_writable(to, grant)?;

    // On the same drive a rename moves everything at once. It needs the
    // target not to exist, so the folder just created is taken away again.
    if same_volume(from, to) {
        std::fs::remove_dir(to)?;
        // Tried for a couple of seconds: a file in the folder that another
        // program has open for a moment (a virus scanner) is in the way of
        // the rename, and what would follow is a copy of the whole game on
        // one disk.
        if crate::fsx::patiently("moving", from, || std::fs::rename(from, to)).is_ok() {
            moved();
            return Ok(Outcome::Completed);
        }
        // Not to be renamed after all (something in it is in use, or the
        // folder above the target is not ours to write in): copied, then,
        // into the folder as it was made.
        crate::access::ensure_writable(to, grant)?;
    }

    // Copy, check, then delete the original.
    let (dirs, mut files) = list_files(from).inspect_err(|_| {
        // Nothing has been copied: the empty folder made for it goes again.
        let _ = std::fs::remove_dir(to);
    })?;
    // A mark that could not be taken off the game's own folder above stays
    // where it is: its name is the one this move's own mark goes by.
    files.retain(|(rel, _)| !rel.as_os_str().eq_ignore_ascii_case(MOVING));
    // The launcher's record of the game is copied last: a copy that is
    // not whole is then never taken for an installed game, whoever finds it.
    record_last(&mut files);
    let total: u64 = files.iter().map(|f| f.1).sum();
    if let Some(free) = util::disk_free(to.parent().unwrap_or(to)) {
        room_for(total, free).inspect_err(|_| {
            let _ = std::fs::remove_dir(to);
        })?;
    }
    // Held from here to the end of the copy, or of taking it away again.
    let mark = Mark::begin(from, to, &dirs, &files).inspect_err(|_| {
        let _ = std::fs::remove_dir(to);
    })?;
    task.progress.total_bytes.store(total, Ordering::Relaxed);
    task.set_phase(Phase::Downloading);
    let copy = || -> Result<Outcome> {
        // Folders first, so empty ones come along too.
        for rel in &dirs {
            std::fs::create_dir_all(to.join(rel))?;
        }
        let (source, target) = (crate::fsx::seeks(from), crate::fsx::seeks(to));
        if [source, target] != [Some(false); 2] {
            crate::note!("copying one file at a time: a hard disk is read from or written to, or a drive that does not say whether it is one");
        }
        let hands = hands(source, target, std::thread::available_parallelism().map_or(2, |n| n.get()));
        if copy_game(task, from, to, &files, hands, &|file, _| file.sync_all())? == Outcome::Cancelled {
            return Ok(Outcome::Cancelled);
        }
        // Whole: no longer what a move left unfinished.
        mark.remove().with_context(|| format!("cannot remove {}", mark.path.display()))?;
        Ok(Outcome::Completed)
    };
    // The speed shown is sampled here once a second while the copy runs.
    let outcome = std::thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut last = 0u64;
            // The time left is worked out from a longer stretch than the
            // speed on show, as a download's is.
            let mut pace = engine::Pace::default();
            while task.phase() == Phase::Downloading {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let done = task.progress.done_bytes.load(Ordering::Relaxed);
                task.progress.speed.store(done - last, Ordering::Relaxed);
                task.progress.disk_speed.store(done - last, Ordering::Relaxed);
                if task.is_paused() {
                    pace.clear();
                    task.progress.pace.store(0, Ordering::Relaxed);
                } else {
                    task.progress.pace.store(pace.sample(std::time::Instant::now(), done), Ordering::Relaxed);
                }
                last = done;
            }
        });
        let outcome = copy();
        task.set_phase(Phase::Finalizing);
        let _ = sampler.join();
        outcome
    });
    match outcome {
        Ok(Outcome::Completed) => {
            drop(mark);
            // The copy is complete and checked: the game is at `to` from
            // here on, and said to be before the original goes, which takes
            // a while and may be cut short.
            moved();
            // Asked once more, now that both exist: deleting the original
            // must not be deleting the copy.
            if !overlapping(from, to) {
                // A file that cannot be deleted is left behind rather than
                // failing the move, and said to have been.
                let kept = remove_original(from, &dirs, &files);
                if from.exists() {
                    crate::note!("{} is not gone: {} of its {} files could not be deleted", from.display(), kept, files.len());
                    *task.left_behind.lock() = Some(from.to_path_buf());
                }
            }
            Ok(Outcome::Completed)
        }
        other => {
            // What this move put there is taken away again, and the mark
            // after it: if the launcher is closed before that is done, or a
            // file will not go, the folder is still known for what it is,
            // and the next move to it clears the rest (see `make_way`).
            let kept = remove_listed(to, &dirs, files.iter().map(|(rel, _)| rel));
            if kept == 0 {
                let _ = mark.remove();
                drop(mark);
                let _ = std::fs::remove_dir(to);
            } else {
                crate::note!("{} of the {} files copied to {} could not be removed again: they stay there, marked, for the next move to clear", kept, files.len(), to.display());
            }
            other
        }
    }
}

/// Move the installation in `from` to `to` and record the result on `task`.
/// Returns whether the game now lives in `to`. Blocking; run it off the UI
/// and async threads. `exe`: the game's program, where it is known: a game
/// that is running is not moved (see `game_in_use`).
pub fn run_move(task: &Arc<GameTask>, from: &Path, to: &Path, grant: &Path, exe: Option<&str>, moved: &dyn Fn()) -> bool {
    task.set_phase(Phase::Preparing);
    let what = format!("move of {} from {} to {}", task.game_id, from.display(), to.display());
    crate::note!("{} begun", what);
    // Asked first: a folder with a program that runs in it is not renamed
    // by Windows, and copying a hundred gigabytes instead would end with
    // the files the game holds left behind.
    let free = exe.map_or(Ok(()), |exe| game_in_use(from, exe));
    match free.and_then(|()| move_install(task, from, to, grant, moved)) {
        Ok(Outcome::Completed) => {
            crate::note!("{} done", what);
            task.set_phase(Phase::Done);
            true
        }
        Ok(Outcome::Cancelled) => {
            crate::note!("{} stopped", what);
            task.set_phase(Phase::Cancelled);
            false
        }
        Err(e) => {
            crate::note!("{} failed: {:#}", what, e);
            task.fail(&e);
            false
        }
    }
}

/// `hoyomi move-folder <from> <to>`: the move a game goes through, on any
/// two folders (for testing; the launcher's settings are not touched).
pub fn move_cli(args: &[String]) -> Result<()> {
    let [from, to] = args else {
        bail!("{}", crate::cli::usage("move-folder"));
    };
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    let (from, to) = (PathBuf::from(from), PathBuf::from(to));
    let watcher = task.clone();
    // HOYOMI_DEBUG_CANCEL_AT=<bytes>: cancel once that much has been copied.
    let cancel_at: Option<u64> = std::env::var("HOYOMI_DEBUG_CANCEL_AT").ok().and_then(|v| v.parse().ok());
    let printer = std::thread::spawn(move || {
        while !watcher.phase().is_final() {
            // As the tray icon does for a move begun in the window.
            crate::awake::keep(crate::awake::at_work(watcher.phase(), watcher.is_paused()));
            std::thread::sleep(std::time::Duration::from_millis(50));
            let done = watcher.progress.done_bytes.load(Ordering::Relaxed);
            if cancel_at.is_some_and(|at| done >= at) {
                watcher.cancel();
            }
        }
        crate::awake::keep(false);
    });
    let moved = run_move(&task, &from, &to, &to, None, &|| {});
    let _ = printer.join();
    let copied = task.progress.total_bytes.load(Ordering::Relaxed);
    match task.phase() {
        Phase::Done if copied == 0 => println!("moved (renamed)"),
        Phase::Done => println!("moved ({} copied)", util::fmt_bytes(copied)),
        Phase::Cancelled => println!("cancelled"),
        _ => bail!("{}", task.error.lock().clone().unwrap_or_default()),
    }
    if let Some(old) = task.left_behind.lock().as_ref() {
        println!("files that could not be deleted are still in {}", old.display());
    }
    debug_assert!(moved || task.phase() != Phase::Done);
    Ok(())
}
