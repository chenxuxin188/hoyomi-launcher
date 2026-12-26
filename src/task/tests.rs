use super::*;
use crate::sophon::proto::{AssetChunk, AssetProperty, SophonManifestProto};
use md5::{Digest, Md5};
use prost::Message;

const CHUNK: usize = 1000;

/// A task that does nothing, of the game "x", as `spec` says.
fn pretend(spec: &str) -> Option<Arc<GameTask>> {
    GameTask::pretend(spec, "x".into(), |_| "4.8.0".to_string())
}

#[test]
fn the_channel_a_game_is_told_it_is_from() {
    // A game converted from another server says the new one's channel and name.
    let global = "[General]\r\nchannel=1\r\ncps=hoyoverse\r\ngame_version=1.0.0\r\nsub_channel=0\r\ngame_biz=hyg_global\r\n";
    assert_eq!(config_ini_as(Some(global), "1.0.0", Source::China, "hyg_cn", true), "[General]\r\nchannel=1\r\ncps=mihoyo\r\ngame_version=1.0.0\r\nsub_channel=1\r\ngame_biz=hyg_cn\r\n");
    assert_eq!(config_ini_as(Some(global), "1.0.0", Source::China, "hyg_cn", false), global);
    let fresh = |source| config_ini(None, "7.3.0", source, "hk4e_cn");
    assert_eq!(fresh(Source::China), "[General]\r\nchannel=1\r\ncps=mihoyo\r\ngame_version=7.3.0\r\nsub_channel=1\r\ngame_biz=hk4e_cn\r\n");
    assert_eq!(fresh(Source::BiliGenshin), "[General]\r\nchannel=14\r\ncps=bilibili\r\ngame_version=7.3.0\r\nsub_channel=0\r\ngame_biz=hk4e_cn\r\n");
    assert!(config_ini(None, "9.2.0", Source::Global, "bh3_global").contains("cps=hoyoverse\r\ngame_version=9.2.0\r\nsub_channel=0\r\n"));
    // A file that is there keeps what it says, but for the version.
    let theirs = "[General]\r\nchannel=1\r\ncps=pcgw\r\ngame_version=7.2.0\r\nsub_channel=1\r\nother=kept\r\n";
    assert_eq!(config_ini(Some(theirs), "7.3.0", Source::China, "hk4e_cn"), theirs.replace("7.2.0", "7.3.0"));
    // Unless the folder becomes a Bilibili edition's.
    assert_eq!(
        config_ini(Some(theirs), "7.3.0", Source::BiliGenshin, "hk4e_cn"),
        "[General]\r\nchannel=14\r\ncps=bilibili\r\ngame_version=7.3.0\r\nsub_channel=0\r\nother=kept\r\n"
    );
    // Lines it lacks are added.
    assert_eq!(config_ini(Some("[General]\nplugin_sdk_version=1"), "1.0", Source::BiliZenless, "nap_cn"), "[General]\r\nplugin_sdk_version=1\r\ngame_version=1.0\r\nchannel=14\r\ncps=bilibili\r\nsub_channel=0\r\n");
}

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{:02x}", b)).collect()
}

/// A manifest for `files`, each cut into chunks of `CHUNK` bytes.
fn manifest(files: &[(&str, &[u8])]) -> LoadedManifest {
    let assets = files
        .iter()
        .map(|(name, data)| AssetProperty {
            asset_name: name.to_string(),
            asset_type: 0,
            asset_size: data.len() as i64,
            asset_hash_md5: hex(&Md5::digest(data)),
            asset_chunks: data
                .chunks(CHUNK)
                .enumerate()
                .map(|(i, part)| AssetChunk {
                    chunk_name: hex(&Md5::digest(part)),
                    chunk_decompressed_hash_md5: hex(&Md5::digest(part)),
                    chunk_on_file_offset: (i * CHUNK) as i64,
                    chunk_size: part.len() as i64,
                    chunk_size_decompressed: part.len() as i64,
                })
                .collect(),
        })
        .collect();
    let proto = SophonManifestProto { assets };
    LoadedManifest {
        field: "game".into(),
        source: ChunkSource {
            prefix: "https://example.invalid".into(),
            suffix: String::new(),
            compressed: false,
        },
        raw: proto.encode_to_vec(),
        proto,
    }
}

fn bytes(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed).wrapping_add((i / 256) as u8)).collect()
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hoyomi-test-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
    fn write(&self, rel: &str, data: &[u8]) {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn keys_of(m: &LoadedManifest) -> (HashSet<u64>, HashSet<String>) {
    let (mut keys, mut files) = (HashSet::new(), HashSet::new());
    plan::collect_keys(&m.proto, &mut keys, &mut files);
    (keys, files)
}

fn plan_for(root: &Path, target: &LoadedManifest, done: &HashSet<u64>, old_files: &HashSet<String>, mode: ScanMode) -> plan::Plan {
    plan_with(root, target, done, old_files, mode, None)
}

fn plan_with(
    root: &Path,
    target: &LoadedManifest,
    done: &HashSet<u64>,
    old_files: &HashSet<String>,
    mode: ScanMode,
    verified: Option<&plan::Verified>,
) -> plan::Plan {
    plan::build_plan(PlanInput {
        root,
        manifests: std::slice::from_ref(target),
        done,
        old_files,
        staged: &HashSet::new(),
        mode,
        scan: &ScanProgress::default(),
        cancel: &AtomicBool::new(false),
        verified,
        seeks: false,
    })
    .unwrap()
}

#[test]
fn a_scan_does_not_read_again_what_an_earlier_one_found_whole() {
    let dir = Folder::new("verified");
    let (a, b, c) = (bytes(1, 2500), bytes(2, 1800), bytes(3, 900));
    let m = manifest(&[("a.pck", &a), ("b.pck", &b), ("c.pck", &c)]);
    dir.write("a.pck", &a);
    dir.write("b.pck", &b);
    let mut short = c.clone();
    short[10] ^= 1;
    dir.write("c.pck", &short);
    let notes = dir.0.join("verified");
    let (none, no_files) = (HashSet::new(), HashSet::new());
    let scan = |notes: &plan::Verified| plan_with(&dir.0, &m, &none, &no_files, ScanMode::Verify, Some(notes)).chunks.len();
    // Writes other content of the same length, and says whether the
    // time of writing is to stay what it was.
    let overwrite = |rel: &str, data: &[u8], keep_time: bool| {
        let path = dir.0.join(rel);
        let written = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, data).unwrap();
        let later = if keep_time { written } else { written + std::time::Duration::from_secs(5) };
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(later).unwrap();
    };
    let mut bad_a = a.clone();
    bad_a[2000] ^= 1;

    // The first scan reads everything: two files whole, one chunk of the third wrong.
    assert_eq!(scan(&plan::Verified::open_at(&notes, 1000, None, |_| false)), 1);

    // Told apart from "read again" by a change that leaves no trace in
    // length or time: a scan that goes by its notes does not see it.
    overwrite("a.pck", &bad_a, true);
    assert_eq!(scan(&plan::Verified::open_at(&notes, 2000, None, |_| false)), 1, "a.pck was not read again");
    // The file that was not whole is read every time: once put right, it is found right.
    overwrite("c.pck", &c, true);
    assert_eq!(scan(&plan::Verified::open_at(&notes, 2000, None, |_| false)), 0);

    // A file written to since is read again.
    overwrite("b.pck", &bytes(9, 1800), false);
    assert_eq!(scan(&plan::Verified::open_at(&notes, 3000, None, |_| false)), 2, "both chunks of b.pck");
    // So is everything once the computer has gone down since the notes were begun...
    assert_eq!(scan(&plan::Verified::open_at(&notes, 4000, None, |since| since == 1000)), 3, "and the one of a.pck");
    // ... which begins them anew.
    overwrite("a.pck", &a, true);
    overwrite("b.pck", &b, true);
    assert_eq!(scan(&plan::Verified::open_at(&notes, 5000, None, |since| since < 4000)), 0);
    // Without notes, as ever.
    overwrite("a.pck", &bad_a, true);
    assert_eq!(plan_for(&dir.0, &m, &none, &no_files, ScanMode::Verify).chunks.len(), 1);

    // Notes cut off in the middle of a record lose that record only.
    overwrite("a.pck", &a, false);
    assert_eq!(scan(&plan::Verified::open_at(&notes, 6000, None, |_| false)), 0);
    let whole = std::fs::read(&notes).unwrap();
    assert_eq!(whole.len() % 24, 0);
    std::fs::write(&notes, &whole[..whole.len() - 7]).unwrap();
    overwrite("b.pck", &bytes(9, 1800), true);
    let after = scan(&plan::Verified::open_at(&notes, 6000, None, |_| false));
    assert!(after == 0 || after == 2, "b.pck is gone by, or read again, whichever record was cut");
    assert_eq!(std::fs::read(&notes).unwrap().len() % 24, 0);
}

#[test]
fn a_repair_goes_by_its_notes_for_six_hours_from_when_it_last_went_on() {
    let dir = Folder::new("verified-age");
    let (a, b) = (bytes(1, 2500), bytes(2, 1800));
    let m = manifest(&[("a.pck", &a), ("b.pck", &b)]);
    dir.write("a.pck", &a);
    dir.write("b.pck", &b);
    let notes = dir.0.join("verified");
    let (none, no_files) = (HashSet::new(), HashSet::new());
    let scan = |notes: &plan::Verified| plan_with(&dir.0, &m, &none, &no_files, ScanMode::Verify, Some(notes)).chunks.len();
    let open = |now: i64, max_age: Option<i64>| plan::Verified::open_at(&notes, now, max_age, |_| false);
    const HOUR: i64 = 3600;
    let limit = Some(REPAIR_NOTES_SECS);
    assert_eq!(REPAIR_NOTES_SECS, 6 * HOUR);

    // A repair reads both files and finds them whole; it is stopped
    // before it is done, so the notes stay.
    assert_eq!(scan(&open(1000, limit)), 0);
    // Damage that leaves no trace in length or time.
    let mut bad = a.clone();
    bad[2000] ^= 1;
    let written = std::fs::metadata(dir.0.join("a.pck")).unwrap().modified().unwrap();
    dir.write("a.pck", &bad);
    std::fs::File::options().write(true).open(dir.0.join("a.pck")).unwrap().set_modified(written).unwrap();

    // Gone on with five hours later, and five hours after that, to the
    // last second of six: what was read is not read again, though the
    // first of it was read sixteen hours before. The six hours run
    // from when the repair last went on, not from when it first began.
    assert_eq!(scan(&open(1000 + 5 * HOUR, limit)), 0);
    assert_eq!(scan(&open(1000 + 10 * HOUR, limit)), 0);
    let last = 1000 + 16 * HOUR;
    assert_eq!(scan(&open(last, limit)), 0);
    // An install that reads the files goes by notes however old, and
    // makes them no younger for a repair.
    assert_eq!(scan(&open(last + 90 * 24 * HOUR, None)), 0);
    assert_eq!(scan(&open(last + 6 * HOUR, limit)), 0, "the last second");
    // A repair asked for more than six hours after the last reads
    // everything, and finds it.
    let begun = last + 12 * HOUR + 1;
    assert_eq!(scan(&open(begun, limit)), 1, "the damaged chunk of a.pck");
    // That began the notes anew: b.pck, whole, is in them as of now.
    dir.write("a.pck", &a);
    let mut bad_b = b.clone();
    bad_b[100] ^= 1;
    let written = std::fs::metadata(dir.0.join("b.pck")).unwrap().modified().unwrap();
    dir.write("b.pck", &bad_b);
    std::fs::File::options().write(true).open(dir.0.join("b.pck")).unwrap().set_modified(written).unwrap();
    assert_eq!(scan(&open(begun + 60, limit)), 0, "a.pck is read and found right, b.pck gone by");
    // A clock set back to before the notes were last gone on with: as
    // good as too old.
    assert_eq!(scan(&open(begun - 60, limit)), 1, "the damaged chunk of b.pck");
    assert_eq!(scan(&open(begun - 60, None)), 1, "which no notes vouch for any more");

    // Whether the computer has gone down is asked of the time the
    // notes were last gone on with by a repair, each time: a crash
    // between two sittings is not missed for the time having moved on.
    dir.write("b.pck", &b);
    let asked = std::cell::Cell::new(0);
    let open_asking = |now: i64, max_age: Option<i64>, down_since: i64| {
        plan::Verified::open_at(&notes, now, max_age, |since| {
            asked.set(since);
            since <= down_since
        })
    };
    assert_eq!(scan(&open_asking(begun, limit, 0)), 0);
    assert_eq!(asked.get(), begun - 60);
    open_asking(begun + HOUR, None, 0);
    assert_eq!(asked.get(), begun, "gone on with by the repair an hour before");
    open_asking(begun + 2 * HOUR, limit, 0);
    assert_eq!(asked.get(), begun, "left as it was by a scan that holds the notes to no age");
    // Down at some time after that sitting began: nothing in them counts.
    let written_a = std::fs::metadata(dir.0.join("a.pck")).unwrap().modified().unwrap();
    dir.write("a.pck", &bad);
    std::fs::File::options().write(true).open(dir.0.join("a.pck")).unwrap().set_modified(written_a).unwrap();
    assert_eq!(scan(&open_asking(begun + 3 * HOUR, limit, begun + 2 * HOUR)), 1, "read again, and the damage found");
}

