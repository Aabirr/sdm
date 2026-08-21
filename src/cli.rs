use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::core::config::{self, Config};
use crate::core::engine::{self, MultiResult};
use crate::core::job::{DownloadJob, JobStatus};
use crate::core::state::{self, part_path, DownloadState};
use crate::core::throttle::Throttle;
use crate::intake::clipboard;
use crate::net::download::{self, ValidationResult};
use crate::render;

#[derive(Parser)]
#[command(name = "sdm", version, about = "sdm — a download manager")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    Add {
        url: String,
        #[arg(short, long)]
        out: Option<PathBuf>,
        #[arg(short = 'n', long)]
        segments: Option<usize>,
    },
    List,
    Resume {
        id: u64,
    },
    Cancel {
        id: u64,
    },
    RunQueue,
    Config,
    Watch,
}

pub fn run(cli: Cli) -> Result<()> {
    let cfg = config::load();
    match cli.command {
        Command::Add { url, out, segments } => cmd_add(&url, out, segments, &cfg),
        Command::List => cmd_list(),
        Command::Resume { id } => cmd_resume(id, &cfg),
        Command::Cancel { id } => cmd_cancel(id),
        Command::RunQueue => cmd_run_queue(&cfg),
        Command::Config => cmd_show_config(&cfg),
        Command::Watch => cmd_watch(&cfg),
    }
}

fn count_active_jobs() -> usize {
    let registry = state::load_registry();
    registry
        .jobs
        .iter()
        .filter(|j| matches!(j.status, JobStatus::Downloading))
        .count()
}

fn cmd_show_config(cfg: &Config) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(cfg)?);
    Ok(())
}

fn cmd_watch(cfg: &Config) -> Result<()> {
    let abort = Arc::new(AtomicBool::new(false));
    let abort_flag = abort.clone();
    ctrlc::set_handler(move || {
        abort_flag.store(true, Ordering::SeqCst);
    })?;

    let cfg_clone = cfg.clone();
    clipboard::watch_loop(
        |url| {
            cmd_add(url, None, None, &cfg_clone)?;
            Ok(())
        },
        abort,
    )
}

fn cmd_add(url: &str, out: Option<PathBuf>, segments: Option<usize>, cfg: &Config) -> Result<()> {
    let mut registry = state::load_registry();
    let id = registry.next_id;
    registry.next_id += 1;

    let probe = download::probe(url).context("failed to probe URL")?;

    let (dest_dir, file_name) = resolve_dest(&out, &probe, url, cfg);
    let dest_path = download::unique_path(&dest_dir.join(&file_name));

    let final_name = dest_path.file_name().unwrap().to_string_lossy().into_owned();

    let active = count_active_jobs();
    if active >= cfg.max_concurrent_jobs {
        let job = DownloadJob {
            id,
            url: url.to_string(),
            file_name: final_name,
            dest_dir: dest_path.parent().unwrap().to_string_lossy().into_owned(),
            total_bytes: probe.content_length,
            downloaded_bytes: 0,
            status: JobStatus::Queued,
            error: None,
            created_at: state::now_unix_secs(),
            finished_at: None,
        };
        registry.jobs.push(job);
        state::save_registry(&registry)?;
        println!(
            "queued job {id} ({} active, max {}) — run `sdm run-queue` to process",
            active, cfg.max_concurrent_jobs
        );
        return Ok(());
    }

    let segments = segments.unwrap_or(cfg.default_segments);
    let throttle = Throttle::new(cfg.speed_limit_kb * 1024);
    let bar = render::progress_bar(probe.content_length, &final_name);

    let abort = Arc::new(AtomicBool::new(false));
    let abort_flag = abort.clone();
    let abort_handler = abort.clone();
    let _ = ctrlc::set_handler(move || {
        abort_handler.store(true, Ordering::SeqCst);
    });

    let mut job = DownloadJob {
        id,
        url: url.to_string(),
        file_name: final_name.clone(),
        dest_dir: dest_path.parent().unwrap().to_string_lossy().into_owned(),
        total_bytes: probe.content_length,
        downloaded_bytes: 0,
        status: JobStatus::Downloading,
        error: None,
        created_at: state::now_unix_secs(),
        finished_at: None,
    };
    registry.jobs.push(job.clone());
    state::save_registry(&registry)?;

    let use_multi = engine::should_use_multi(
        probe.supports_ranges,
        probe.content_length,
        segments,
    );

    let result = if use_multi {
        let total = probe.content_length.unwrap();
        engine::download_multi(
            url,
            &dest_path,
            total,
            engine::Mode::Fresh { segments },
            probe.etag.clone(),
            probe.last_modified.clone(),
            bar.clone(),
            abort_flag.clone(),
            throttle,
        )
    } else {
        match download::download(url, &dest_path, &abort_flag, |bytes, total| {
            if let Some(t) = total {
                bar.set_length(t);
            }
            bar.set_position(bytes);
            !abort_flag.load(Ordering::SeqCst)
        }) {
            Ok(r) => {
                if r.completed {
                    Ok(MultiResult::Completed(r))
                } else {
                    let total_bytes = probe.content_length.unwrap_or(r.bytes);
                    let seg = crate::core::segment::SegmentState {
                        start: 0,
                        end: total_bytes.saturating_sub(1),
                        downloaded: r.bytes,
                    };
                    let st = DownloadState {
                        url: url.to_string(),
                        file_name: final_name.clone(),
                        dest_dir: dest_path.parent().unwrap().to_string_lossy().into_owned(),
                        etag: probe.etag.clone(),
                        last_modified: probe.last_modified.clone(),
                        total_bytes,
                        segments: vec![seg],
                    };
                    Ok(MultiResult::Paused {
                        state: st,
                        segment_errors: vec![],
                    })
                }
            }
            Err(e) => Err(e),
        }
    };

    match result {
        Ok(MultiResult::Completed(r)) => {
            bar.finish_and_clear();
            job.downloaded_bytes = r.bytes;
            job.status = JobStatus::Completed;
            job.finished_at = Some(state::now_unix_secs());
            update_job(&mut registry, &job);
            state::save_registry(&registry)?;
            println!("saved: {}", r.file_path.display());
            Ok(())
        }
        Ok(MultiResult::Paused {
            state,
            segment_errors,
        }) => {
            bar.abandon();
            let downloaded = state.downloaded_bytes();
            state::save_state(&dest_path, &state)?;
            job.downloaded_bytes = downloaded;
            job.status = JobStatus::Paused;
            update_job(&mut registry, &job);
            state::save_registry(&registry)?;
            for e in &segment_errors {
                eprintln!("warning: {e}");
            }
            println!(
                "paused after {} of {} — run `sdm resume {id}` to continue",
                render::human_bytes(downloaded),
                render::human_bytes(state.total_bytes),
            );
            Ok(())
        }
        Err(e) => {
            bar.abandon();
            job.status = JobStatus::Failed;
            job.error = Some(e.to_string());
            job.finished_at = Some(state::now_unix_secs());
            update_job(&mut registry, &job);
            state::save_registry(&registry)?;
            Err(e)
        }
    }
}

