//! Removing an installed game from its folder.

use super::*;

/// What is still in a game's folder once the launcher has removed what it
/// put there: what the game fetched and wrote for itself as it ran (data,
/// caches, screenshots), and whatever else was put there by hand.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Leftover {
    pub files: u64,
    pub bytes: u64,
}

impl Leftover {
    /// The files below `dir`, as far as it can be read. What is linked
    /// from elsewhere is not gone into: it is not in the folder.
    pub(super) fn of(dir: &Path) -> Leftover {
        let mut left = Leftover::default();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                    Ok(kind) if kind.is_file() => {
                        left.files += 1;
                        left.bytes += entry.metadata().map_or(0, |m| m.len());
                    }
                    _ => {}
                }
            }
        }
        left
    }
}

/// Remove what the launcher keeps about a game in its folder, the record last:
/// for as long as anything of it is there, the record says that an
/// uninstall is to be finished.
pub(super) fn remove_records(folder: GameFolder) -> std::io::Result<()> {
    let (meta, state) = (folder.meta(), folder.state());
    for entry in std::fs::read_dir(&meta)? {
        let entry = entry?;
        if entry.path() == state {
            continue;
        }
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    std::fs::remove_file(state)?;
    // Empty by now, unless something was put there this very moment.
    let _ = std::fs::remove_dir(&meta);
    Ok(())
}

/// Remove an installation: only files the launcher installed are deleted.
/// Returns what is in the folder besides. Blocking, and patient where
/// another program holds a record for a moment: not for the thread the
/// interface is drawn on.
pub fn uninstall(game_dir: &Path) -> Result<Leftover> {
    // A record that would not be read is not a folder without one.
    let state = InstallState::read(game_dir)
        .with_context(|| format!("cannot read the launcher's record in {}", game_dir.display()))?
        .ok_or_else(|| anyhow!("{} was not installed by this launcher", game_dir.display()))?;
    let folder = GameFolder(game_dir);
    let meta = folder.meta();
    // Not while a task is at work in the folder, here or in another launcher.
    let lock = claim(game_dir)?;
    // What stays in the folder afterwards is nothing a move left
    // unfinished: see `left_by_a_move`.
    let _ = std::fs::remove_file(game_dir.join(MOVING));
    // The installed version's files, and those an unfinished install or
    // update has put there: its manifests wait beside it until it is done.
    // All of them are read before anything is deleted. A list that cannot
    // be read would leave its files where they are, and the game would be
    // said to be uninstalled with most of it still on the disk.
    let mut files = HashSet::new();
    let mut keys = HashSet::new();
    for field in &state.fields {
        let path = folder.manifest(field);
        match read_list(&path)? {
            Some(m) => plan::collect_keys(&m, &mut keys, &mut files),
            // Of a game that is installed, every list is there. Where one
            // is missing with no version on record, an uninstall was cut
            // short as it removed the lists themselves, after the files.
            None if state.tag.is_empty() => {}
            None => return Err(no_list(&path, "it is missing")),
        }
    }
    for m in lists_in(&folder.pending())? {
        plan::collect_keys(&m, &mut keys, &mut files);
    }
    // And what a Bilibili edition was given to sign in with.
    let component = crate::channel::Record::read(game_dir).with_context(|| format!("cannot read the launcher's records in {}", meta.display()))?;
    files.extend(component.into_iter().flat_map(|r| r.files));

    // From the first file deleted, the folder holds no game: said on record
    // before that, so that an uninstall cut short (a file in use, the
    // launcher closed, the power gone) is known as one and can be finished,
    // rather than leaving a game that reads as installed and is not there.
    // With no version on record nothing takes the folder for a game to
    // play, to update or to copy from; the lists stay named, to delete by.
    // If the record cannot be written, nothing is deleted.
    if !state.removing {
        let marked = InstallState {
            fields: state.fields.clone(),
            preload_tag: state.preload_tag.clone(),
            needs_verify: true,
            removing: true,
            ..Default::default()
        };
        marked.save(game_dir).with_context(|| format!("cannot write the launcher's record in {}", game_dir.display()))?;
    }

    let mut dirs: HashSet<PathBuf> = HashSet::new();
    let mut kept = 0;
    let mut first: Option<(PathBuf, std::io::Error)> = None;
    for rel in &files {
        if let Some(p) = util::safe_join(game_dir, rel) {
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    kept += 1;
                    first.get_or_insert((p.clone(), e));
                }
            }
            let mut d = p.parent().map(|x| x.to_path_buf());
            while let Some(dir) = d {
                if dir == game_dir || !dir.starts_with(game_dir) || !dirs.insert(dir.clone()) {
                    break;
                }
                d = dir.parent().map(|x| x.to_path_buf());
            }
        }
    }
    // Deepest folders first; only empty ones are removed.
    let mut dirs: Vec<PathBuf> = dirs.into_iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = std::fs::remove_dir(d);
    }
    if let Some((path, error)) = first {
        // The record stays, so that what is left can be removed by trying
        // again once whatever holds the files (the game?) has let go. Why
        // the first of them would not go is why the uninstall did not.
        return Err(anyhow::Error::new(error).context(format!(
            "{} of {} files could not be deleted, for example {}",
            kept,
            files.len(),
            path.display()
        )));
    }
    let _ = std::fs::remove_file(folder.config());
    drop(lock);
    // Every file of the game is gone by now: a record another program
    // looks at this very moment is waited for, rather than leaving an
    // uninstall to be finished that has nothing left to delete.
    crate::fsx::patiently("removing", &meta, || remove_records(folder)).with_context(|| format!("cannot remove {}", meta.display()))?;
    let _ = std::fs::remove_dir(game_dir);
    Ok(Leftover::of(game_dir))
}