#[test]
fn a_hard_disk_is_read_by_fewer_hands_and_found_the_same() {
    let dir = Folder::new("verified-seeks");
    // More files than there are hands either way, one of them damaged
    // and one missing.
    let contents: Vec<(String, Vec<u8>)> = (0..40u8).map(|i| (format!("data/{:02}.pck", i), bytes(i, 1500 + i as usize * 37))).collect();
    let files: Vec<(&str, &[u8])> = contents.iter().map(|(name, data)| (name.as_str(), data.as_slice())).collect();
    let m = manifest(&files);
    for (name, data) in &files {
        dir.write(name, data);
    }
    let mut bad = contents[7].1.clone();
    bad[1200] ^= 1;
    dir.write("data/07.pck", &bad);
    std::fs::remove_file(dir.0.join("data/23.pck")).unwrap();
    let (none, no_files, scan) = (HashSet::new(), HashSet::new(), ScanProgress::default());
    let read = |seeks: bool| {
        let plan = plan::build_plan(PlanInput {
            root: &dir.0,
            manifests: std::slice::from_ref(&m),
            done: &none,
            old_files: &no_files,
            staged: &HashSet::new(),
            mode: ScanMode::Verify,
            scan: &scan,
            cancel: &AtomicBool::new(false),
            verified: None,
            seeks,
        })
        .unwrap();
        assert_eq!(scan.done.load(Ordering::Relaxed), scan.total.load(Ordering::Relaxed), "every file was gone through");
        let mut wanted: Vec<(PathBuf, u64)> = plan.chunks.iter().flat_map(|c| c.targets.iter().map(|t| (plan.files[t.file as usize].path.clone(), t.offset))).collect();
        wanted.sort();
        (wanted, plan.known.len())
    };
    let (any_disk, hard_disk) = (read(false), read(true));
    assert_eq!(any_disk, hard_disk);
    // The damaged chunk of one file, and all three of the missing one.
    let missing = dir.0.join("data/23.pck");
    assert_eq!(hard_disk.0, [(dir.0.join("data/07.pck"), 1000), (missing.clone(), 0), (missing.clone(), 1000), (missing, 2000)]);
}

#[test]
fn a_file_copied_from_another_server_is_not_read_again_by_the_scan_that_follows() {
    let dir = Folder::new("copied-then-scanned");
    let (donor, root) = (dir.0.join("donor"), dir.0.join("game"));
    let (a, b) = (bytes(1, 2500), bytes(2, 1800));
    let m = manifest(&[("a.pck", &a), ("b.pck", &b)]);
    // Another server has both files; the folder located has one, and
    // is read because nothing is on record about it.
    write_install_for_test(&donor, "1.0", &m.proto);
    dir.write("donor/a.pck", &a);
    dir.write("donor/b.pck", &b);
    dir.write("game/b.pck", &b);
    let notes_at = root.join("verified");
    let (scan, cancel) = (ScanProgress::default(), AtomicBool::new(false));
    let mut done = HashSet::new();
    let notes = plan::Verified::open_at(&notes_at, 1000, None, |_| false);
    let manifests = std::slice::from_ref(&m);
    let reused = crate::reuse::copy_shared(&root, manifests, std::slice::from_ref(&donor), &mut done, false, None, Some(&notes), false, &scan, &cancel).unwrap();
    assert_eq!((reused.files, reused.bytes), (1, a.len() as u64));
    drop(notes);

    // Told apart from "read" by damage that leaves no trace in length
    // or time, done to both files behind the launcher's back.
    for (name, data) in [("game/a.pck", &a), ("game/b.pck", &b)] {
        let path = dir.0.join(name);
        let written = std::fs::metadata(&path).unwrap().modified().unwrap();
        let mut bad = data.clone();
        bad[10] ^= 1;
        std::fs::write(&path, &bad).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(written).unwrap();
    }
    let notes = plan::Verified::open_at(&notes_at, 1001, None, |_| false);
    let plan = plan_with(&root, &m, &HashSet::new(), &HashSet::new(), ScanMode::Verify, Some(&notes));
    // b.pck was there before and is read; a.pck was hashed as it was
    // copied a moment ago, and is not read a second time.
    assert_eq!(plan.chunks.len(), 1);
    assert_eq!(plan.files[0].path, root.join("b.pck"));
}

#[test]
fn a_lost_write_is_put_on_record_in_the_folder_where_it_takes_it() {
    let dir = Folder::new("in-doubt");
    let notes = GameFolder(&dir.0).verified();
    // No record at all: nothing to write the doubt into.
    assert!(put_in_doubt(&dir.0).is_err());
    // An update under way that goes by its journal, and notes of an
    // earlier scan: the files are to be read, and the notes are gone.
    let mut under_way = state("1.0", Some("2.0"));
    under_way.journal_complete = true;
    under_way.save(&dir.0).unwrap();
    std::fs::write(&notes, b"what an earlier scan found whole").unwrap();
    put_in_doubt(&dir.0).unwrap();
    let after = InstallState::load(&dir.0).unwrap();
    assert!(after.needs_verify && !after.journal_complete && after.in_progress.as_deref() == Some("2.0"));
    assert!(!notes.exists());
    assert_eq!(trust(TaskKind::Update, &after, "2.0", false, true, false, false).mode, ScanMode::Verify);
    // Again, with no notes there: nothing to complain of.
    put_in_doubt(&dir.0).unwrap();
    // Nothing under way: the record stays as it is.
    state("1.0", None).save(&dir.0).unwrap();
    put_in_doubt(&dir.0).unwrap();
    assert!(!InstallState::load(&dir.0).unwrap().needs_verify);
    // A folder that is not there, as on a drive that is gone.
    assert!(put_in_doubt(&dir.0.join("gone")).is_err());
    assert!(forget_notes(&dir.0.join("gone")).is_ok(), "no notes to go by is all that is asked");
}

fn state(tag: &str, in_progress: Option<&str>) -> InstallState {
    InstallState {
        tag: tag.into(),
        fields: if tag.is_empty() { Vec::new() } else { vec!["game".into()] },
        in_progress: in_progress.map(String::from),
        ..Default::default()
    }
}

#[test]
fn what_a_task_may_take_for_granted() {
    use ScanMode::*;
    let mode = |kind, s: &InstallState, foreign, journal, crashed| {
        let t = trust(kind, s, "2.0", foreign, journal, crashed, false);
        (t.mode, t.journal_only)
    };
    let update = TaskKind::Update;
    // An installed version and nothing under way: its manifests.
    assert_eq!(mode(update, &state("1.0", None), false, false, false), (Fast, false));
    // Nothing at all: a first install.
    assert_eq!(mode(TaskKind::Install, &state("", None), false, false, false), (Fast, false));
    // Somebody else's install.
    assert_eq!(mode(TaskKind::Install, &state("", None), true, false, false), (Verify, false));
    assert_eq!(mode(TaskKind::Repair, &state("2.0", None), false, false, false), (Verify, false));
    assert_eq!(mode(TaskKind::Preload, &state("1.0", None), false, false, false), (Stage, false));

    // Resuming: the journal, and only the journal.
    let mut resumed = state("1.0", Some("2.0"));
    resumed.journal_complete = true;
    assert_eq!(mode(update, &resumed, false, true, false), (Fast, true));
    // ... unless it is gone, or the computer went down while it was written.
    assert_eq!(mode(update, &resumed, false, false, false), (Verify, false));
    assert_eq!(mode(update, &resumed, false, true, true), (Verify, false));
    // An update begun by an earlier launcher version left no such journal.
    assert_eq!(mode(update, &state("1.0", Some("2.0")), false, true, false), (Verify, false));
    // A first install begun by one did: there was nothing else to go by.
    assert_eq!(mode(TaskKind::Install, &state("", Some("2.0")), false, true, false), (Fast, true));

    // Left unfinished for another version: read the files, most are still good.
    let mut other = state("", Some("1.9"));
    other.journal_complete = true;
    assert_eq!(mode(TaskKind::Install, &other, false, false, false), (Verify, false));
    // A scan that was cut short.
    let mut cut = resumed.clone();
    cut.needs_verify = true;
    assert_eq!(mode(update, &cut, false, true, false), (Verify, false));

    // The drive went from under a download, and the folder could not
    // be made to say so: neither its journal nor the installed
    // version's manifests are gone by, whatever the record says.
    let doubted = |kind, s: &InstallState| {
        let t = trust(kind, s, "2.0", false, true, false, true);
        (t.mode, t.journal_only)
    };
    assert_eq!(doubted(update, &resumed), (Verify, false));
    assert_eq!(doubted(TaskKind::Install, &state("", Some("2.0"))), (Verify, false));
    assert_eq!(doubted(update, &state("1.0", None)), (Verify, false));
    assert_eq!(doubted(TaskKind::Repair, &state("2.0", None)), (Verify, false));
    // A pre-download writes into no file of the game.
    assert_eq!(doubted(TaskKind::Preload, &state("1.0", None)), (Stage, false));

    // The doubt outlived what it was about: the unfinished install was
    // discarded, and the folder holds no record, no journal and no
    // game. An install there is a first one, on record before anything
    // is copied or downloaded, and goes by nothing it finds.
    assert!(nothing_to_doubt(false, false, false));
    assert_eq!(mode(TaskKind::Install, &InstallState::default(), false, false, false), (Fast, false));
    // Anything of those three is something a task might go by.
    for (recorded, journal, has_exe) in [(true, false, false), (false, true, false), (false, false, true), (true, true, true)] {
        assert!(!nothing_to_doubt(recorded, journal, has_exe), "{} {} {}", recorded, journal, has_exe);
    }
}

/// The case behind `journal_complete`: a file of the installed version
/// has gone missing, the update makes it anew at full length (zeros), and
/// is stopped before the data arrives.
#[test]
fn a_file_made_but_not_filled_is_not_taken_for_whole() {
    let dir = Folder::new("holes");
    let (a, b) = (bytes(1, 3500), bytes(2, 2500));
    let old = manifest(&[("data/a.bin", &a), ("data/b.bin", &b)]);
    // The new version changes the end of b only.
    let mut b2 = b.clone();
    b2[2200] ^= 0xff;
    let new = manifest(&[("data/a.bin", &a), ("data/b.bin", &b2)]);
    dir.write("data/b.bin", &b);
    // a.bin is missing.
    let (installed, old_files) = keys_of(&old);

    // First plan of the update: the installed manifest counts.
    let first = plan_for(&dir.0, &new, &installed, &old_files, ScanMode::Fast);
    assert_eq!(first.chunks.len(), 4 + 1, "all of a, and the changed chunk of b");
    assert_eq!(first.known.len(), 2, "the two unchanged chunks of b");

    // The download makes a.bin at full length and is stopped right there.
    dir.write("data/a.bin", &vec![0u8; a.len()]);

    // Resumed on the journal alone, a is still to be fetched...
    let journal = dir.0.join("journal.bin");
    write_journal(&journal, &first.known).unwrap();
    let done = engine::read_journal(&journal);
    assert_eq!(done.len(), 2);
    let resumed = plan_for(&dir.0, &new, &done, &old_files, ScanMode::Fast);
    assert_eq!(resumed.chunks.len(), 5);
    // ... which going by the installed manifest again would have missed.
    let naive = plan_for(&dir.0, &new, &installed, &old_files, ScanMode::Fast);
    assert_eq!(naive.chunks.len(), 1);

    // Reading the files finds the same as the journal says.
    let verified = plan_for(&dir.0, &new, &HashSet::new(), &old_files, ScanMode::Verify);
    assert_eq!(verified.chunks.len(), 5);
    let mut known = verified.known.clone();
    known.sort();
    let mut journaled: Vec<u64> = done.into_iter().collect();
    journaled.sort();
    assert_eq!(known, journaled);
}

#[test]
fn only_a_pre_download_leaves_the_game_to_be_played() {
    use Phase::*;
    let all = [Preparing, Scanning, Reusing, Downloading, Finalizing, Done, Failed, Cancelled];
    for phase in all {
        // Under way, paused (which is no phase of its own) or failed: the game can be started.
        assert!(!in_the_way_of_play(TaskKind::Preload, phase), "{:?}", phase);
        for kind in [TaskKind::Install, TaskKind::Update, TaskKind::Repair, TaskKind::Move] {
            assert_eq!(in_the_way_of_play(kind, phase), !phase.is_final(), "{:?} {:?}", kind, phase);
        }
    }
    // As the tasks themselves answer.
    let preload = pretend("preload:paused:40").unwrap();
    assert!(preload.is_paused() && preload.phase() == Downloading && !preload.in_the_way_of_play());
    let update = pretend("update:paused:40").unwrap();
    assert!(update.in_the_way_of_play());
    let failed = pretend("update:failed:space").unwrap();
    assert!(!failed.in_the_way_of_play());
}

