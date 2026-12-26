//! Putting what has arrived into the files: making them, checking and
//! writing the chunks, the journal of what is written, and seeing all of it
//! onto the disk.

use super::*;

/// Files seen onto the disk at a time when a download ends (see `sync_files`).
const SYNC_THREADS: usize = 4;

/// Create folders and size every file the plan is going to write into,
/// counting them in `made` as they are done. `Ok(false)`: stopped by
/// `cancel`, with some of them made.
pub(super) fn prepare(plan: &Plan, cancel: &CancellationToken, made: &AtomicU64) -> Result<bool> {
    for d in &plan.dirs {
        std::fs::create_dir_all(d).ok();
    }
    for f in &plan.files {
        // A game is tens of thousands of files, and a virus scanner may
        // look at each as it is made: this can take a good while.
        if cancel.is_cancelled() {
            return Ok(false);
        }
        if let Some(parent) = f.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // The errors keep their kind: a full disk and a file in use are
        // told to the user as such (see `failure`).
        let file = patiently("opening", &f.path, || OpenOptions::new().write(true).create(true).truncate(false).open(&f.path))
            .with_context(|| format!("cannot open {}", f.path.display()))?;
        if file.metadata()?.len() != f.size {
            file.set_len(f.size).with_context(|| format!("cannot allocate {}", f.path.display()))?;
        }
        made.fetch_add(1, Ordering::Relaxed);
    }
    Ok(true)
}

pub(super) fn process_loop(inner: Arc<Inner>, rx: crossbeam_channel::Receiver<Job>) {
    let mut dctx = match zstd::bulk::Decompressor::new() {
        Ok(d) => d,
        Err(e) => {
            inner.fail(format!("zstd init failed: {}", e));
            return;
        }
    };
    let mut buf: Vec<u8> = Vec::new();
    while let Ok(job) = rx.recv() {
        let _in_hand = InHand(&inner.backlog, job.permit.num_permits());
        if inner.ctl.cancel.is_cancelled() {
            continue; // drain
        }
        let chunk = &inner.plan.chunks[job.idx as usize];
        let source = &inner.plan.sources[chunk.source as usize];
        let dsize = chunk.dsize as usize;

        let data: &[u8] = if source.compressed {
            buf.clear();
            buf.reserve(dsize.max(1));
            match dctx.decompress_to_buffer(&job.data[..], &mut buf) {
                Ok(_) => &buf[..],
                Err(_) => &[],
            }
        } else {
            &job.data[..]
        };

        let good = data.len() == dsize && Md5::digest(data).as_slice() == chunk.md5;
        if !good {
            if job.from_stage {
                inner.staged.lock().remove(&*chunk.name);
                inner.put_back(job.idx, true);
            } else {
                inner.requeue(job.idx, "corrupted chunk (hash mismatch)");
            }
            continue;
        }

        if inner.cfg.stage_only {
            if let Some(dir) = &inner.cfg.staging_dir {
                let tmp = dir.join(format!("{}.part", chunk.name));
                let dst = dir.join(&*chunk.name);
                // A file just made is what a virus scanner looks at next,
                // and this happens once for every chunk: see `patiently`.
                let res = patiently("writing", &tmp, || std::fs::write(&tmp, &job.data[..]))
                    .and_then(|_| patiently("renaming", &tmp, || std::fs::rename(&tmp, &dst)));
                if let Err(e) = res {
                    inner.cannot_write(&dst, &e);
                    continue;
                }
            }
            inner
                .progress
                .done_bytes
                .fetch_add(dsize as u64, Ordering::Relaxed);
        } else {
            let mut failed = false;
            for t in &chunk.targets {
                // Stopped meanwhile, by the user or by a write that failed
                // elsewhere: nothing more is begun, and nothing waited for.
                if inner.ctl.cancel.is_cancelled() {
                    failed = true;
                    break;
                }
                let path = &inner.plan.files[t.file as usize].path;
                let res = inner
                    .file(t.file)
                    .and_then(|f| patiently("writing", path, || write_all_at(&f, data, t.offset)));
                if let Err(e) = res {
                    // What fails once the download is ending is not what
                    // ended it: the failure that did is on record already,
                    // and a download the user stopped has not failed.
                    if !inner.ctl.cancel.is_cancelled() {
                        inner.cannot_write(path, &e);
                    }
                    failed = true;
                    break;
                }
                if let Some(j) = &inner.journal {
                    let _ = j.lock().write_all(&t.key.to_le_bytes());
                }
                inner.touched[t.file as usize].store(inner.started.elapsed().as_millis().max(1) as u64, Ordering::Relaxed);
                inner
                    .progress
                    .done_bytes
                    .fetch_add(dsize as u64, Ordering::Relaxed);
                let f = &inner.plan.files[t.file as usize];
                if f.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
                    // Last write for this file: release the handle.
                    inner.handles[t.file as usize].lock().take();
                }
            }
            if failed {
                continue;
            }
        }

        inner.got_through();
        if inner.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            // The last one. The connections that wait for a turn, or for a
            // chunk, have none coming: they are told, and leave.
            inner.ctl.wake.notify_waiters();
            inner.more.notify_waiters();
        }
    }
}

