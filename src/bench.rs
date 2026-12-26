//! Headless download benchmark: `hoyomi bench <biz> [options]`.
//!
//! Downloads real game data for a fixed time and reports how fast and how
//! steady the transfer was. Used to tune and verify the engine.

use crate::api::{Api, Source};
use crate::sophon::engine::{self, Control, EngineConfig, Progress, Tuning};
use crate::sophon::plan::{self, PlanInput, ScanMode, ScanProgress};
use crate::task;
use crate::util::{fmt_bytes, fmt_speed};
use anyhow::{anyhow, bail, Result};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `hoyomi servers [--lang en-us]`: every game with the servers it can be
/// played on, as the launchers of miHoYo's name them right now.
pub fn servers(args: &[String]) -> Result<()> {
    let lang = match args {
        [flag, code] if flag == "--lang" => crate::settings::Lang::ALL.into_iter().find(|l| l.code() == code).ok_or_else(|| anyhow!("no such language: {}", code))?,
        [] => crate::settings::Lang::En,
        _ => bail!("{}", crate::cli::usage("servers")),
    };
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let catalog = rt.block_on(crate::app::catalog_now(&Api::new()?, lang));
    for game in &catalog.games {
        println!("{}", game.key);
        for s in &game.servers {
            let version = s.branch.as_ref().and_then(|b| b.main.as_ref()).map_or("-", |b| b.tag.as_str());
            let exe = s.config.as_ref().map_or("-", |c| c.exe_file_name.as_str());
            println!(
                "  {:<10} {:<11} {:<13} {:<8} {:<20} {:<30} {} | {} | news of {} | picture {}",
                s.game.id,
                s.source.key(),
                s.game.biz,
                version,
                exe,
                s.folder().display().to_string(),
                s.game.display.name,
                if s.server.is_empty() { "-" } else { &s.server },
                s.news.1,
                if s.background.is_empty() { "none" } else { "yes" },
            );
        }
    }
    Ok(())
}