#[test]
fn a_task_that_fails_keeps_what_was_said_and_why() {
    let failed = |why: &str| pretend(&format!("install:failed:{}", why)).unwrap();
    let space = failed("space");
    assert_eq!(space.phase(), Phase::Failed);
    assert!(matches!(*space.cause.lock(), Some(Cause::NoSpace(Some((need, free)))) if need > free));
    assert!(space.error.lock().as_deref().unwrap().starts_with("not enough disk space: "));
    assert_eq!(*failed("busy").cause.lock(), Some(Cause::Busy));
    assert_eq!(*failed("taken").cause.lock(), Some(Cause::Taken));
    assert_eq!(*pretend("update:failed:taken").unwrap().cause.lock(), Some(Cause::Busy), "its folder is its own");
    assert_eq!(*failed("declined").cause.lock(), Some(Cause::Declined));
    assert_eq!(*failed("offline").cause.lock(), Some(Cause::Offline));
    assert_eq!(failed("offline").error.lock().as_deref(), Some("failed to query the Sophon build: no connection (simulated)"));
    #[cfg(windows)]
    {
        assert_eq!(*failed("full").cause.lock(), Some(Cause::NoSpace(None)));
        assert_eq!(*failed("inuse").cause.lock(), Some(Cause::InUse));
        assert_eq!(*failed("denied").cause.lock(), Some(Cause::Denied));
        // What Windows said stays to be read under the advice.
        let text = failed("inuse").error.lock().clone().unwrap();
        assert!(text.starts_with("cannot write D:\\Games\\") && text.contains("os error 32"), "{}", text);
    }
    let other = failed("other");
    assert_eq!(*other.cause.lock(), None);
    assert!(other.error.lock().as_deref().unwrap().contains("HTTP 500"));
}

#[test]
fn a_small_mark_shows_how_far_the_phase_has_got() {
    let at = |spec: &str| pretend(spec).unwrap().fraction();
    assert_eq!(at("install:preparing"), None);
    assert_eq!(at("install:finalizing"), None);
    assert_eq!(at("install:failed:space"), None);
    let near = |got: Option<f32>, want: f32| got.is_some_and(|g| (g - want).abs() < 0.001);
    assert!(near(at("install:downloading:25"), 0.25));
    assert!(near(at("preload:paused:80"), 0.8));
    assert!(near(at("repair:scanning:50"), 0.5));
    assert!(near(at("install:reusing:10"), 0.1));
    // Nothing to scan yet: not known, rather than none of it done.
    let bare = GameTask::new(TaskKind::Repair, "x".into(), "4.8.0".into());
    bare.set_phase(Phase::Scanning);
    assert_eq!(bare.fraction(), None);
    assert_eq!(pretend("install:nonsense").map(|t| t.phase()), None);
    assert_eq!(pretend("dance:downloading").map(|t| t.phase()), None);
    // The one thing that is downloaded while finishing.
    assert!(near(at("install:finalizing:40"), 0.4));
}

#[test]
fn an_install_gone_on_with_shows_the_whole_of_it() {
    let whole = |spec: &str| pretend(spec).unwrap().progress.shown();
    let (done, total) = whole("install:downloading:25");
    assert_eq!(total, 61_800_000_000);
    assert_eq!(done, total / 4);
    // Part of that was there before the run, and is no part of what
    // the run has written or has to write.
    let task = pretend("install:downloading:25").unwrap();
    let p = &task.progress;
    let (base, written) = (p.base_bytes.load(Ordering::Relaxed), p.done_bytes.load(Ordering::Relaxed));
    assert!(base > 0 && base + written == done && base + p.total_bytes.load(Ordering::Relaxed) == total);
    // An update is about what it changes: nothing was there before.
    let update = pretend("update:downloading:25").unwrap();
    assert_eq!(update.progress.base_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(update.progress.shown(), (done, total));
}

#[test]
fn the_states_of_a_download_can_be_put_on_show() {
    let of = |spec: &str| pretend(spec).unwrap();
    let on = |flag: &AtomicBool| flag.load(Ordering::Relaxed);
    for spec in ["install:allocating:40", "update:applying:40", "install:settling"] {
        assert_eq!(of(spec).phase(), Phase::Downloading, "{}", spec);
    }
    let allocating = of("install:allocating:40");
    assert!(allocating.progress.making_files() && allocating.progress.done_bytes.load(Ordering::Relaxed) == 0);
    let applying = of("update:applying:40");
    assert!(on(&applying.progress.applying) && !applying.progress.making_files());
    assert!(applying.progress.speed.load(Ordering::Relaxed) == 0 && applying.progress.eta_secs().is_some());
    let settling = of("install:settling");
    assert!(on(&settling.progress.settling) && settling.progress.fraction() == 1.0);
    let downloading = of("install:downloading:40");
    assert!(!on(&downloading.progress.applying) && !on(&downloading.progress.settling) && !downloading.progress.making_files());
    // Finishing has figures only while the component is on its way.
    assert_eq!(of("install:finalizing").scan.total.load(Ordering::Relaxed), 0);
    assert!(of("install:finalizing:40").scan.total.load(Ordering::Relaxed) > 0);
}

#[test]
fn a_paused_download_is_at_rest_once_nothing_of_it_moves() {
    let of = |spec: &str| pretend(spec).unwrap();
    assert!(of("install:paused:40").at_rest());
    assert!(of("move:paused:40").at_rest());
    // At work, or not a download: the figures move, or are about to.
    for spec in ["install:downloading:40", "install:stalled", "update:applying:40", "install:scanning:40", "install:preparing", "install:finalizing", "install:done", "install:failed"] {
        assert!(!of(spec).at_rest(), "{}", spec);
    }
    // Paused a moment ago: each of these is still on its way to nothing.
    let p = |task: &GameTask| task.progress.clone();
    type Set = fn(&Progress, u64);
    let running_down: [(&str, Set); 5] = [
        ("connections", |p, n| p.active.store(n as usize, Ordering::Relaxed)),
        ("speed", |p, n| p.speed.store(n, Ordering::Relaxed)),
        ("disk speed", |p, n| p.disk_speed.store(n, Ordering::Relaxed)),
        ("pace", |p, n| p.pace.store(n, Ordering::Relaxed)),
        ("graph", |p, n| *p.history.lock() = [0.0, n as f32, 0.0].into()),
    ];
    for (what, set) in running_down {
        let task = of("update:paused:40");
        set(&p(&task), 3);
        assert!(!task.at_rest(), "{}", what);
        set(&p(&task), 0);
        assert!(task.at_rest(), "{}", what);
    }
    // Paused while its files are made, or as it ends: those go on.
    let making = of("install:allocating:40");
    making.set_paused(true);
    assert!(!making.at_rest());
    let settling = of("install:settling");
    settling.set_paused(true);
    assert!(!settling.at_rest());
    // Being stopped: about to be gone.
    let stopped = of("install:paused:40");
    stopped.cancel();
    assert!(!stopped.at_rest());
}

#[test]
fn whoever_lifts_a_pause_wakes_the_window_that_waits_for_it() {
    use std::sync::atomic::AtomicUsize;
    let woken = Arc::new(AtomicUsize::new(0));
    let wake = || {
        let woken = woken.clone();
        move || {
            woken.fetch_add(1, Ordering::Relaxed);
        }
    };
    let count = || woken.load(Ordering::Relaxed);
    // Not at rest: nothing to wait for, and nothing is kept to call.
    let working = pretend("install:downloading:40").unwrap();
    assert!(!working.rests_until(wake()));
    working.set_paused(true);
    working.set_paused(false);
    assert_eq!(count(), 0);
    // At rest, and asked about on every layout: one call when it goes on.
    let task = pretend("install:paused:40").unwrap();
    assert!(task.rests_until(wake()));
    assert!(task.rests_until(wake()));
    task.set_paused(true);
    assert_eq!(count(), 0, "a pause wakes nobody");
    task.set_paused(false);
    assert_eq!(count(), 1);
    assert!(!task.at_rest());
    task.set_paused(false);
    assert_eq!(count(), 1, "told once");
    // Paused again and waited for again: told again.
    task.set_paused(true);
    assert!(task.rests_until(wake()));
    task.set_paused(false);
    assert_eq!(count(), 2);
}

/// Two tasks cannot be at work in one game folder; the second is told
/// so in a way the interface can explain.
#[cfg(windows)]
#[test]
fn a_game_folder_another_launcher_works_in_is_known_as_such() {
    let dir = Folder::new("busy");
    std::fs::create_dir(dir.0.join(META_DIR)).unwrap();
    let held = GameFolder(&dir.0).lock().unwrap();
    let second = GameFolder(&dir.0).lock().unwrap_err();
    assert_eq!(failure::classify(&second), Some(Cause::Busy));
    assert_eq!(second.to_string(), "another launcher instance is already working on this game folder");
    drop(held);
    GameFolder(&dir.0).lock().unwrap();
    // A folder that is not there is another matter.
    let gone = GameFolder(&dir.0.join("none")).lock().unwrap_err();
    assert_eq!(failure::classify(&gone), None);
    assert!(format!("{:#}", gone).starts_with("cannot open "), "{:#}", gone);
}

/// The real thing: a program of this test's own, started from a copy of
/// `cmd.exe` under the game's name, as the game is started from its exe
/// by whoever starts it.
#[cfg(windows)]
#[test]
fn a_game_that_runs_is_left_alone_whoever_started_it() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir = Folder::new("running");
    let game = dir.0.join("game");
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
    std::fs::create_dir_all(game.join("Data")).unwrap();
    std::fs::copy(system, game.join("Game.exe")).unwrap();
    std::fs::write(game.join("Data").join("a.bin"), b"data").unwrap();
    game_in_use(&game, "Game.exe").unwrap();
    // It stays until it is let go.
    let mut child = std::process::Command::new(game.join("Game.exe"))
        .args(["/c", "pause"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
    let running = game_in_use(&game, "Game.exe").unwrap_err();
    assert_eq!(failure::classify(&running), Some(Cause::InUse));
    assert!(running.to_string().starts_with("the game is running: ") && running.to_string().contains("Game.exe"), "{}", running);
    // A move is not begun: nothing is copied, and the task says why.
    let (task, to) = (GameTask::new(TaskKind::Move, String::new(), String::new()), dir.0.join("moved"));
    assert!(!run_move(&task, &game, &to, &to, Some("Game.exe"), &|| panic!("nothing was moved")));
    assert_eq!((task.phase(), *task.cause.lock()), (Phase::Failed, Some(Cause::InUse)));
    assert!(!to.exists() && game.join("Data").join("a.bin").is_file());
    drop(child.stdin.take());
    child.wait().unwrap();
    // It has ended: the game is free, and is moved.
    game_in_use(&game, "Game.exe").unwrap();
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    assert!(run_move(&task, &game, &to, &to, Some("Game.exe"), &|| {}));
    assert!(to.join("Game.exe").is_file() && !game.exists());
    // What says nothing of a game running: no such program, no name
    // for it, a name that leads out of the folder, no folder.
    game_in_use(&to, "Other.exe").unwrap();
    game_in_use(&to, "").unwrap();
    game_in_use(&to.join("Data"), "..\\Game.exe").unwrap();
    game_in_use(&dir.0.join("none"), "Game.exe").unwrap();
}

#[test]
fn an_installed_game_keeps_its_voice_packs_unless_they_were_chosen_anew() {
    let langs = |l: &[&str]| -> Vec<String> { l.iter().map(|l| l.to_string()).collect() };
    // The languages among what is installed, each once, whatever else is.
    let fields = langs(&["game", "ja-jp", "zh-cn", "ja-jp-extra", "asb"]);
    assert_eq!(installed_langs(&fields), langs(&["zh-cn", "ja-jp"]));
    assert!(installed_langs(&langs(&["game"])).is_empty() && installed_langs(&[]).is_empty());
    let installed = |in_progress: Option<&str>| InstallState { fields: fields.clone(), ..state("1.0", in_progress) };
    // Installed in full: what it has, whatever was ticked and left on
    // record since, be that more, fewer or none.
    for stored in [langs(&["zh-cn"]), langs(&["zh-cn", "ja-jp", "en-us"]), langs(&["ko-kr"]), langs(&[])] {
        assert_eq!(langs_in_force(&stored, Some(&installed(None))), langs(&["zh-cn", "ja-jp"]), "{:?}", stored);
    }
    // An update or a change of packs that was begun and not finished
    // goes on towards what it was begun for.
    assert_eq!(langs_in_force(&langs(&["zh-cn"]), Some(&installed(Some("2.0")))), langs(&["zh-cn"]));
    assert_eq!(langs_in_force(&langs(&["zh-cn", "en-us"]), Some(&installed(Some("1.0")))), langs(&["zh-cn", "en-us"]));
    // A first install that has not finished, a folder that was located
    // and one with nothing in it: what was ticked for the install.
    assert_eq!(langs_in_force(&langs(&["en-us"]), Some(&state("", Some("2.0")))), langs(&["en-us"]));
    assert_eq!(langs_in_force(&langs(&["en-us"]), Some(&state("", None))), langs(&["en-us"]));
    assert_eq!(langs_in_force(&langs(&["en-us"]), None), langs(&["en-us"]));
    // The same packs in another order are the same packs.
    assert!(same_langs(&langs(&["ja-jp", "zh-cn"]), &langs(&["zh-cn", "ja-jp"])));
    assert!(same_langs(&[], &[]));
    assert!(!same_langs(&langs(&["zh-cn"]), &langs(&["zh-cn", "ja-jp"])) && !same_langs(&langs(&["zh-cn", "ja-jp"]), &langs(&["zh-cn"])));
}

/// The real thing: the record held by another program for longer than
/// it is waited for. A task that took that for no record would go by
/// the voice packs in the settings, on a game that is installed.
#[cfg(windows)]
#[test]
fn a_record_that_will_not_be_read_fails_the_task_and_is_not_taken_for_none() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = Folder::new("record-held");
    let installed = InstallState { fields: vec!["game".into(), "zh-cn".into(), "ja-jp".into()], ..state("1.0", None) };
    installed.save(&dir.0).unwrap();
    let stored = vec!["zh-cn".to_string()];
    // Read: the game keeps the packs it has, whatever the settings name.
    let read = InstallState::for_task(&dir.0).unwrap();
    assert_eq!(langs_in_force(&stored, read.as_ref()), ["zh-cn", "ja-jp"]);
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(GameFolder(&dir.0).state()).unwrap();
    let began = std::time::Instant::now();
    let unread = InstallState::for_task(&dir.0).unwrap_err();
    assert!(began.elapsed() >= std::time::Duration::from_secs(1), "it was waited for first: {:?}", began.elapsed());
    // With the sentence there is for it, and Retry.
    assert_eq!(failure::classify(&unread), Some(Cause::InUse));
    assert!(format!("{:#}", unread).starts_with("cannot read the record in ") && format!("{:#}", unread).contains("os error 32"), "{:#}", unread);
    drop(held);
    assert_eq!(InstallState::for_task(&dir.0).unwrap().map(|s| s.tag), Some("1.0".into()));
    // No record, and one that does not read as one, are no failure:
    // a first install, and a folder to be read anew.
    assert!(InstallState::for_task(&dir.0.join("none")).unwrap().is_none());
    dir.write(".hoyomi/state.json", b"{\"tag\":");
    assert!(InstallState::for_task(&dir.0).unwrap().is_none());
}

#[test]
fn files_the_game_no_longer_has_are_deleted_and_those_that_stay_are_counted() {
    let dir = Folder::new("obsolete");
    for name in ["a.pck", "b.pck", "sub/c.pck"] {
        dir.write(name, b"old");
    }
    let all = [dir.0.join("a.pck"), dir.0.join("b.pck"), dir.0.join("sub").join("c.pck"), dir.0.join("never-there.pck")];
    // One that is not there any more is no file left behind.
    assert_eq!(remove_obsolete(&all), 0);
    assert!(all.iter().all(|f| !f.exists()));
    assert_eq!(remove_obsolete(&[]), 0);
    // One that another program holds stays, is counted, and keeps none
    // of the others from going.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        dir.write("a.pck", b"old");
        dir.write("held.pck", b"old");
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.0.join("held.pck")).unwrap();
        assert_eq!(remove_obsolete(&[dir.0.join("held.pck"), dir.0.join("a.pck")]), 1);
        assert!(dir.0.join("held.pck").is_file() && !dir.0.join("a.pck").exists());
        drop(held);
        assert_eq!(remove_obsolete(&[dir.0.join("held.pck")]), 0);
        assert!(!dir.0.join("held.pck").exists());
    }
}