impl Inner {
    pub(super) fn file(&self, idx: u32) -> std::io::Result<Arc<File>> {
        let mut slot = self.handles[idx as usize].lock();
        if let Some(f) = slot.as_ref() {
            return Ok(f.clone());
        }
        // Not once the download is ending. A file that stays held is waited
        // for under this lock, and every thread with a chunk of it queues
        // here meanwhile: when the first has given up and ended the
        // download, the others are not to wait their two seconds each.
        if self.ctl.cancel.is_cancelled() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let path = &self.plan.files[idx as usize].path;
        let opened = patiently("opening", path, || {
            OpenOptions::new().write(true).create(true).truncate(false).open(path)
        });
        match opened {
            Ok(f) => {
                let f = Arc::new(f);
                *slot = Some(f.clone());
                Ok(f)
            }
            Err(e) => {
                // Put on record before the lock is let go, or the thread
                // that is next in line here would not find the download
                // ended yet and would wait its own two seconds. A download
                // the user stopped meanwhile has not failed.
                if !self.ctl.cancel.is_cancelled() {
                    self.cannot_write(path, &e);
                }
                Err(e)
            }
        }
    }

    /// Have the files written in the last minute, and the journal, put on
    /// the disk. Older writes Windows has long seen to by itself; should the
    /// computer go down before it has, the next run notices that it did
    /// (`util::crashed_since`) and reads the files again.
    pub(super) fn settle(&self) {
        self.settle_by(|paths| {
            if let Some(lost) = sync_files(paths) {
                self.not_on_the_disk(&lost);
            }
        });
    }

    /// End the download over what `sync_files` found. A drive that went as
    /// it ended takes with it what Windows had not yet written, and no write
    /// is left to fail over it: this is where it shows. Not on the disk is
    /// not downloaded, whatever the journal says.
    pub(super) fn not_on_the_disk(&self, lost: &anyhow::Error) {
        self.lost.store(true, Ordering::Relaxed);
        self.fail_for(lost.to_string(), failure::classify(lost));
    }

    /// `settle`, with `see_to` to put the files it is given on the disk.
    pub(super) fn settle_by(&self, see_to: impl FnOnce(&[&std::path::Path])) {
        // The journal goes to Windows before anything else: the launcher
        // may be on its way out with seconds to spare, and what is only in
        // this process then would be downloaded again. On the disk it is
        // made sure of last, as ever: after the files it speaks of.
        self.note_journal();
        // At the end of a download more is made sure of: from then on the
        // game counts as installed, and nothing looks at its files again.
        let (recent_ms, most) = if self.finished() { (300_000, usize::MAX) } else { (60_000, 4000) };
        let now = self.started.elapsed().as_millis() as u64;
        let recent = self.plan.files.iter().zip(&self.touched).filter(|(_, touched)| {
            let at = touched.load(Ordering::Relaxed);
            at != 0 && now.saturating_sub(at) <= recent_ms
        });
        let paths: Vec<&std::path::Path> = recent.map(|(file, _)| file.path.as_path()).take(most).collect();
        see_to(&paths);
        if let Some(j) = &self.journal {
            let mut j = j.lock();
            let _ = j.flush();
            let _ = j.get_ref().sync_data();
        }
    }

