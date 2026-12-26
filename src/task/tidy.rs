//! Looking through what is kept in a game's folder for its other servers
//! (see `convert`), once a task there is over. It asks each of those
//! servers for its lists, which can take a minute where one is slow, and
//! nothing depends on it: so the game counts as installed before it is
//! begun, and it makes way for whatever is next to work in the folder.

use super::*;
use tokio_util::sync::CancellationToken;

/// One such look, for as long as it is under way.
struct Tidying {
    dir: PathBuf,
    /// Set off, it asks for nothing more and deletes nothing more.
    stop: CancellationToken,
    /// Held while it deletes.
    at_work: Mutex<()>,
}

static UNDER_WAY: Mutex<Vec<Arc<Tidying>>> = Mutex::new(Vec::new());

/// Have the look through the folder `game_dir` that is under way, if one
/// is, make way: once this returns, nothing of it touches the folder any
/// more. It waits for the one file being deleted at this moment at most.
/// For whoever is about to work in the folder or to move it; `claim` does
/// it for those that take the folder's lock.
pub fn stop_tidying(game_dir: &Path) {
    let found: Vec<Arc<Tidying>> = UNDER_WAY.lock().iter().filter(|t| t.dir == game_dir).cloned().collect();
    for tidying in found {
        tidying.stop.cancel();
        drop(tidying.at_work.lock());
    }
}

/// Take the lock on the folder of a game (see `lock_dir`) from whoever may
/// hold it for no more than a look through what is kept there.
pub(super) fn claim(game_dir: &Path) -> Result<std::fs::File> {
    stop_tidying(game_dir);
    lock_dir(&game_dir.join(META_DIR))
}

impl Tidying {
    /// Known from here on to whoever works in the folder next.
    fn begin(dir: PathBuf, stop: CancellationToken) -> Arc<Self> {
        let own = Arc::new(Self { dir, stop, at_work: Mutex::new(()) });
        UNDER_WAY.lock().push(own.clone());
        own
    }

    fn end(self: &Arc<Self>) {
        UNDER_WAY.lock().retain(|t| !Arc::ptr_eq(t, self));
    }

    /// Deletes what is kept for the server `id` and is not in its `lists`
    /// of today. Not where the folder is another's by now: `None`.
    fn prune(&self, id: &str, lists: &[LoadedManifest]) -> Option<(u64, u64)> {
        let _at_work = self.at_work.lock();
        // Asked with that held: whoever stops this waits for it next.
        if self.stop.is_cancelled() {
            return None;
        }
        // Against another launcher; the folder may be gone altogether.
        let _lock = lock_dir(&self.dir.join(META_DIR)).ok()?;
        Some(crate::convert::prune(&self.dir, id, lists, || self.stop.is_cancelled()))
    }
}

/// The game in `game_dir` has gone on to a new version. The files kept
/// there for its other servers (see `convert`) were theirs of an earlier
/// one: those that a server's lists of today no longer name are deleted,
/// the rest stay for the day the game is converted back. A server that has
/// not gone on yet loses nothing by this, and is looked at again with the
/// next version. Nothing depends on it: what is kept is only ever used by
/// what it holds, and where the lists cannot be had now (no network, a
/// server that does not answer in time) it is simply left as it is, as it
/// is where another task begins in the folder meanwhile, or `stop` is set
/// off: the launcher is on its way out.
///
/// Returns at once. Called while the task that has just installed the
/// version still counts as at work, so that no other finds the folder free
/// before this is known of, but with the folder's lock let go of.
pub(super) fn look_through_kept(game_dir: PathBuf, api: Api, others: Vec<OtherServer>, langs: Vec<String>, stop: CancellationToken) {
    let own = Tidying::begin(game_dir, stop);
    tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = own.stop.cancelled() => {}
            _ = look(&own, &api, &others, &langs) => {}
        }
        own.end();
    });
}

async fn look(own: &Arc<Tidying>, api: &Api, others: &[OtherServer], langs: &[String]) {
    let kept = {
        let dir = own.dir.clone();
        tokio::task::spawn_blocking(move || crate::convert::kept_for(&dir)).await.unwrap_or_default()
    };
    for other in others.iter().filter(|o| kept.contains(&o.id)) {
        let lists = fetch_lists(api, other.source, &other.branch, langs);
        match tokio::time::timeout(std::time::Duration::from_secs(60), lists).await {
            Ok(Ok(lists)) => {
                let (own, id) = (own.clone(), other.id.clone());
                match tokio::task::spawn_blocking(move || own.prune(&id, &lists)).await.ok().flatten() {
                    Some(gone) => crate::note!(
                        "of what is kept for the server {}, {} files ({}) are no longer part of its version {} and were deleted",
                        other.id,
                        gone.0,
                        util::fmt_bytes(gone.1),
                        other.branch.tag
                    ),
                    None => crate::note!("what is kept for the server {} is left as it is: the folder is being worked in", other.id),
                }
            }
            Ok(Err(e)) => crate::note!("what is kept for the server {} is left as it is: its lists could not be had ({:#})", other.id, e),
            Err(_) => crate::note!("what is kept for the server {} is left as it is: its lists took too long", other.id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game folder with `files` files kept for the server "B".
    fn folder(name: &str, files: usize) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hoyomi-tidy-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let kept = crate::convert::kept_dir(&dir, "B");
        std::fs::create_dir_all(&kept).unwrap();
        for i in 0..files {
            std::fs::write(kept.join(format!("{:032x}-1", i)), b"x").unwrap();
        }
        dir
    }

    fn still(dir: &Path) -> usize {
        std::fs::read_dir(crate::convert::kept_dir(dir, "B")).into_iter().flatten().count()
    }

    #[cfg(windows)]
    #[test]
    fn a_task_that_begins_in_the_folder_does_not_wait_for_the_look_through_it() {
        const FILES: usize = 3000;
        let dir = folder("claimed", FILES);
        let own = Tidying::begin(dir.clone(), CancellationToken::new());
        let deleting = {
            let own = own.clone();
            std::thread::spawn(move || own.prune("B", &[]))
        };
        while still(&dir) == FILES {
            std::thread::yield_now();
        }
        // The folder is had at once, though its lock is held for the look;
        // and nothing more goes from it afterwards.
        let lock = claim(&dir).unwrap();
        let left = still(&dir);
        let (gone, _) = deleting.join().unwrap().expect("it had begun");
        assert_eq!((gone as usize, still(&dir)), (FILES - left, left));
        // The next server's turn does not come.
        assert_eq!(own.prune("B", &[]), None);
        drop(lock);
        assert_eq!(own.prune("B", &[]), None);
        own.end();
        assert!(!UNDER_WAY.lock().iter().any(|t| t.dir == dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn what_is_kept_is_left_while_another_launcher_works_in_the_folder() {
        let dir = folder("locked", 2);
        let own = Tidying::begin(dir.clone(), CancellationToken::new());
        let lock = lock_dir(&dir.join(META_DIR)).unwrap();
        assert_eq!((own.prune("B", &[]), still(&dir)), (None, 2));
        drop(lock);
        assert_eq!((own.prune("B", &[]), still(&dir)), (Some((2, 2)), 0));
        own.end();
        std::fs::remove_dir_all(&dir).unwrap();
        // Gone, as after an uninstall: nothing is made anew.
        assert_eq!(own.prune("B", &[]), None);
        assert!(!dir.exists());
    }
}