#[test]
fn a_game_is_not_moved_into_itself() {
    let dir = Folder::new("overlap");
    let game = dir.0.join("Games").join("Genshin Impact");
    std::fs::create_dir_all(game.join("Data")).unwrap();
    let other = dir.0.join("Elsewhere");
    let spelled = |p: &Path, f: fn(&str) -> String| PathBuf::from(f(&p.to_string_lossy()));
    // Outside each other: fine, whether the target exists yet or not.
    assert!(!overlapping(&game, &other));
    assert!(!overlapping(&game, &dir.0.join("Games").join("Genshin Impact 2")));
    // The same folder, inside it, around it.
    assert!(overlapping(&game, &game));
    assert!(overlapping(&game, &game.join("new")));
    assert!(overlapping(&game, &game.join("Data").join("deeper").join("still")));
    assert!(overlapping(&game, &dir.0.join("Games")));
    // In another spelling, which Windows takes for the same folder.
    assert!(overlapping(&game, &spelled(&game, |s| s.to_uppercase()).join("new")));
    assert!(overlapping(&spelled(&game, |s| s.to_lowercase()), &game.join("new")));
    // By a roundabout way, or not to be told at all.
    assert!(overlapping(&game, &game.join("..").join("Genshin Impact").join("new")));
    assert!(overlapping(&game, Path::new("new")));

    // And the move itself refuses, leaving everything where it was.
    std::fs::write(game.join("Data").join("a.bin"), b"data").unwrap();
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    let to = spelled(&game, |s| s.to_uppercase()).join("new");
    assert!(!run_move(&task, &game, &to, &to, None, &|| panic!("nothing was moved")));
    assert_eq!(std::fs::read(game.join("Data").join("a.bin")).unwrap(), b"data");
    assert!(!game.join("new").exists());

    // A real move says where the game is before the old folder goes.
    let told = std::cell::Cell::new(false);
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    assert!(run_move(&task, &game, &other, &other, None, &|| {
        assert!(other.join("Data").join("a.bin").is_file());
        told.set(true);
    }));
    assert!(told.get() && !game.exists());
}

#[test]
fn folders_are_told_apart_as_written_and_as_the_disk_has_them() {
    let dir = Folder::new("overlap-kinds");
    let game = dir.0.join("Genshin Impact");
    std::fs::create_dir_all(&game).unwrap();
    // As written: the spelling Windows does not care about, and no more.
    let written = |a: &str, b: &str| overlap_as_written(Path::new(a), Path::new(b));
    assert!(written("D:\\Games\\Genshin Impact", "d:/games/genshin impact/"));
    assert!(written("D:\\Games\\Genshin Impact\\China", "D:\\Games\\Genshin Impact"));
    assert!(written("D:\\Games", "D:\\Games\\Genshin Impact"));
    assert!(!written("D:\\Games\\Genshin Impact", "D:\\Games\\Genshin Impact 2"));
    assert!(!written("D:\\Games\\Genshin Impact\\China", "D:\\Games\\Genshin Impact\\Bilibili"));
    assert!(!written("D:\\Games\\A", "E:\\Games\\A"));
    // A field left empty, or a name alone, is no folder: not even one
    // on a share, whose path begins as an empty one ends.
    assert!(!written("", "\\\\nas\\games\\A") && !written("\\\\nas\\games\\A", "") && !written("Games", "Games"));
    assert!(written("\\\\nas\\games\\A\\Bilibili", "\\\\NAS\\Games\\A"));
    // As the disk has them: yes, no, or not to be told.
    assert_eq!(overlap(&game, &game.join("new")), Some(true));
    assert_eq!(overlap(&game, &dir.0.join("Elsewhere")), Some(false));
    assert_eq!(overlap(&game, Path::new("new")), None);
    assert_eq!(overlap(&game, &game.join("..").join("Genshin Impact")), None);
    // A drive that is not there: a move takes that for "may be the same".
    let absent = ('D'..='Z').map(|l| PathBuf::from(format!("{}:\\Games\\X", l))).find(|p| !p.ancestors().last().unwrap().exists());
    if let Some(absent) = absent {
        assert_eq!(overlap(&game, &absent), None);
        assert!(overlapping(&game, &absent));
    }
}

/// What is left where a move was cut short with no chance to tidy up
/// (the launcher ended, the power went) makes way for the next try.
#[test]
fn what_a_move_left_unfinished_makes_way_for_the_next() {
    let dir = Folder::new("move-again");
    let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
    std::fs::create_dir_all(game.join("Data")).unwrap();
    std::fs::write(game.join("Data").join("a.bin"), b"data").unwrap();
    // Half a copy, with the mark of the move it is from: of the game
    // as it was then, a version before, and of more than got there.
    std::fs::create_dir_all(to.join("Data")).unwrap();
    std::fs::write(to.join("Data").join("a.bin"), b"da").unwrap();
    std::fs::write(to.join("Data").join("old.bin"), b"of a version before").unwrap();
    marked(&to, &game, &["Data", "Later"], &["Data/a.bin", "Data/old.bin", "Later/never.bin"]);
    assert!(left_by_a_move(&to) && !being_moved_into(&to) && !left_by_a_move(&game));

    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    assert!(run_move(&task, &game, &to, &to, None, &|| {}), "{:?}", task.error.lock());
    assert_eq!(std::fs::read(to.join("Data").join("a.bin")).unwrap(), b"data");
    assert!(!to.join("Data").join("old.bin").exists(), "what the cut-short move left is gone");
    assert!(!left_by_a_move(&to) && !game.exists());
    assert_eq!(*task.left_behind.lock(), None);
}

/// Puts the mark of a move from `from` that copies these into `to`.
fn marked(to: &Path, from: &Path, dirs: &[&str], files: &[&str]) {
    let dirs: Vec<PathBuf> = dirs.iter().map(PathBuf::from).collect();
    let files: Vec<(PathBuf, u64)> = files.iter().map(|f| (PathBuf::from(f), 0)).collect();
    std::fs::write(to.join(MOVING), Left::text(from, &dirs, &files)).unwrap();
}