pub fn cmd_resume(id: u64, cfg: &Config) -> Result<()> {
    let mut registry = state::load_registry();
    let job = registry
        .jobs
        .iter()
        .find(|j| j.id == id)
        .cloned()
        .context("job not found")?;
    if !matches!(job.status, JobStatus::Paused | JobStatus::Failed) {
        bail!(
            "job {} is {}; cannot resume",
            job.id,
            job.status.as_str()
        );
    }

    let active = count_active_jobs();
    if active >= cfg.max_concurrent_jobs {
        for j in &mut registry.jobs {
            if j.id == id {
                j.status = JobStatus::Queued;
            }
        }
        state::save_registry(&registry)?;
        println!(
            "job {id} queued ({} active, max {}) — run `sdm run-queue`",
            active, cfg.max_concurrent_jobs
        );
        return Ok(());
    }

    let dest_path = PathBuf::from(&job.dest_dir).join(&job.file_name);
    let saved_state = state::load_state(&dest_path)?
        .context("no state file found; cannot resume")?;

    if !part_path(&dest_path).exists() {
        bail!("part file missing; cannot resume");
    }

    let (probe, validation) =
        download::probe_validate(&saved_state.url, saved_state.etag.as_deref(), saved_state.last_modified.as_deref())
            .context("failed to re-probe URL")?;

    match validation {
        ValidationResult::Changed => {
            for j in &mut registry.jobs {
                if j.id == id {
                    j.status = JobStatus::Failed;
                    j.error = Some("server file changed since pause; re-add to download fresh".into());
                    j.finished_at = Some(state::now_unix_secs());
                }
            }
            state::save_registry(&registry)?;
            bail!("server file changed since pause; run `sdm add` again to start fresh");
        }
        ValidationResult::Unknown => {
            eprintln!("warning: cannot validate server file hasn't changed (no ETag/Last-Modified)");
        }
        ValidationResult::Unchanged => {}
    }

    let bar = render::progress_bar(Some(saved_state.total_bytes), &job.file_name);
    let abort = Arc::new(AtomicBool::new(false));
    let abort_flag = abort.clone();
    let abort_handler = abort.clone();
    let throttle = Throttle::new(cfg.speed_limit_kb * 1024);
    let _ = ctrlc::set_handler(move || {
        abort_handler.store(true, Ordering::SeqCst);
    });

    for j in &mut registry.jobs {
        if j.id == id {
            j.status = JobStatus::Downloading;
            j.error = None;
        }
    }
    state::save_registry(&registry)?;

    let total = saved_state.total_bytes;
    let result = engine::download_multi(
        &saved_state.url,
        &dest_path,
        total,
        engine::Mode::Resume(saved_state.segments),
        probe.etag.clone(),
        probe.last_modified.clone(),
        bar.clone(),
        abort_flag,
        throttle,
    );

    match result? {
        MultiResult::Completed(r) => {
            bar.finish_and_clear();
            state::delete_state(&dest_path)?;
            for j in &mut registry.jobs {
                if j.id == id {
                    j.downloaded_bytes = r.bytes;
                    j.status = JobStatus::Completed;
                    j.finished_at = Some(state::now_unix_secs());
                }
            }
            state::save_registry(&registry)?;
            println!("saved: {}", r.file_path.display());
            Ok(())
        }
        MultiResult::Paused {
            state,
            segment_errors,
        } => {
            bar.abandon();
            let downloaded = state.downloaded_bytes();
            state::save_state(&dest_path, &state)?;
            for j in &mut registry.jobs {
                if j.id == id {
                    j.downloaded_bytes = downloaded;
                    j.status = JobStatus::Paused;
                }
            }
            state::save_registry(&registry)?;
            for e in &segment_errors {
                eprintln!("warning: {e}");
            }
            println!(
                "paused after {} of {} — run `sdm resume {id}` to continue",
                render::human_bytes(downloaded),
                render::human_bytes(total),
            );
            Ok(())
        }
    }
}