/// Headless install / update / repair: `hoyomi install|repair <biz> --dir <folder>`.
pub fn run_task(args: &[String], kind: task::TaskKind) -> Result<()> {
    let mut biz = String::new();
    let mut region: Option<String> = None;
    let mut server: Option<String> = None;
    let mut dir: Option<PathBuf> = None;
    let mut langs: Vec<String> = Vec::new();
    let mut conns = 64usize;
    let mut use_pre = false;
    let mut reuse: Vec<PathBuf> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--region" => region = it.next().cloned(),
            // One of the servers a launcher has of a game, by the id the
            // game has there.
            "--server" => server = it.next().cloned(),
            "--dir" => dir = it.next().map(PathBuf::from),
            "--lang" => langs.extend(it.next().cloned()),
            "--conns" => conns = it.next().and_then(|s| s.parse().ok()).unwrap_or(64),
            // Target the pre-download version instead of the live one.
            "--pre" => use_pre = true,
            // The folder of another server of the game, installed by this
            // launcher: what it shares with this one is copied from it.
            "--reuse" => reuse.extend(it.next().map(PathBuf::from)),
            other if !other.starts_with("--") => biz = other.to_string(),
            other => bail!("unknown option {}", other),
        }
    }
    // Asked first: the command with nothing after it says how it is used.
    if biz.is_empty() {
        bail!("{}", crate::cli::task_usage(kind));
    }
    let dir = dir.ok_or_else(|| anyhow!("--dir <folder> is required"))?;
    // Where none is named, the one the game's name ends in.
    let region = region.unwrap_or_else(|| if biz.ends_with("_cn") { "cn" } else { "global" }.to_string());
    let source = Source::named(&region, &biz).ok_or_else(|| anyhow!("{} has no {:?} server", biz, region))?;
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let api = Api::new()?;
        let (branches, configs) = tokio::join!(api.branches(source), api.launch_configs(source));
        let branches = branches?;
        let gb = branches
            .iter()
            .find(|b| b.game.biz == biz && server.as_ref().is_none_or(|id| *id == b.game.id))
            .ok_or_else(|| anyhow!("game {} not found in region {}", biz, source.key()))?;
        let branch = if kind == task::TaskKind::Preload || use_pre {
            gb.pre_download
                .clone()
                .ok_or_else(|| anyhow!("no pre-download is available for this game right now"))?
        } else {
            gb.main.clone().ok_or_else(|| anyhow!("game has no main branch"))?
        };
        let exe_name = configs
            .unwrap_or_default()
            .iter()
            .find(|c| c.game.id == gb.game.id)
            .map(|c| c.exe_file_name.clone())
            .unwrap_or_default();
        println!("{:?} {} {} -> {}", kind, biz, branch.tag, dir.display());
        let t = task::GameTask::new(kind, gb.game.id.clone(), branch.tag.clone());
        let params = task::TaskParams {
            api,
            source,
            game_id: gb.game.id.clone(),
            biz: biz.clone(),
            branch,
            game_dir: dir.clone(),
            grant_dir: dir.clone(),
            exe_name,
            // Those named with --lang. With none named, a game installed
            // in full keeps the packs it has.
            langs_chosen: !langs.is_empty(),
            audio_langs: langs,
            langs_settled: None,
            tuning: Arc::new(Tuning::new(conns, true, 0)),
            mem_budget: 256 * 1024 * 1024,
            donors: reuse,
            others: Vec::new(),
            offered: gb.pre_download.as_ref().map(|b| b.tag.clone()),
            // Run by hand, with no settings to keep anything in.
            distrust: false,
            doubt: Arc::new(|_| {}),
        };
        let handle = tokio::spawn(task::run(t.clone(), params));
        let start = Instant::now();
        let mut last = String::new();
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let phase = t.phase();
            // No tray icon watches a command-line run: Windows is kept
            // awake from here, and let off when the task has ended.
            crate::awake::keep(crate::awake::at_work(phase, t.is_paused()));
            let p = &t.progress;
            let line = match phase {
                task::Phase::Reusing => format!(
                    "copying {} / {}",
                    fmt_bytes(t.scan.done.load(Ordering::Relaxed)),
                    fmt_bytes(t.scan.total.load(Ordering::Relaxed))
                ),
                task::Phase::Scanning => format!(
                    "scanning {} / {}",
                    fmt_bytes(t.scan.done.load(Ordering::Relaxed)),
                    fmt_bytes(t.scan.total.load(Ordering::Relaxed))
                ),
                task::Phase::Downloading if p.making_files() => format!(
                    "creating files {} / {}",
                    p.files_made.load(Ordering::Relaxed),
                    p.files_total.load(Ordering::Relaxed)
                ),
                task::Phase::Downloading => format!(
                    "downloading {:5.1}%  {}  conns {}/{}  {} / {}",
                    p.fraction() * 100.0,
                    fmt_speed(p.speed.load(Ordering::Relaxed)),
                    p.active.load(Ordering::Relaxed),
                    p.limit.load(Ordering::Relaxed),
                    fmt_bytes(p.shown().0),
                    fmt_bytes(p.shown().1),
                ),
                task::Phase::Finalizing if t.scan.total.load(Ordering::Relaxed) > 0 => format!(
                    "downloading the sign-in component {} / {}",
                    fmt_bytes(t.scan.done.load(Ordering::Relaxed)),
                    fmt_bytes(t.scan.total.load(Ordering::Relaxed))
                ),
                other => format!("{:?}", other),
            };
            if line != last {
                println!("[{:>4}s] {}", start.elapsed().as_secs(), line);
                last = line;
            }
            if phase.is_final() {
                break;
            }
        }
        let _ = handle.await;
        if let Some(e) = t.error.lock().clone() {
            bail!(e);
        }
        println!(
            "finished: {:?} in {:.1}s, {} downloaded, {} written, {} retries; state: {:?}",
            t.phase(),
            start.elapsed().as_secs_f64(),
            fmt_bytes(t.progress.net_bytes.load(Ordering::Relaxed)),
            fmt_bytes(t.progress.done_bytes.load(Ordering::Relaxed)),
            t.progress.retries.load(Ordering::Relaxed),
            task::InstallState::load(&dir)
        );
        Ok(())
    })
}