/// Waits for something another thread is about to bring about.
fn wait_for(what: &str, is: impl Fn() -> bool) {
    let began = std::time::Instant::now();
    while !is() {
        assert!(began.elapsed() < std::time::Duration::from_secs(20), "waited in vain for {}", what);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn a_mark_lists_what_its_move_puts_there_and_is_read_whole_or_not_at_all() {
    let from = Path::new("D:\\Games\\Star Rail");
    let dirs = vec![PathBuf::from("Data"), Path::new("Data").join("Deep")];
    let files = vec![(PathBuf::from("a.bin"), 4), (Path::new("Data").join("Deep").join("名前 c.bin"), 9)];
    let text = Left::text(from, &dirs, &files);
    let left = Left::read(&text).expect("what was written is read");
    assert_eq!(left, Left { from: from.to_string_lossy().to_string(), dirs: dirs.clone(), files: files.iter().map(|f| f.0.clone()).collect() });
    assert_eq!(Left::read(&Left::text(from, &[], &[])).map(|l| l.dirs.len() + l.files.len()), Some(0));
    // Cut short anywhere, it is no list: not after a line, not within one.
    for cut in 0..text.len() {
        if text.is_char_boundary(cut) {
            assert_eq!(Left::read(&text[..cut]), None, "cut after {} bytes", cut);
        }
    }
    // Nor is what an earlier build wrote (the folder moved from, and no
    // more), nothing at all, or a list with more after its end.
    assert_eq!(Left::read("D:\\Games\\Star Rail"), None);
    assert_eq!(Left::read(""), None);
    assert_eq!(Left::read(&format!("{}f\tb.bin\n", text)), None);
    // A list that names anything but what is below the folder is not
    // gone by: the folder above, a full path, another drive.
    let naming = |line: &str| Left::read(&format!("{}\nfrom\tD:\\Games\\X\n{}\nend\t1\n", MOVING_HEAD, line));
    assert!(naming("f\tData\\a.bin").is_some() && naming("d\tData").is_some());
    for line in ["f\t..\\thesis.docx", "f\tData\\..\\..\\thesis.docx", "f\tC:\\Windows\\win.ini", "f\t\\Windows\\win.ini", "d\tC:", "d\t\\\\nas\\share\\x", "f\t", "x\ta.bin", "f a.bin"] {
        assert_eq!(naming(line), None, "{:?}", line);
    }
}

/// Between a folder being found empty and the mark being put into it,
/// another move may have renamed its game to that place: such a folder
/// is not marked as what this move copies into, nor copied into.
#[test]
fn a_folder_that_was_filled_since_it_was_found_empty_is_not_marked() {
    let dir = Folder::new("mark-late");
    let (from, to) = (dir.0.join("Game"), dir.0.join("New"));
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(to.join("theirs.bin"), b"another game").unwrap();
    let refused = Mark::begin(&from, &to, &[], &[(PathBuf::from("a.bin"), 4)]).err().expect("not marked");
    assert!(refused.to_string().ends_with("already exists and is not empty"), "{}", refused);
    assert!(!left_by_a_move(&to));
    assert_eq!(std::fs::read(to.join("theirs.bin")).unwrap(), b"another game");
    // An empty one is, and a second mark is not put beside the first.
    std::fs::remove_file(to.join("theirs.bin")).unwrap();
    let mark = Mark::begin(&from, &to, &[], &[(PathBuf::from("a.bin"), 4)]).unwrap();
    assert!(left_by_a_move(&to));
    let second = Mark::begin(&from, &to, &[], &[]).err().expect("marked already");
    assert!(second.to_string().starts_with("another move is copying into"), "{}", second);
    mark.remove().unwrap();
    drop(mark);
    assert!(!left_by_a_move(&to));
}

/// A folder that carries the mark and holds more than the mark lists
/// has been put to other use since: nothing in it is deleted.
#[test]
fn what_was_put_into_the_folder_since_is_not_deleted_with_what_a_move_left() {
    let dir = Folder::new("move-since");
    let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
    std::fs::create_dir_all(game.join("Data")).unwrap();
    std::fs::write(game.join("Data").join("a.bin"), b"data").unwrap();
    let refused = |why: &str| {
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(!run_move(&task, &game, &to, &to, None, &|| panic!("nothing was moved")), "{}", why);
        assert!(task.error.lock().as_deref().is_some_and(|e| e.ends_with("already exists and is not empty")), "{}: {:?}", why, task.error.lock());
        assert_eq!(std::fs::read(game.join("Data").join("a.bin")).unwrap(), b"data");
        assert!(left_by_a_move(&to), "{}: still known for what it is", why);
    };

    // Half a copy, and a file of the user's beside it.
    std::fs::create_dir_all(to.join("Data")).unwrap();
    std::fs::write(to.join("Data").join("a.bin"), b"da").unwrap();
    std::fs::write(to.join("thesis.docx"), b"years of work").unwrap();
    marked(&to, &game, &["Data"], &["Data/a.bin"]);
    refused("a file the move did not put there");
    assert_eq!(std::fs::read(to.join("thesis.docx")).unwrap(), b"years of work");
    assert_eq!(std::fs::read(to.join("Data").join("a.bin")).unwrap(), b"da", "nor is the half copy touched");

    // In a folder the move made, or in one of its own.
    std::fs::remove_file(to.join("thesis.docx")).unwrap();
    std::fs::write(to.join("Data").join("save.dat"), b"theirs").unwrap();
    refused("a file in a folder of the move's");
    std::fs::remove_file(to.join("Data").join("save.dat")).unwrap();
    std::fs::create_dir_all(to.join("Other Game")).unwrap();
    refused("a folder the move did not make");
    assert!(to.join("Other Game").is_dir() && to.join("Data").join("a.bin").is_file());
    std::fs::remove_dir(to.join("Other Game")).unwrap();

    // A mark that does not say what its move put there (cut short as it
    // was written, or of a build that wrote no list) is no leave to
    // delete anything.
    std::fs::write(to.join(MOVING), game.to_string_lossy().as_bytes()).unwrap();
    refused("a mark without a list");
    assert_eq!(std::fs::read(to.join("Data").join("a.bin")).unwrap(), b"da");
    // With nothing beside it, it is all there is to clear.
    std::fs::remove_dir_all(to.join("Data")).unwrap();
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    assert!(run_move(&task, &game, &to, &to, None, &|| {}), "{:?}", task.error.lock());
    assert_eq!(std::fs::read(to.join("Data").join("a.bin")).unwrap(), b"data");
    assert!(!left_by_a_move(&to) && !game.exists());
}

/// While a move copies into a folder, the folder is not what a move
/// left unfinished: another move to it is refused, and nothing of the
/// copy under way is cleared from under it.
#[cfg(windows)]
#[test]
fn a_folder_a_move_is_copying_into_is_not_cleared_by_another() {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    let dir = Folder::new("move-two");
    let (one, other, to) = (dir.0.join("One"), dir.0.join("Other"), dir.0.join("New"));
    let data = bytes(9, 3000);
    std::fs::create_dir_all(one.join("Data")).unwrap();
    std::fs::write(one.join("a.bin"), &data).unwrap();
    std::fs::write(one.join("Data").join("b.bin"), &data).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("a.bin"), b"another game").unwrap();
    // Held, so that the folder is copied rather than renamed.
    let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(one.join("a.bin")).unwrap();

    // Paused: the copy stays where it is, at its first file.
    let first = GameTask::new(TaskKind::Move, String::new(), String::new());
    first.set_paused(true);
    std::thread::scope(|scope| {
        let copying = scope.spawn(|| run_move(&first, &one, &to, &to, None, &|| {}));
        wait_for("the copy to begin", || first.phase() == Phase::Downloading || first.phase().is_final());
        assert!(left_by_a_move(&to) && being_moved_into(&to), "{:?}", first.error.lock());

        let second = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(!run_move(&second, &other, &to, &to, None, &|| panic!("nothing was moved")));
        assert!(second.error.lock().as_deref().is_some_and(|e| e.starts_with("another move is copying into")), "{:?}", second.error.lock());
        assert_eq!(std::fs::read(other.join("a.bin")).unwrap(), b"another game");
        assert!(left_by_a_move(&to) && being_moved_into(&to), "the mark of the first is where it was");

        first.set_paused(false);
        assert!(copying.join().unwrap(), "{:?}", first.error.lock());
    });
    assert_eq!(std::fs::read(to.join("a.bin")).unwrap(), data);
    assert_eq!(std::fs::read(to.join("Data").join("b.bin")).unwrap(), data);
    assert!(!left_by_a_move(&to) && !being_moved_into(&to));
    drop(held);
}

/// A game in `dir` for a move to copy: many small files in a few folders,
/// some that a thread reads in more than one go, an empty one, and the
/// launcher's record. Returns what `move_install` would hand to the copy.
fn game_to_copy(dir: &Folder) -> (PathBuf, PathBuf, Vec<(PathBuf, u64)>) {
    let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
    for i in 0..300usize {
        dir.write(&format!("Game/Data/{}/{}.bin", i % 7, i), &bytes(i as u8, i * 13));
    }
    for i in 0..3usize {
        dir.write(&format!("Game/{}.pck", i), &bytes(i as u8, 5_000_000 + i));
    }
    dir.write(&format!("Game/{}/state.json", META_DIR), b"{}");
    std::fs::create_dir_all(&to).unwrap();
    let (_, mut files) = list_files(&game).unwrap();
    record_last(&mut files);
    (game, to, files)
}

/// The originals are deleted once the copy says it is done: by then every
/// file has been seen onto the disk, whole, and the record of the game was
/// not there before the last of the others was.
#[test]
fn a_move_sees_every_file_onto_the_disk_and_the_record_last() {
    let record = Path::new(META_DIR).join("state.json");
    for hands in [1, 4] {
        let dir = Folder::new(&format!("move-hands-{}", hands));
        let (game, to, files) = game_to_copy(&dir);
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        let seen = Mutex::new(Vec::new());
        let sync = |file: &std::fs::File, path: &Path| {
            let rel = path.strip_prefix(&to).unwrap().to_path_buf();
            assert_eq!(file.metadata().unwrap().len(), std::fs::metadata(game.join(&rel)).unwrap().len(), "written to its end");
            assert!(rel == record || !to.join(&record).exists(), "the record is there before {}", rel.display());
            seen.lock().push(rel);
            Ok(())
        };
        assert_eq!(copy_game(&task, &game, &to, &files, hands, &sync).unwrap(), Outcome::Completed);
        let mut seen = seen.into_inner();
        assert_eq!(seen.last(), Some(&record));
        let mut all: Vec<PathBuf> = files.iter().map(|f| f.0.clone()).collect();
        seen.sort();
        all.sort();
        assert_eq!(seen, all, "each of them, once");
        for rel in &all {
            assert!(std::fs::read(to.join(rel)).unwrap() == std::fs::read(game.join(rel)).unwrap(), "{}", rel.display());
            let written = |root: &Path| std::fs::metadata(root.join(rel)).unwrap().modified().unwrap();
            assert_eq!(written(&to), written(&game), "{} keeps its time", rel.display());
        }
        assert_eq!(task.progress.done_bytes.load(Ordering::Relaxed), files.iter().map(|f| f.1).sum::<u64>());
    }
}

/// One file the disk will not take ends the copy, whatever the reason: the
/// game is not at the new place, and nothing there says it is.
#[test]
fn a_move_ends_with_the_first_file_the_disk_will_not_take() {
    for hands in [1, 4] {
        let dir = Folder::new(&format!("move-refused-{}", hands));
        let (game, to, files) = game_to_copy(&dir);
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        // A full disk that says so only when it is asked to have written.
        let refuse = |_: &std::fs::File, path: &Path| if path.ends_with("250.bin") { Err(std::io::ErrorKind::StorageFull.into()) } else { Ok(()) };
        let error = copy_game(&task, &game, &to, &files, hands, &refuse).unwrap_err();
        assert!(error.to_string().starts_with("cannot write ") && error.to_string().ends_with("250.bin"), "{:#}", error);
        assert_eq!(failure::classify(&error), Some(Cause::NoSpace(None)));
        assert!(!to.join(META_DIR).join("state.json").exists());

        // Nor is a file that something takes away once it is written.
        let take = |_: &std::fs::File, path: &Path| if path.ends_with("250.bin") { std::fs::remove_file(path) } else { Ok(()) };
        assert!(copy_game(&task, &game, &to, &files, hands, &take).is_err());
        assert!(!to.join(META_DIR).join("state.json").exists());
    }
}

/// Several threads copy: all of them rest while the move is paused, and all
/// of them end when it is stopped, paused or not.
#[test]
fn a_move_of_many_hands_rests_and_stops_as_one() {
    let dir = Folder::new("move-pause");
    let (game, to, files) = game_to_copy(&dir);
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    let done = || task.progress.done_bytes.load(Ordering::Relaxed);
    let synced = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        // Paused by the first file that is seen onto the disk.
        let sync = |_: &std::fs::File, _: &Path| {
            if synced.fetch_add(1, Ordering::Relaxed) == 0 {
                task.set_paused(true);
            }
            Ok(())
        };
        let (task, game, to, files) = (&task, &game, &to, &files);
        let copying = scope.spawn(move || copy_game(task, game, to, files, 4, &sync));
        wait_for("the pause", || task.is_paused());
        // What was being read at that moment is written yet.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let at = done();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(done(), at, "at rest");
        assert!(!copying.is_finished() && at < files.iter().map(|f| f.1).sum::<u64>());
        task.cancel();
        assert_eq!(copying.join().unwrap().unwrap(), Outcome::Cancelled);
    });
    assert!(!to.join(META_DIR).join("state.json").exists());
}

/// Several files at a time only between disks that both say they have no
/// head to move. A drive that does not say, as many a hard disk behind a
/// USB adapter, is written to as one that has.
#[test]
fn a_move_copies_one_file_at_a_time_unless_both_disks_say_they_do_not_seek() {
    assert_eq!(hands(Some(false), Some(false), 8), 4);
    for (from, to) in [(Some(true), Some(false)), (Some(false), Some(true)), (Some(false), None), (None, Some(false)), (None, None)] {
        assert_eq!(hands(from, to, 8), 1, "{:?} {:?}", from, to);
    }
    // What is copied from another server's install goes by the same: a place
    // without a drive letter is one that nothing is said of.
    #[cfg(windows)]
    assert!(copied_singly(Path::new(r"\\server\share\Game")));
}

/// What a copy of several files at a time has to bring along as one after
/// another did: files below a path longer than Windows once allowed, files
/// that may not be written to, empty ones, and folders with nothing in them.
#[cfg(windows)]
#[test]
fn a_move_brings_long_paths_read_only_files_and_empty_folders() {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    let dir = Folder::new("move-odd");
    let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
    let deep = format!("{0}/{0}/{0}/{0}/{0}/{0}", "a folder with a name of its own and fifty letters");
    let files = [format!("{}/b.bin", deep), "read only.bin".to_string(), "Data/empty.bin".to_string(), format!("{}/state.json", META_DIR)];
    for (i, rel) in files.iter().enumerate() {
        std::fs::create_dir_all(game.join(rel).parent().unwrap()).unwrap();
        std::fs::write(game.join(rel), bytes(i as u8, if rel.ends_with("empty.bin") { 0 } else { 3000 })).unwrap();
    }
    std::fs::create_dir_all(game.join("Nothing/Here")).unwrap();
    let mut rights = std::fs::metadata(game.join(&files[1])).unwrap().permissions();
    rights.set_readonly(true);
    std::fs::set_permissions(game.join(&files[1]), rights).unwrap();
    // Held until the copy is there, so that the folder is copied rather than renamed.
    let held = std::cell::Cell::new(Some(std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(game.join("Data/empty.bin")).unwrap()));
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    assert!(run_move(&task, &game, &to, &to, None, &|| drop(held.take())), "{:?}", task.error.lock());
    assert_eq!(task.progress.done_bytes.load(Ordering::Relaxed), 9000);
    for (i, rel) in files.iter().enumerate() {
        assert!(std::fs::read(to.join(rel)).unwrap() == bytes(i as u8, if i == 2 { 0 } else { 3000 }), "{}", rel);
    }
    assert!(to.join("Nothing/Here").is_dir() && !left_by_a_move(&to));
    assert!(!game.exists(), "{:?}", task.left_behind.lock());
}