pub fn cmd_cancel(id: u64) -> Result<()> {
    let mut registry = state::load_registry();
    let job = registry
        .jobs
        .iter()
        .find(|j| j.id == id)
        .cloned()
        .context("job not found")?;

    let dest_path = PathBuf::from(&job.dest_dir).join(&job.file_name);
    let part = part_path(&dest_path);
    if part.exists() {
        fs::remove_file(&part)?;
    }
    state::delete_state(&dest_path)?;

    for j in &mut registry.jobs {
        if j.id == id {
            j.status = JobStatus::Cancelled;
            j.finished_at = Some(state::now_unix_secs());
        }
    }
    state::save_registry(&registry)?;
    println!("cancelled job {id}");
    Ok(())
}

pub fn cmd_pause(id: u64, _url: &str, _cfg: &Config) -> Result<()> {
    let mut registry = state::load_registry();
    
    for j in &mut registry.jobs {
        if j.id == id {
            j.status = JobStatus::Paused;
        }
    }
    state::save_registry(&registry)?;
    println!("paused job {id}");
    Ok(())
}

fn update_job(registry: &mut state::Registry, updated: &DownloadJob) {
    for j in &mut registry.jobs {
        if j.id == updated.id {
            *j = updated.clone();
            return;
        }
    }
}

fn resolve_dest(out: &Option<PathBuf>, probe: &download::Probe, url: &str, cfg: &Config) -> (PathBuf, String) {
    let file_name = download::resolve_filename(probe, url);
    let default_dir = config::effective_download_dir(cfg);
    match out {
        Some(p) if p.is_dir() => (p.clone(), file_name),
        Some(p) if p.file_name().is_some() => {
            let parent = p
                .parent()
                .map(|p| {
                    if p.as_os_str().is_empty() {
                        default_dir.clone()
                    } else {
                        p.to_path_buf()
                    }
                })
                .unwrap_or_else(|| default_dir.clone());
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            (parent, name)
        }
        _ => (default_dir, file_name),
    }
}

fn cmd_run_queue(cfg: &Config) -> Result<()> {
    let registry = state::load_registry();
    let queued_ids: Vec<u64> = registry
        .jobs
        .iter()
        .filter(|j| matches!(j.status, JobStatus::Queued))
        .map(|j| j.id)
        .collect();

    if queued_ids.is_empty() {
        println!("no queued jobs");
        return Ok(());
    }

    for id in queued_ids {
        let active = count_active_jobs();
        if active >= cfg.max_concurrent_jobs {
            println!("max concurrent reached ({}/{})", active, cfg.max_concurrent_jobs);
            break;
        }

        let registry = state::load_registry();
        let job = registry
            .jobs
            .iter()
            .find(|j| j.id == id)
            .cloned()
            .context("job not found")?;

        println!("starting job {id}: {}", job.url);
        let out = PathBuf::from(&job.dest_dir).join(&job.file_name);
        if let Err(e) = cmd_add(&job.url, Some(out), None, cfg) {
            eprintln!("job {id} failed: {e}");
        }
    }

    Ok(())
}

fn cmd_list() -> Result<()> {
    let registry = state::load_registry();
    if registry.jobs.is_empty() {
        println!("(no downloads)");
        return Ok(());
    }
    println!("{:>4}  {:12}  {:>12}  {}", "ID", "STATUS", "SIZE", "FILE");
    for j in &registry.jobs {
        let size = j
            .total_bytes
            .map(render::human_bytes)
            .unwrap_or_else(|| "-".to_owned());
        println!(
            "{:>4}  {:12}  {:>12}  {}",
            j.id,
            j.status.as_str(),
            size,
            j.file_name,
        );
    }
    Ok(())
}

pub fn add_download(url: &str, out: Option<String>, segments: u64) -> Result<()> {
    let cfg = config::load();
    let url = url.to_string();
    let out = out.map(PathBuf::from);
    let segments = Some(segments as usize);
    
    std::thread::spawn(move || {
        if let Err(e) = cmd_add(&url, out, segments, &cfg) {
            eprintln!("Download failed: {}", e);
        }
    });
    
    Ok(())
}