    /// Hand what the journal has gathered to Windows. From then on it
    /// outlives this process; a power cut it does not (see `settle`).
    pub(super) fn note_journal(&self) {
        if let Some(j) = &self.journal {
            let _ = j.lock().flush();
        }
    }
}

/// Have what was written to each of `paths` put on the disk. A few at a
/// time: the disk then takes several in one go, where one after another
/// each waits for a round of its own.
///
/// Returns what went wrong with the first of them that the disk would not
/// take, where the file is then not sure to be on it (see `sync_file`): an
/// error as `failure::lost_write` makes them. A file another program holds
/// at this moment is left to Windows, as all of them were before the last
/// minute.
pub fn sync_files(paths: &[&std::path::Path]) -> Option<anyhow::Error> {
    let next = AtomicUsize::new(0);
    let lost: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let sync = || {
        while let Some(path) = paths.get(next.fetch_add(1, Ordering::Relaxed)) {
            if let Some(e) = sync_file(path) {
                let text = format!("cannot put {} on the disk: {}", path.display(), e);
                lost.lock().get_or_insert_with(|| failure::lost_write_of(failure::of_io(&e), text));
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..SYNC_THREADS.min(paths.len()) {
            scope.spawn(sync);
        }
        sync();
    });
    lost.into_inner()
}

/// Have what was written to the file at `path` put on the disk. Returns
/// what went wrong where that puts the disk itself in doubt (see
/// `failure::disk_in_doubt`): the drive is gone, or reports errors. And
/// where the disk has no room for it after all (see `not_taken`).
///
/// Not so a file that is no longer there while its folder is: something
/// has taken it away since it was written (a virus scanner that minds one
/// file), on a drive that is as it was. A drive that went leaves no folder
/// to be found either. Nor a file system that has no such thing as putting
/// a file on the disk when asked, as some virtual and encrypted drives
/// have not: nothing is known to be lost there. Both end as they did
/// before this was looked at at all: the download is done, and a file
/// that is missing is fetched by the next task that looks.
fn sync_file(path: &std::path::Path) -> Option<std::io::Error> {
    let file = match OpenOptions::new().write(true).open(path) {
        Ok(file) => file,
        Err(e) => {
            let taken_away = e.kind() == std::io::ErrorKind::NotFound && path.parent().is_some_and(|folder| folder.is_dir());
            return Some(e).filter(|e| !taken_away && failure::disk_in_doubt(e));
        }
    };
    file.sync_data().err().filter(not_taken)
}

/// Whether what was written to a file is not sure to be on the disk where
/// putting it there failed with `e`. A write that finds no room is refused
/// there and then, and nothing is on record about it. Not so one that was
/// taken, and for which the room turns out to be missing only now, as on a
/// disk that is made larger as it fills or a share with a quota: that is on
/// record as written, and Windows throws it away.
pub(super) fn not_taken(e: &std::io::Error) -> bool {
    !no_such_thing(e) && (failure::disk_in_doubt(e) || matches!(failure::of_io(e), Some(Cause::NoSpace(_))))
}

/// Whether `e` says that what was asked for is not something the file
/// system does at all, rather than something that went wrong.
pub(super) fn no_such_thing(e: &std::io::Error) -> bool {
    // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_CALL_NOT_IMPLEMENTED.
    e.kind() == std::io::ErrorKind::Unsupported || (cfg!(windows) && matches!(e.raw_os_error(), Some(1 | 50 | 120)))
}

/// Read a resume journal: the set of chunk keys that were already written.
pub fn read_journal(path: &std::path::Path) -> HashSet<u64> {
    let mut out = HashSet::new();
    if let Ok(data) = std::fs::read(path) {
        for c in data.as_chunks::<8>().0 {
            out.insert(u64::from_le_bytes(*c));
        }
    }
    out
}