#[test]
fn a_move_leaves_the_room_free_that_every_task_does() {
    let spare = failure::SPARE_BYTES;
    assert!(room_for(1000, 1000 + spare).is_ok());
    // Room for the files alone fills the disk to the last byte.
    for free in [999 + spare, 1000, 0] {
        assert_eq!(failure::classify(&room_for(1000, free).unwrap_err()), Some(Cause::NoSpace(Some((1000 + spare, free)))));
    }
}

/// The game being moved is on record where it comes from, so the
/// folder it goes to is nobody's as far as the records say: a task
/// that would install another game there, or in a folder inside it,
/// is told no for as long as the copy is under way.
#[cfg(windows)]
#[test]
fn no_task_puts_a_game_into_a_folder_a_move_is_copying_into() {
    let dir = Folder::new("move-install");
    let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
    std::fs::create_dir_all(&to).unwrap();
    assert!(not_moved_into(&to, TaskKind::Install).is_ok() && not_moved_into(&to.join("Other").join("China"), TaskKind::Install).is_ok());
    // The copy is under way: its mark is there and held.
    let mark = Mark::begin(&game, &to, &[], &[(PathBuf::from("a.bin"), 1)]).unwrap();
    assert_eq!(move_under_way_around(&to), Some(to.as_path()));
    let inside = to.join("Other").join("China");
    assert_eq!(move_under_way_around(&inside), Some(to.as_path()), "nor in a folder inside it, there or yet to be made");
    assert_eq!(move_under_way_around(&dir.0.join("Elsewhere")), None);
    // A game that is on record there waits for the move to be done. An
    // install has no folder any more: it is not to be tried again in
    // this one, which is the moved game's once the move has arrived.
    for kind in [TaskKind::Update, TaskKind::Repair, TaskKind::Preload] {
        let refused = not_moved_into(&inside, kind).unwrap_err();
        assert_eq!(failure::classify(&refused), Some(Cause::Busy), "{:?}", kind);
        assert!(refused.to_string().starts_with("a game is being moved into"), "{}", refused);
    }
    for folder in [&to, &inside] {
        let refused = not_moved_into(folder, TaskKind::Install).unwrap_err();
        assert_eq!(failure::classify(&refused), Some(Cause::Taken));
        assert!(refused.to_string().starts_with("a game is being moved into"), "{}", refused);
    }
    // Asking took nothing from the move: its mark is where it was.
    assert!(left_by_a_move(&to) && being_moved_into(&to));
    // Cut short, the mark stays and nobody holds it: such a folder is
    // taken over by an install, as before.
    drop(mark);
    assert!(left_by_a_move(&to) && not_moved_into(&to, TaskKind::Install).is_ok() && not_moved_into(&inside, TaskKind::Install).is_ok());
}

/// A copy that is stopped and cannot be taken away whole (a file of
/// it is held by another program; or the launcher is closed before it
/// is done) keeps its mark for as long as anything of it is there: the
/// next move clears the rest, once it can.
#[cfg(windows)]
#[test]
fn a_copy_that_cannot_be_taken_away_whole_stays_marked_for_the_next_move() {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    const SHARE_WRITE: u32 = 2;
    let dir = Folder::new("move-stuck");
    let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
    let data = bytes(11, 3000);
    std::fs::create_dir_all(game.join("Data")).unwrap();
    std::fs::write(game.join("a.bin"), &data).unwrap();
    std::fs::write(game.join("Data").join("b.bin"), &data).unwrap();
    // Held, so that the folder is copied rather than renamed.
    let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(game.join("a.bin")).unwrap();

    // Paused at its first file, which another program then opens, as
    // a virus scanner does with a file that was just written.
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    task.set_paused(true);
    let stuck = std::thread::scope(|scope| {
        let copying = scope.spawn(|| run_move(&task, &game, &to, &to, None, &|| panic!("nothing was moved")));
        let begun = || ["a.bin", "Data/b.bin"].into_iter().map(|rel| to.join(rel)).find(|path| path.is_file());
        wait_for("the copy to begin", || begun().is_some() || task.phase().is_final());
        let stuck = begun().expect("the copy began");
        let scanner = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ | SHARE_WRITE).open(&stuck).unwrap();
        task.cancel();
        assert!(!copying.join().unwrap());
        (stuck, scanner)
    });
    assert_eq!(task.phase(), Phase::Cancelled);
    assert!(stuck.0.is_file(), "the file that is held is still there");
    assert!(left_by_a_move(&to) && !being_moved_into(&to), "marked, and held by no move");
    assert_eq!(std::fs::read(game.join("a.bin")).unwrap(), data);

    // The next move finds the file still held: the mark stays.
    let again = GameTask::new(TaskKind::Move, String::new(), String::new());
    assert!(!run_move(&again, &game, &to, &to, None, &|| panic!("nothing was moved")));
    assert_eq!(*again.cause.lock(), Some(Cause::InUse), "{:?}", again.error.lock());
    assert!(stuck.0.is_file() && left_by_a_move(&to));

    // Let go of, it is cleared with the rest, and the game is moved.
    drop(stuck);
    drop(held);
    let at_last = GameTask::new(TaskKind::Move, String::new(), String::new());
    assert!(run_move(&at_last, &game, &to, &to, None, &|| {}), "{:?}", at_last.error.lock());
    assert_eq!(std::fs::read(to.join("a.bin")).unwrap(), data);
    assert_eq!(std::fs::read(to.join("Data").join("b.bin")).unwrap(), data);
    assert!(!left_by_a_move(&to) && !game.exists());
}

#[test]
fn a_game_is_not_moved_into_a_folder_that_holds_other_things() {
    let dir = Folder::new("move-taken");
    let (game, to) = (dir.0.join("Game"), dir.0.join("Theirs"));
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("a.bin"), b"data").unwrap();
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(to.join("thesis.docx"), b"years of work").unwrap();
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    assert!(!run_move(&task, &game, &to, &to, None, &|| panic!("nothing was moved")));
    assert!(task.error.lock().as_deref().is_some_and(|e| e.ends_with("already exists and is not empty")));
    assert_eq!(std::fs::read(to.join("thesis.docx")).unwrap(), b"years of work");
    assert_eq!(std::fs::read(game.join("a.bin")).unwrap(), b"data");
}

/// With a file of the game held open, as by a program that looks at
/// it: the folder cannot be renamed, so the game is copied as it is to
/// another drive, and the file that is held cannot be deleted after.
#[cfg(windows)]
#[test]
fn a_file_of_the_original_that_will_not_go_is_left_and_said_to_be() {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    let dir = Folder::new("move-held");
    let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
    let data = bytes(7, 3000);
    let record = Path::new(META_DIR).join("state.json");
    for rel in ["a.bin", "Data/b.bin", "Data/Deep/c.bin"] {
        std::fs::create_dir_all(game.join(rel).parent().unwrap()).unwrap();
        std::fs::write(game.join(rel), &data).unwrap();
    }
    std::fs::create_dir_all(game.join("Empty")).unwrap();
    state("1.0", None).save(&game).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(game.join("Data").join("b.bin")).unwrap();

    let told = std::cell::Cell::new(false);
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    let moved = run_move(&task, &game, &to, &to, None, &|| {
        // Whole, and no longer marked as a move under way, by the time
        // it is put on record as where the game is.
        assert!(!left_by_a_move(&to) && to.join(&record).is_file() && to.join("Empty").is_dir());
        assert!(game.join("a.bin").is_file(), "the original goes after");
        told.set(true);
    });
    assert!(moved && told.get(), "{:?}", task.error.lock());
    assert!(task.progress.total_bytes.load(Ordering::Relaxed) >= 9000, "it was copied, not renamed");
    for rel in ["a.bin", "Data/b.bin", "Data/Deep/c.bin"] {
        assert_eq!(std::fs::read(to.join(rel)).unwrap(), data, "{}", rel);
    }
    // One file costs one file: the rest of the original is gone.
    assert_eq!(task.left_behind.lock().as_deref(), Some(game.as_path()));
    assert!(game.join("Data").join("b.bin").is_file());
    let left = Leftover::of(&game);
    assert_eq!((left.files, left.bytes), (1, 3000));
    assert!(!game.join("Data").join("Deep").exists() && !game.join("Empty").exists() && !game.join(META_DIR).exists());
    drop(held);
}

/// Stopped in the middle, the copy is taken away again, mark and all.
#[cfg(windows)]
#[test]
fn a_copy_that_is_stopped_leaves_nothing_where_it_was_going() {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    let dir = Folder::new("move-stopped");
    let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("a.bin"), b"data").unwrap();
    // Held, so that the folder is copied rather than renamed.
    let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(game.join("a.bin")).unwrap();
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    task.cancel();
    assert!(!run_move(&task, &game, &to, &to, None, &|| panic!("nothing was moved")));
    assert_eq!(task.phase(), Phase::Cancelled);
    assert!(!to.exists());
    assert_eq!(std::fs::read(game.join("a.bin")).unwrap(), b"data");
    drop(held);
}

/// A copy is known as a game only once all of it is there.
#[test]
fn the_record_of_a_game_is_the_last_thing_a_move_copies() {
    let record = Path::new(META_DIR).join("state.json");
    let mut files: Vec<(PathBuf, u64)> = vec![(record.clone(), 300), (PathBuf::from("a.bin"), 1), (Path::new(META_DIR).join("lock"), 0), (PathBuf::from("state.json"), 2)];
    record_last(&mut files);
    assert_eq!(files.last().map(|f| f.0.clone()), Some(record));
    assert_eq!(files.len(), 4);
}

/// A copy that was cut short, located since and taken for the game, is
/// the game's folder like any other. Where the game goes from there, or
/// what an uninstall leaves of it, is not known as something a move
/// left behind, to be cleared away for the next that comes.
#[test]
fn the_mark_of_an_unfinished_move_does_not_stay_with_a_game() {
    let dir = Folder::new("move-mark");
    let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("a.bin"), b"data").unwrap();
    std::fs::write(game.join(MOVING), b"D:\\Somewhere").unwrap();
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    assert!(run_move(&task, &game, &to, &to, None, &|| {}), "{:?}", task.error.lock());
    assert!(to.join("a.bin").is_file() && !left_by_a_move(&to));

    let dir = installed("uninstall-mark");
    dir.write("screenshots/mine.png", b"kept");
    dir.write(MOVING, b"D:\\Somewhere");
    assert_eq!(uninstall(&dir.0).unwrap(), Leftover { files: 1, bytes: 4 });
    assert!(dir.0.join("screenshots/mine.png").exists() && !left_by_a_move(&dir.0));
}

#[test]
fn a_file_renamed_in_case_only_is_not_deleted() {
    let dir = Folder::new("case");
    let data = bytes(3, 1500);
    let old = manifest(&[("Data/Foo.pck", &data), ("Data/Gone.pck", &data)]);
    let new = manifest(&[("data\\foo.pck", &data)]);
    dir.write("Data/Foo.pck", &data);
    dir.write("Data/Gone.pck", &data);
    let (_, old_files) = keys_of(&old);
    let plan = plan_for(&dir.0, &new, &HashSet::new(), &old_files, ScanMode::Verify);
    assert_eq!(plan.obsolete, vec![dir.0.join("Data").join("Gone.pck")]);
    assert!(plan.chunks.is_empty(), "the file is there under its other spelling");
}

fn save_manifests(dir: &Path, m: &LoadedManifest) {
    std::fs::create_dir_all(dir).unwrap();
    let packed = zstd::stream::encode_all(&m.raw[..], 3).unwrap();
    std::fs::write(dir.join(manifest_file(&m.field)), packed).unwrap();
}