pub fn run(args: &[String]) -> Result<()> {
    let mut biz = String::new();
    let mut region: Option<String> = None;
    let mut secs = 30u64;
    let mut dir: Option<PathBuf> = None;
    let mut conns = 64usize;
    let mut adaptive = true;
    let mut verify = false;
    let mut limit_mb = 0f64;
    let mut langs: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--region" => region = it.next().cloned(),
            "--secs" => secs = it.next().and_then(|s| s.parse().ok()).unwrap_or(30),
            "--dir" => dir = it.next().map(PathBuf::from),
            "--conns" => conns = it.next().and_then(|s| s.parse().ok()).unwrap_or(64),
            "--no-adaptive" => adaptive = false,
            "--verify" => verify = true,
            "--limit-mb" => limit_mb = it.next().and_then(|s| s.parse().ok()).unwrap_or(0.0),
            "--lang" => langs.extend(it.next().cloned()),
            other if !other.starts_with("--") => biz = other.to_string(),
            other => bail!("unknown option {}", other),
        }
    }
    if biz.is_empty() {
        bail!("{}", crate::cli::usage("bench"));
    }
    let dir = dir.ok_or_else(|| anyhow!("--dir <folder> is required"))?;
    // Where none is named, the one the game's name ends in.
    let region = region.unwrap_or_else(|| if biz.ends_with("_cn") { "cn" } else { "global" }.to_string());
    let source = Source::named(&region, &biz).ok_or_else(|| anyhow!("{} has no {:?} server", biz, region))?;

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let api = Api::new()?;
        let branches = api.branches(source).await?;
        let gb = branches
            .iter()
            .find(|b| b.game.biz == biz)
            .ok_or_else(|| anyhow!("game {} not found in region {}", biz, source.key()))?;
        let branch = gb.main.clone().ok_or_else(|| anyhow!("game has no main branch"))?;
        println!("game {} version {}", biz, branch.tag);

        let t0 = Instant::now();
        let build = api.sophon_build(source.region(), &branch).await?;
        let infos = task::select_manifests(&build, &branch, &langs);
        let manifests = task::load_manifests(&api, &infos).await?;
        for m in &manifests {
            println!(
                "manifest {:<8} files {:>6}  chunks {:>7}",
                m.field,
                m.proto.assets.len(),
                m.proto.assets.iter().map(|a| a.asset_chunks.len()).sum::<usize>()
            );
        }
        println!("manifests loaded in {:.1}s", t0.elapsed().as_secs_f64());

        let journal = dir.join(task::META_DIR).join("journal-bench.bin");
        let done = engine::read_journal(&journal);
        let scan = ScanProgress::default();
        let cancel = AtomicBool::new(false);
        let t1 = Instant::now();
        let plan = plan::build_plan(PlanInput {
            root: &dir,
            manifests: &manifests,
            done: &done,
            old_files: &HashSet::new(),
            staged: &HashSet::new(),
            mode: ScanMode::Fast,
            scan: &scan,
            cancel: &cancel,
            verified: None,
            seeks: false,
        })?;
        println!(
            "plan: {} chunks, {} to download ({} on disk when installed), built in {:.2}s, resumed {} chunks",
            plan.chunks.len(),
            fmt_bytes(plan.total_net),
            fmt_bytes(plan.install_bytes),
            t1.elapsed().as_secs_f64(),
            done.len()
        );

        if verify {
            // Integrity check: hash everything on disk and compare with what the
            // journal says was written. Verified-missing must not exceed journal-missing.
            let t = Instant::now();
            let vplan = plan::build_plan(PlanInput {
                root: &dir,
                manifests: &manifests,
                done: &HashSet::new(),
                old_files: &HashSet::new(),
                staged: &HashSet::new(),
                mode: ScanMode::Verify,
                scan: &scan,
                cancel: &cancel,
                verified: None,
                seeks: crate::fsx::seeks(&dir) == Some(true),
            })?;
            let missing_fast: usize = plan.chunks.iter().map(|c| c.targets.len()).sum();
            let missing_verify: usize = vplan.chunks.iter().map(|c| c.targets.len()).sum();
            println!(
                "verify: hashed {} in {:.1}s; chunk writes missing by journal {}, by hash {} -> {}",
                fmt_bytes(scan.done.load(Ordering::Relaxed)),
                t.elapsed().as_secs_f64(),
                missing_fast,
                missing_verify,
                if missing_verify <= missing_fast { "OK (no corrupted data)" } else { "CORRUPTION FOUND" }
            );
            return Ok(());
        }
        // As a task does before it downloads: the memory measured here is
        // then what a real download takes.
        drop(manifests);

        let tuning = Arc::new(Tuning::new(conns, adaptive, (limit_mb * 1048576.0) as u64));
        let progress = Arc::new(Progress::default());
        let ctl = Arc::new(Control::default());
        let cfg = EngineConfig {
            mem_budget: 256 * 1024 * 1024,
            staging_dir: None,
            stage_only: false,
            journal: Some(journal),
        };
        let handle = tokio::spawn(engine::run(plan, cfg, tuning, progress.clone(), ctl.clone()));

        let start = Instant::now();
        let mut samples: Vec<f64> = Vec::new();
        let mut last_net = 0u64;
        let mut last_t = Instant::now();
        println!(" sec |      net speed |     disk speed | conns | edges | retries | written");
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let now = Instant::now();
            let net = progress.net_bytes.load(Ordering::Relaxed);
            let inst = (net - last_net) as f64 / now.duration_since(last_t).as_secs_f64();
            last_net = net;
            last_t = now;
            samples.push(inst);
            println!(
                "{:>4} | {:>14} | {:>14} | {:>2}/{:<2} | {:>5} | {:>7} | {}",
                samples.len(),
                fmt_speed(inst as u64),
                fmt_speed(progress.disk_speed.load(Ordering::Relaxed)),
                progress.active.load(Ordering::Relaxed),
                progress.limit.load(Ordering::Relaxed),
                progress.edges.load(Ordering::Relaxed),
                progress.retries.load(Ordering::Relaxed),
                fmt_bytes(progress.done_bytes.load(Ordering::Relaxed)),
            );
            if let Some(why) = progress.trouble.lock().as_ref() {
                println!("     | nothing gets through: {}", why);
            }
            if start.elapsed().as_secs() >= secs || handle.is_finished() {
                break;
            }
        }
        ctl.cancel.cancel();
        let outcome = handle.await??;
        println!("outcome: {:?}", outcome);

        // Skip the ramp-up seconds when judging steadiness.
        let skip = samples.len().min(5);
        let steady = &samples[skip..];
        if !steady.is_empty() {
            let mean = steady.iter().sum::<f64>() / steady.len() as f64;
            let var = steady.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / steady.len() as f64;
            let min = steady.iter().cloned().fold(f64::MAX, f64::min);
            let max = steady.iter().cloned().fold(0.0, f64::max);
            println!(
                "steady state ({}s): mean {}  min {}  max {}  stddev {:.1}% of mean",
                steady.len(),
                fmt_speed(mean as u64),
                fmt_speed(min as u64),
                fmt_speed(max as u64),
                if mean > 0.0 { var.sqrt() / mean * 100.0 } else { 0.0 }
            );
        }
        println!(
            "total: {} downloaded, {} written in {:.1}s",
            fmt_bytes(progress.net_bytes.load(Ordering::Relaxed)),
            fmt_bytes(progress.done_bytes.load(Ordering::Relaxed)),
            start.elapsed().as_secs_f64()
        );
        Ok(())
    })
}