/// What the end of a task does with no manifest left in memory.
#[cfg(windows)]
#[test]
fn the_manifests_beside_a_download_become_the_installed_ones() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = Folder::new("adopt");
    let installed = GameFolder(&dir.0).manifests();
    let raw_of = |field: &str| prost::Message::encode_to_vec(&load_saved_manifest(&dir.0, field).unwrap());
    let (game, voices) = (manifest(&[("game.exe", &bytes(1, 2500))]), manifest(&[("voices.pck", &bytes(2, 1500))]));
    let pending = |all: &[(&str, &LoadedManifest)]| write_pending(&dir.0, all.iter().map(|(field, m)| (*field, m.raw.as_slice()))).unwrap();
    let fields = |all: &[&str]| all.iter().map(|f| f.to_string()).collect::<Vec<_>>();

    // A first install: the folder that waited takes the place.
    pending(&[("game", &game), ("ko-kr", &voices)]);
    adopt_pending(&dir.0, &fields(&["game", "ko-kr"])).unwrap();
    assert!(!GameFolder(&dir.0).pending().exists());
    assert_eq!(raw_of("game"), game.raw);
    assert_eq!(raw_of("ko-kr"), voices.raw);

    // An update, with another voice pack, while something (a virus
    // scanner, a backup) has a manifest of the installed version open:
    // that folder cannot be removed, and the new ones are copied into it.
    let (game2, voices2) = (manifest(&[("game.exe", &bytes(3, 3500))]), manifest(&[("voices.pck", &bytes(4, 500))]));
    pending(&[("game", &game2), ("zh-cn", &voices2)]);
    let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(installed.join(manifest_file("ko-kr"))).unwrap();
    adopt_pending(&dir.0, &fields(&["game", "zh-cn"])).unwrap();
    drop(held);
    assert_eq!(raw_of("game"), game2.raw);
    assert_eq!(raw_of("zh-cn"), voices2.raw);
    assert!(installed.join(manifest_file("ko-kr")).exists(), "the folder was indeed in the way");

    // Without the copies beside the download there is nothing to go by.
    std::fs::remove_dir_all(GameFolder(&dir.0).pending()).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(installed.join(manifest_file("ko-kr"))).unwrap();
    let err = format!("{:#}", adopt_pending(&dir.0, &fields(&["game"])).unwrap_err());
    drop(held);
    assert!(err.contains("manifests-pending"), "{}", err);
}

#[test]
fn uninstalling_an_unfinished_install_removes_its_files() {
    let dir = Folder::new("uninstall");
    let data = bytes(4, 2500);
    let m = manifest(&[("game.exe", &data), ("data/a.bin", &data)]);
    dir.write("game.exe", &data);
    dir.write("data/a.bin", &vec![0u8; 2500]);
    dir.write("screenshots/mine.png", b"kept");
    // Cancelled half way: no installed version, manifests still waiting.
    save_manifests(&GameFolder(&dir.0).pending(), &m);
    state("", Some("1.0")).save(&dir.0).unwrap();

    let left = uninstall(&dir.0).unwrap();
    assert!(!dir.0.join("game.exe").exists());
    assert!(!dir.0.join("data").exists());
    assert!(!dir.0.join(META_DIR).exists());
    assert!(dir.0.join("screenshots/mine.png").exists(), "what the launcher did not install stays");
    // And is said to have stayed, with its size.
    assert_eq!(left, Leftover { files: 1, bytes: 4 });
}

/// A game of two files, `game.exe` and `data/a.bin`, installed as version 1.0.
fn installed(name: &str) -> Folder {
    let dir = Folder::new(name);
    let data = bytes(5, 1500);
    let m = manifest(&[("game.exe", &data), ("data/a.bin", &data)]);
    dir.write("game.exe", &data);
    dir.write("data/a.bin", &data);
    save_manifests(&GameFolder(&dir.0).manifests(), &m);
    state("1.0", None).save(&dir.0).unwrap();
    dir
}

/// Whether the game `installed` made is all there, and on record as installed.
fn untouched(dir: &Folder) -> bool {
    let on_record = InstallState::load(&dir.0).is_some_and(|s| s.tag == "1.0" && !s.removing);
    on_record && dir.0.join("game.exe").is_file() && dir.0.join("data/a.bin").is_file()
}

#[cfg(windows)]
#[test]
fn an_uninstall_that_cannot_finish_is_on_record_as_begun() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = installed("uninstall-busy");

    // As a running game holds its own files.
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.0.join("game.exe")).unwrap();
    let err = uninstall(&dir.0).unwrap_err();
    assert!(err.to_string().contains("1 of 2 files"), "{}", err);
    // Why the file would not go is why the uninstall did not: what the user is told.
    assert_eq!(failure::classify(&err), Some(Cause::InUse));
    assert!(dir.0.join("game.exe").exists() && !dir.0.join("data").exists());
    // No longer a game that is installed, nor an install to go on
    // with: an uninstall to finish, by the lists that are still there.
    let left = InstallState::load(&dir.0).expect("still on record, to be tried again");
    assert!(left.removing && left.tag.is_empty() && left.in_progress.is_none() && left.needs_verify);
    assert_eq!(left.fields, ["game"]);
    // Built on instead, the files are read first: none is taken for whole.
    let mode = trust(TaskKind::Install, &left, "1.0", true, false, false, false).mode;
    assert!(mode == ScanMode::Verify);
    // Nor is it finished while the file is held; it stays what it was.
    assert_eq!(failure::classify(&uninstall(&dir.0).unwrap_err()), Some(Cause::InUse));
    assert!(InstallState::load(&dir.0).is_some_and(|s| s.removing));

    drop(held);
    assert_eq!(uninstall(&dir.0).unwrap(), Leftover::default());
    assert!(!dir.0.exists(), "nothing is left, the folder included");
}

/// The record is the first thing an uninstall writes: where it cannot
/// be written, the game stays whole.
#[cfg(windows)]
#[test]
fn nothing_is_deleted_when_the_record_cannot_be_written() {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ: u32 = 1;
    let dir = installed("uninstall-record");
    let record = GameFolder(&dir.0).state();
    // Read by another program that lets nobody replace it meanwhile.
    let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(&record).unwrap();
    let err = uninstall(&dir.0).unwrap_err();
    assert!(err.to_string().starts_with("cannot write the launcher's record"), "{:#}", err);
    assert!(failure::classify(&err).is_some(), "{:#}", err);
    drop(held);
    assert!(untouched(&dir));

    // Nor when it cannot even be read: that is not a folder without one.
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&record).unwrap();
    let err = uninstall(&dir.0).unwrap_err();
    assert!(err.to_string().starts_with("cannot read the launcher's record"), "{:#}", err);
    assert_eq!(failure::classify(&err), Some(Cause::InUse));
    drop(held);
    assert!(untouched(&dir));
    uninstall(&dir.0).unwrap();
    assert!(!dir.0.exists());
}

/// The lists say which files are the launcher's to delete. Without
/// one, the game would be called uninstalled with all of it still there.
#[cfg(windows)]
#[test]
fn nothing_is_deleted_by_a_list_that_cannot_be_read() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Duration;
    let dir = installed("uninstall-lists");
    let list = GameFolder(&dir.0).manifest("game");
    let whole = std::fs::read(&list).unwrap();

    // Gone.
    std::fs::remove_file(&list).unwrap();
    let err = uninstall(&dir.0).unwrap_err();
    assert_eq!(failure::classify(&err), Some(Cause::NoList), "{:#}", err);
    assert!(untouched(&dir));
    // Damaged: cut off, and not a manifest at all.
    for damaged in [&whole[..whole.len() / 2], b"not a list".as_slice()] {
        std::fs::write(&list, damaged).unwrap();
        assert_eq!(failure::classify(&uninstall(&dir.0).unwrap_err()), Some(Cause::NoList));
        assert!(untouched(&dir));
    }
    std::fs::write(&list, &whole).unwrap();

    // One that waits beside an unfinished update counts as much.
    std::fs::create_dir_all(GameFolder(&dir.0).pending()).unwrap();
    std::fs::write(GameFolder(&dir.0).pending().join(manifest_file("game")), b"not a list").unwrap();
    assert_eq!(failure::classify(&uninstall(&dir.0).unwrap_err()), Some(Cause::NoList));
    assert!(untouched(&dir));
    std::fs::remove_dir_all(GameFolder(&dir.0).pending()).unwrap();

    // Held by another program for longer than is waited: that program
    // is what is in the way, and what the user is told about.
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&list).unwrap();
    let err = uninstall(&dir.0).unwrap_err();
    assert_eq!(failure::classify(&err), Some(Cause::InUse), "{:#}", err);
    assert!(untouched(&dir));
    // Held for a moment, as by a virus scanner or a backup: waited for.
    let letting_go = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        drop(held);
    });
    assert_eq!(uninstall(&dir.0).unwrap(), Leftover::default());
    letting_go.join().unwrap();
    assert!(!dir.0.exists());
}

/// An uninstall that was cut short as it removed its own records, the
/// files being gone already, is finished by the next: a list that is
/// missing then is no reason to refuse.
#[test]
fn an_uninstall_cut_short_at_its_very_end_is_finished() {
    let dir = Folder::new("uninstall-end");
    dir.write("screenshots/mine.png", b"kept");
    dir.write(&format!("{}/staging/2.0/chunk", META_DIR), b"left");
    let begun = InstallState { fields: vec!["game".into(), "zh-cn".into()], needs_verify: true, removing: true, ..Default::default() };
    begun.save(&dir.0).unwrap();
    assert_eq!(uninstall(&dir.0).unwrap(), Leftover { files: 1, bytes: 4 });
    assert!(!dir.0.join(META_DIR).exists());
    // A folder with no record is not the launcher's to uninstall.
    assert!(uninstall(&dir.0).unwrap_err().to_string().contains("was not installed by this launcher"));
    assert!(dir.0.join("screenshots/mine.png").exists());
}

#[test]
fn a_record_from_before_uninstalls_were_put_on_record_reads_as_ever() {
    let old: InstallState = serde_json::from_str(r#"{"tag":"4.8.0","fields":["game","zh-cn"],"in_progress":null,"preload_tag":null,"needs_verify":false}"#).unwrap();
    assert!(!old.removing && old.tag == "4.8.0");
}

#[cfg(windows)]
#[test]
fn a_record_another_program_holds_is_waited_for_only_where_waiting_is_allowed() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::{Duration, Instant};
    const SHARING_VIOLATION: i32 = 32;
    let dir = Folder::new("held-record");
    state("1.0", None).save(&dir.0).unwrap();
    let record = GameFolder(&dir.0).state();
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&record).unwrap();

    // On the interface's own thread: an error at once, not "no record".
    let began = Instant::now();
    assert_eq!(InstallState::read_once(&dir.0).unwrap_err().raw_os_error(), Some(SHARING_VIOLATION));
    assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
    // Behind it: read once the record is let go.
    let letting_go = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        drop(held);
    });
    let began = Instant::now();
    let read = InstallState::read(&dir.0).unwrap().expect("the record");
    assert_eq!(read.tag, "1.0");
    assert!(began.elapsed() >= Duration::from_millis(100), "it had to wait");
    letting_go.join().unwrap();

    // Either way: the record as it is, none where it does not read as
    // one, none where there is none.
    assert_eq!(InstallState::read_once(&dir.0).unwrap().map(|s| s.tag).as_deref(), Some("1.0"));
    std::fs::write(&record, b"{").unwrap();
    assert!(InstallState::read_once(&dir.0).unwrap().is_none() && InstallState::read(&dir.0).unwrap().is_none());
    std::fs::remove_file(&record).unwrap();
    assert!(InstallState::read_once(&dir.0).unwrap().is_none() && InstallState::read(&dir.0).unwrap().is_none());
}

/// What Cancel says of a pre-download is that what is there is kept: a
/// repair, or another voice pack, is not what deletes it.
#[test]
fn what_was_fetched_ahead_is_kept_for_as_long_as_it_can_be_installed_from() {
    let left = |installed: &str, preloaded: Option<&str>, offered: Option<&str>| -> Vec<String> {
        let dir = Folder::new("staging");
        for tag in ["5.0.0", "5.1.0", "5.2.0", "5.10.0"] {
            dir.write(&format!("{}/staging/{}/chunk", META_DIR, tag), b"fetched");
        }
        clear_staging(&dir.0, installed, preloaded, offered);
        let staging = dir.0.join(META_DIR).join("staging");
        let mut left: Vec<String> = std::fs::read_dir(&staging).into_iter().flatten().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        assert_eq!(left.is_empty(), !staging.exists(), "the folder of them goes with the last");
        left.sort();
        left
    };
    // Stopped half way, with the game repaired at the version it is at.
    assert_eq!(left("5.1.0", None, Some("5.2.0")), ["5.2.0"]);
    // Whole, though the servers offer another by now, a part of which is there.
    assert_eq!(left("5.1.0", Some("5.2.0"), Some("5.10.0")), ["5.10.0", "5.2.0"]);
    // Nothing known to be offered: what is of a later version stays.
    assert_eq!(left("5.1.0", None, None), ["5.10.0", "5.2.0"]);
    // Installed, or passed over: of no use, whole or not.
    assert_eq!(left("5.2.0", Some("5.2.0"), None), ["5.10.0"]);
    assert_eq!(left("5.2.0", Some("5.1.0"), Some("5.10.0")), ["5.10.0"]);
    assert!(left("5.10.0", Some("5.2.0"), None).is_empty());
}

/// The real thing: what is in the folder before and after, and a program
/// that has the file open.
#[cfg(windows)]
#[test]
fn a_config_ini_that_cannot_be_put_right_fails_only_the_games_that_sign_in_by_it() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = Folder::new("config-ini");
    let path = dir.0.join("config.ini");
    let settle = |source, converted| settle_config_ini(&dir.0, "2.0", source, "hyg_cn", converted);
    let says = || std::fs::read(&path).unwrap();
    // None there: written as the official launcher does.
    settle(Source::China, false).unwrap();
    assert_eq!(says(), config_ini(None, "2.0", Source::China, "hyg_cn").as_bytes());

    // Text in another encoding keeps every byte that is not the launcher's.
    let theirs = b"[General]\r\nchannel=1\r\ngame_version=1.0\r\nname=\xb2\xe2\xca\xd4\r\n";
    std::fs::write(&path, theirs).unwrap();
    settle(Source::China, false).unwrap();
    assert_eq!(says(), b"[General]\r\nchannel=1\r\ngame_version=2.0\r\nname=\xb2\xe2\xca\xd4\r\n");

    // Held by a program that lets nobody read it: not taken for none.
    std::fs::write(&path, theirs).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    settle(Source::China, false).unwrap();
    for (source, converted) in [(Source::BiliGenshin, false), (Source::China, true)] {
        let err = settle(source, converted).unwrap_err();
        assert_eq!(failure::classify(&err), Some(Cause::InUse), "{:#}", err);
        assert!(format!("{:#}", err).contains("cannot read "), "{:#}", err);
    }
    drop(held);
    assert_eq!(says(), theirs);

    // Not to be written: said as well, and nothing is left beside it. One
    // that says it all already is no failure for that.
    let read_only = |on: bool| {
        let mut p = std::fs::metadata(&path).unwrap().permissions();
        p.set_readonly(on);
        std::fs::set_permissions(&path, p).unwrap();
    };
    read_only(true);
    settle(Source::China, false).unwrap();
    let refused = settle(Source::China, true);
    read_only(false);
    assert!(format!("{:#}", refused.unwrap_err()).contains("cannot write "));
    assert!(says() == theirs && !dir.0.join("config.ini.tmp").exists());
    settle(Source::China, true).unwrap();
    read_only(true);
    let again = settle(Source::China, true);
    read_only(false);
    again.unwrap();

    // No text at all: written anew, and what was there is kept.
    let wide: Vec<u8> = "[General]\r\nchannel=1".encode_utf16().flat_map(u16::to_le_bytes).collect();
    std::fs::write(&path, &wide).unwrap();
    settle(Source::China, true).unwrap_err();
    std::fs::create_dir_all(dir.0.join(META_DIR)).unwrap();
    settle(Source::China, true).unwrap();
    assert_eq!(says(), config_ini(None, "2.0", Source::China, "hyg_cn").as_bytes());
    assert_eq!(std::fs::read(dir.0.join(META_DIR).join("config.ini.old")).unwrap(), wide);
}

/// A file that names the right server and may not be written fails nothing: only
/// the version is out of date in it. And an empty one is as good as none.
#[cfg(windows)]
#[test]
fn a_config_ini_that_names_the_right_server_may_be_read_only() {
    let dir = Folder::new("config-ini-right");
    let path = dir.0.join("config.ini");
    let read_only_with = |text: &str| -> Result<()> {
        let set = |on: bool| {
            let mut p = std::fs::metadata(&path).unwrap().permissions();
            p.set_readonly(on);
            std::fs::set_permissions(&path, p).unwrap();
        };
        std::fs::write(&path, text).unwrap();
        set(true);
        let settled = settle_config_ini(&dir.0, "2.0", Source::BiliGenshin, "hk4e_cn", false);
        set(false);
        assert!(std::fs::read(&path).unwrap() == text.as_bytes() && !dir.0.join("config.ini.tmp").exists());
        settled
    };
    read_only_with(&config_ini(None, "1.0", Source::BiliGenshin, "hk4e_cn")).unwrap();
    read_only_with("[General]\nchannel = 14\ncps = bilibili\nsub_channel = 0\n").unwrap();
    // One that names another server, or none, is what the task fails over.
    read_only_with(&config_ini(None, "1.0", Source::China, "hk4e_cn")).unwrap_err();
    read_only_with("[General]\r\ngame_version=1.0\r\n").unwrap_err();

    for source in [Source::China, Source::BiliGenshin] {
        std::fs::write(&path, "\r\n").unwrap();
        settle_config_ini(&dir.0, "2.0", source, "hk4e_cn", false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), config_ini(None, "2.0", source, "hk4e_cn").as_bytes());
    }
}

/// A server that takes the question and never answers: minutes go by
/// before that is given up on, and Cancel is not to wait for it.
#[test]
fn a_task_is_cancelled_while_a_server_is_waited_for() {
    use std::time::{Duration, Instant};
    let rt = tokio::runtime::Runtime::new().unwrap();
    let task = GameTask::new(TaskKind::Update, "x".into(), "2.0".into());
    let pressed = {
        let task = task.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            task.cancel();
        })
    };
    let answer = rt.block_on(async { tokio::time::timeout(Duration::from_secs(20), unless_stopped(&task.control.cancel, std::future::pending::<Result<()>>())).await });
    assert!(answer.expect("it went on waiting").unwrap().is_none());
    pressed.join().unwrap();
    // One that was not cancelled has its answer, or the error.
    let still = GameTask::new(TaskKind::Update, "x".into(), "2.0".into());
    assert_eq!(rt.block_on(unless_stopped(&still.control.cancel, async { Ok(7) })).unwrap(), Some(7));
    assert!(rt.block_on(unless_stopped(&still.control.cancel, async { Err::<(), _>(anyhow!("no")) })).is_err());

    // The whole task: stopped by then, it asks nobody and makes nothing.
    let dir = Folder::new("cancelled");
    let began = Instant::now();
    rt.block_on(run(task.clone(), params(&dir.0, "2.0")));
    assert_eq!(task.phase(), Phase::Cancelled);
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    assert!(!dir.0.join(META_DIR).exists());
}

/// What a task that brings the game in `dir` to `tag` is given.
fn params(dir: &Path, tag: &str) -> TaskParams {
    TaskParams {
        api: Api::new().unwrap(),
        source: Source::China,
        game_id: "x".into(),
        biz: "hyg_cn".into(),
        branch: Branch { tag: tag.into(), ..Default::default() },
        game_dir: dir.to_path_buf(),
        grant_dir: dir.to_path_buf(),
        exe_name: "game.exe".into(),
        audio_langs: Vec::new(),
        langs_chosen: false,
        langs_settled: None,
        tuning: Arc::new(Tuning::new(4, false, 0)),
        mem_budget: 64 << 20,
        donors: Vec::new(),
        others: Vec::new(),
        offered: None,
        distrust: false,
        doubt: Arc::new(|_| {}),
    }
}

/// Runs a task of `kind` on the game in `dir` towards `tag` as if the
/// servers had answered with `manifests`, `with` having seen to the rest of
/// what it is given. Everything it needs is on the disk already: nothing
/// is asked of any server.
fn carried_out(dir: &Path, kind: TaskKind, tag: &str, manifests: &[LoadedManifest], with: impl FnOnce(&mut TaskParams)) -> Result<Outcome> {
    let copy = |m: &LoadedManifest| LoadedManifest { field: m.field.clone(), source: m.source.clone(), proto: m.proto.clone(), raw: m.raw.clone() };
    let task = GameTask::new(kind, "x".into(), tag.into());
    let mut p = params(dir, tag);
    with(&mut p);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let ended = rt.block_on(carry_out(&task, p, Vec::new(), manifests.iter().map(copy).collect()));
    assert!(ended.is_err() || task.phase() == Phase::Finalizing);
    ended
}

/// What is in the folder `dir`, by name and what it holds.
fn all_in(dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let (_, files) = list_files(dir).unwrap();
    files.into_iter().map(|(rel, _)| (rel.to_string_lossy().replace('\\', "/"), std::fs::read(dir.join(&rel)).unwrap())).collect()
}

/// A task from the lists it is given to its end: an install that finds
/// everything with another server's, a repair beside a pre-download that
/// was stopped, and an update that has nothing new to fetch.
#[test]
fn a_task_ends_with_the_version_installed_and_nothing_left_of_the_way_there() {
    let donor = installed("carry-donor");
    let dir = Folder::new("carry");
    let data = bytes(5, 1500);
    let old = manifest(&[("game.exe", &data), ("data/a.bin", &data)]);
    // Installed from the folder of the other server.
    let done = carried_out(&dir.0, TaskKind::Install, "1.0", std::slice::from_ref(&old), |p| p.donors = vec![donor.0.clone()]).unwrap();
    assert!(done == Outcome::Completed);
    let state = InstallState::load(&dir.0).unwrap();
    assert_eq!((state.tag.as_str(), state.fields.as_slice(), state.server.as_deref()), ("1.0", ["game".to_string()].as_slice(), Some("x")));
    assert!(state.in_progress.is_none() && !state.journal_complete && !state.needs_verify);
    let there = all_in(&dir.0);
    let names: Vec<&str> = there.keys().map(String::as_str).filter(|n| !n.ends_with("/lock")).collect();
    assert_eq!(names, [".hoyomi/manifests/game.pb.zst", ".hoyomi/state.json", "config.ini", "data/a.bin", "game.exe"]);
    assert!(there["game.exe"] == data && there["data/a.bin"] == data);

    // Half of the next version fetched ahead, and a leftover of an earlier one.
    dir.write(".hoyomi/staging/2.0/chunk", b"fetched");
    dir.write(".hoyomi/staging/0.9/chunk", b"old");
    let ahead = dir.0.join(".hoyomi/staging/2.0/chunk");
    assert!(carried_out(&dir.0, TaskKind::Repair, "1.0", std::slice::from_ref(&old), |p| p.offered = Some("2.0".into())).unwrap() == Outcome::Completed);
    assert!(ahead.is_file() && !dir.0.join(".hoyomi/staging/0.9").exists());

    // The next version drops a file. What was fetched for it goes with it.
    let new = manifest(&[("game.exe", &data)]);
    assert!(carried_out(&dir.0, TaskKind::Update, "2.0", std::slice::from_ref(&new), |_| {}).unwrap() == Outcome::Completed);
    let there = all_in(&dir.0);
    let names: Vec<&str> = there.keys().map(String::as_str).filter(|n| !n.ends_with("/lock")).collect();
    assert_eq!(names, [".hoyomi/manifests/game.pb.zst", ".hoyomi/state.json", "config.ini", "game.exe"]);
    assert!(String::from_utf8_lossy(&there["config.ini"]).contains("game_version=2.0\r\n"));
}

/// The game of another server that is made this one's, and whose
/// `config.ini` cannot be: it would sign in where the other one did. It
/// stays a conversion to go on with, and is finished by trying again.
#[cfg(windows)]
#[test]
fn a_converted_game_counts_as_installed_only_once_it_is_told_whose_it_is() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = installed("carry-convert");
    name_server(&dir.0, "y").unwrap();
    let theirs = config_ini(None, "1.0", Source::Global, "hyg_global");
    dir.write("config.ini", theirs.as_bytes());
    let data = bytes(5, 1500);
    let ours = manifest(&[("game.exe", &data), ("ours/a.bin", &data)]);

    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.0.join("config.ini")).unwrap();
    let failed = carried_out(&dir.0, TaskKind::Update, "1.0", std::slice::from_ref(&ours), |_| {}).unwrap_err();
    drop(held);
    assert_eq!(failure::classify(&failed), Some(Cause::InUse), "{:#}", failed);
    let state = InstallState::load(&dir.0).unwrap();
    assert_eq!((state.server.as_deref(), state.in_progress.as_deref()), (Some("y"), Some("1.0")));

    assert!(carried_out(&dir.0, TaskKind::Update, "1.0", std::slice::from_ref(&ours), |_| {}).unwrap() == Outcome::Completed);
    let state = InstallState::load(&dir.0).unwrap();
    assert_eq!((state.server.as_deref(), state.in_progress.as_deref()), (Some("x"), None));
    let there = all_in(&dir.0);
    let names: Vec<&str> = there.keys().map(String::as_str).filter(|n| !n.ends_with("/lock")).collect();
    assert_eq!(names, [".hoyomi/manifests/game.pb.zst", ".hoyomi/state.json", "config.ini", "game.exe", "ours/a.bin"]);
    assert_eq!(there["config.ini"], config_ini(None, "1.0", Source::China, "hyg_cn").as_bytes());
}
