use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::core::abort;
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
        /// Use an existing download category instead of automatic classification.
        #[arg(long)]
        category: Option<String>,
        /// Put the download in an existing named queue.
        #[arg(long)]
        queue: Option<String>,
    },
    List,
    Resume {
        id: u64,
    },
    Cancel {
        id: u64,
    },
    ClearCompleted,
    ClearQueue,
    RunQueue,
    Category {
        #[command(subcommand)]
        command: CategoryCommand,
    },
    Queue {
        #[command(subcommand)]
        command: QueueCommand,
    },
    Config,
    Watch,
}

#[derive(Subcommand)]
pub enum CategoryCommand {
    /// List configured categories and their routing rules.
    List,
    /// Create a category. Comma-separated extensions and sites are accepted.
    Add {
        name: String,
        #[arg(long, value_delimiter = ',')]
        extensions: Vec<String>,
        #[arg(long = "site", value_delimiter = ',')]
        sites: Vec<String>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    Remove {
        name: String,
    },
}

#[derive(Subcommand)]
pub enum QueueCommand {
    /// List queues and their effective concurrency limits.
    List,
    /// Create a queue. Zero uses the global concurrency limit.
    Add {
        name: String,
        #[arg(long, default_value_t = 0)]
        max_concurrent: usize,
    },
    Remove {
        name: String,
    },
    /// Assign a non-active download to an existing queue.
    Move {
        id: u64,
        queue: String,
    },
}

pub fn run(cli: Cli) -> Result<()> {
    let mut cfg = config::load();
    match cli.command {
        Command::Add {
            url,
            out,
            segments,
            category,
            queue,
        } => cmd_add_with_options(
            &url,
            out,
            segments,
            category.as_deref(),
            queue.as_deref(),
            &cfg,
        ),
        Command::List => cmd_list(),
        Command::Resume { id } => cmd_resume(id, &cfg),
        Command::Cancel { id } => cmd_cancel(id),
        Command::ClearCompleted => cmd_clear_completed(),
        Command::ClearQueue => cmd_clear_queue(),
        Command::RunQueue => cmd_run_queue(&cfg),
        Command::Category { command } => cmd_category(command, &mut cfg),
        Command::Queue { command } => cmd_queue(command, &mut cfg),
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

fn count_active_jobs_in_queue(queue: &str) -> usize {
    let registry = state::load_registry();
    registry
        .jobs
        .iter()
        .filter(|job| {
            job.status == JobStatus::Downloading && job.queue.eq_ignore_ascii_case(queue)
        })
        .count()
}

const PROGRESS_SAVE_INTERVAL: Duration = Duration::from_millis(500);

/// Persists just enough progress for the GUI and crash recovery without
/// rewriting the registry for every network buffer received.
fn progress_reporter(id: u64) -> engine::ProgressCallback {
    let last_saved = Arc::new(Mutex::new(Instant::now() - PROGRESS_SAVE_INTERVAL));
    Arc::new(move |downloaded_bytes| {
        let now = Instant::now();
        let should_save = {
            let mut last_saved = last_saved.lock().unwrap();
            if now.duration_since(*last_saved) < PROGRESS_SAVE_INTERVAL {
                false
            } else {
                *last_saved = now;
                true
            }
        };
        if should_save {
            if let Err(e) = update_job_state(id, |job| job.downloaded_bytes = downloaded_bytes) {
                eprintln!("failed to save progress for job {id}: {e}");
            }
        }
    })
}

fn cmd_show_config(cfg: &Config) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(cfg)?);
    Ok(())
}

fn clean_name(name: &str, kind: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("{kind} name cannot be empty");
    }
    Ok(name.to_owned())
}

fn cmd_category(command: CategoryCommand, cfg: &mut Config) -> Result<()> {
    match command {
        CategoryCommand::List => {
            if cfg.categories.is_empty() {
                println!("(no categories)");
            }
            for category in &cfg.categories {
                let extensions = if category.extensions.is_empty() {
                    "-".to_owned()
                } else {
                    category.extensions.join(",")
                };
                let sites = if category.site_patterns.is_empty() {
                    "-".to_owned()
                } else {
                    category.site_patterns.join(",")
                };
                let directory = category.download_dir.as_deref().unwrap_or("default");
                println!("{}  extensions={extensions}  sites={sites}  out={directory}", category.name);
            }
        }
        CategoryCommand::Add {
            name,
            extensions,
            sites,
            out,
        } => {
            let name = clean_name(&name, "category")?;
            if config::category_by_name(cfg, &name).is_some() {
                bail!("category '{name}' already exists");
            }
            let extensions = extensions
                .into_iter()
                .map(|extension| extension.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|extension| !extension.is_empty())
                .collect();
            let site_patterns = sites
                .into_iter()
                .map(|site| site.trim().to_ascii_lowercase())
                .filter(|site| !site.is_empty())
                .collect();
            cfg.categories.push(config::DownloadCategory {
                name: name.clone(),
                extensions,
                site_patterns,
                download_dir: out.map(|path| path.to_string_lossy().into_owned()),
            });
            config::save(cfg)?;
            println!("created category '{name}'");
        }
        CategoryCommand::Remove { name } => {
            let name = config::require_category(cfg, &name)?;
            if name.eq_ignore_ascii_case("General") {
                bail!("the General category cannot be removed");
            }
            cfg.categories
                .retain(|category| !category.name.eq_ignore_ascii_case(&name));
            config::save(cfg)?;
            println!("removed category '{name}'");
        }
    }
    Ok(())
}

fn cmd_queue(command: QueueCommand, cfg: &mut Config) -> Result<()> {
    match command {
        QueueCommand::List => {
            if cfg.queues.is_empty() {
                println!("(no queues)");
            }
            for queue in &cfg.queues {
                println!(
                    "{}  max_concurrent={} (effective {})",
                    queue.name,
                    queue.max_concurrent_jobs,
                    config::queue_limit(cfg, &queue.name)
                );
            }
        }
        QueueCommand::Add {
            name,
            max_concurrent,
        } => {
            let name = clean_name(&name, "queue")?;
            if config::queue_by_name(cfg, &name).is_some() {
                bail!("queue '{name}' already exists");
            }
            cfg.queues.push(config::DownloadQueue {
                name: name.clone(),
                max_concurrent_jobs: max_concurrent,
            });
            config::save(cfg)?;
            println!("created queue '{name}'");
        }
        QueueCommand::Remove { name } => {
            let name = config::require_queue(cfg, &name)?;
            if name.eq_ignore_ascii_case("main") {
                bail!("the main queue cannot be removed");
            }
            if state::load_registry()
                .jobs
                .iter()
                .any(|job| job.queue.eq_ignore_ascii_case(&name))
            {
                bail!("queue '{name}' still has jobs; move or clear them first");
            }
            cfg.queues.retain(|queue| !queue.name.eq_ignore_ascii_case(&name));
            config::save(cfg)?;
            println!("removed queue '{name}'");
        }
        QueueCommand::Move { id, queue } => {
            let queue = config::require_queue(cfg, &queue)?;
            let changed = state::update_registry(|registry| {
                let job = registry.jobs.iter_mut().find(|job| job.id == id);
                match job {
                    Some(job) if job.status != JobStatus::Downloading => {
                        job.queue = queue.clone();
                        Ok(())
                    }
                    Some(_) => Err(anyhow!("pause job {id} before moving it to another queue")),
                    None => Err(anyhow!("job {id} not found")),
                }
            })?;
            changed?;
            println!("moved job {id} to queue '{queue}'");
        }
    }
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

pub fn cmd_add(url: &str, out: Option<PathBuf>, segments: Option<usize>, cfg: &Config) -> Result<()> {
    cmd_add_with_options(url, out, segments, None, None, cfg)
}

pub fn cmd_add_with_options(
    url: &str,
    out: Option<PathBuf>,
    segments: Option<usize>,
    category: Option<&str>,
    queue: Option<&str>,
    cfg: &Config,
) -> Result<()> {
    start_download(None, url, out, segments, category, queue, cfg)
}

/// Starts a download. When `existing_id` is given (queued/paused/failed job),
/// the existing registry entry and its reserved destination path are reused
/// instead of creating a new job.
fn start_download(
    existing_id: Option<u64>,
    url_in: &str,
    out: Option<PathBuf>,
    segments: Option<usize>,
    requested_category: Option<&str>,
    requested_queue: Option<&str>,
    cfg: &Config,
) -> Result<()> {
    let registry = state::load_registry();
    let existing = existing_id
        .and_then(|id| registry.jobs.iter().find(|j| j.id == id).cloned());

    let url = existing
        .as_ref()
        .map(|j| j.url.clone())
        .unwrap_or_else(|| url_in.to_string());
    let probe = download::probe(&url).context("failed to probe URL")?;
    let inferred_name = download::resolve_filename(&probe, &url);
    let category = match &existing {
        Some(job) => job.category.clone(),
        None => match requested_category {
            Some(name) => config::require_category(cfg, name)?,
            None => config::choose_category(cfg, &inferred_name, &url),
        },
    };
    let queue = match &existing {
        Some(job) => job.queue.clone(),
        None => match requested_queue {
            Some(name) => config::require_queue(cfg, name)?,
            None => "main".to_owned(),
        },
    };

    let (dest_path, final_name) = match &existing {
        Some(job) => (
            PathBuf::from(&job.dest_dir).join(&job.file_name),
            job.file_name.clone(),
        ),
        None => {
            let (dest_dir, file_name) = resolve_dest(&out, &inferred_name, &category, cfg);
            let dest_path = download::unique_path(&dest_dir.join(&file_name));
            let name = dest_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            (dest_path, name)
        }
    };

    let id = match &existing {
        Some(job) => job.id,
        None => state::allocate_job_id()?,
    };

    let _claim = abort::claim(id).context("job is already being started")?;

    let active = count_active_jobs();
    let active_in_queue = count_active_jobs_in_queue(&queue);
    let queue_limit = config::queue_limit(cfg, &queue);
    if active >= cfg.max_concurrent_jobs || active_in_queue >= queue_limit {
        match existing {
            Some(_) => {
                update_job_state(id, |j| j.status = JobStatus::Queued)?;
                println!(
                    "job {id} queued ({} active overall; queue '{}' has {}/{} active)",
                    active, queue, active_in_queue, queue_limit
                );
            }
            None => {
                let job = DownloadJob {
                    id,
                    url,
                    file_name: final_name,
                    dest_dir: dest_path.parent().unwrap().to_string_lossy().into_owned(),
                    category,
                    queue,
                    total_bytes: probe.content_length,
                    downloaded_bytes: 0,
                    status: JobStatus::Queued,
                    error: None,
                    created_at: state::now_unix_secs(),
                    finished_at: None,
                    last_try_at: None,
                };
                state::update_registry(|fresh| fresh.jobs.push(job))?;
                println!(
                    "queued job {id} ({} active, max {}) — run `sdm run-queue` to process",
                    active, cfg.max_concurrent_jobs
                );
            }
        }
        return Ok(());
    }

    let segments = segments.unwrap_or(cfg.default_segments);
    let throttle = Throttle::new(cfg.speed_limit_kb * 1024);
    let bar = render::progress_bar(probe.content_length, &final_name);

    let abort_flag = abort::register(id);
    let abort_handler = abort_flag.clone();
    let _ = ctrlc::set_handler(move || {
        abort_handler.store(true, Ordering::SeqCst);
    });

    // Mark the job as downloading in a freshly-loaded registry so concurrent
    // updates from other jobs are preserved.
    {
        let total = probe.content_length;
        let now = state::now_unix_secs();
        if existing.is_some() {
            update_job_state(id, |j| {
                j.total_bytes = total;
                j.status = JobStatus::Downloading;
                j.error = None;
                j.last_try_at = Some(now);
            })?;
        } else {
            let job = DownloadJob {
                id,
                url: url.clone(),
                file_name: final_name.clone(),
                dest_dir: dest_path.parent().unwrap().to_string_lossy().into_owned(),
                category,
                queue,
                total_bytes: total,
                downloaded_bytes: 0,
                status: JobStatus::Downloading,
                error: None,
                created_at: now,
                finished_at: None,
                last_try_at: Some(now),
            };
            state::update_registry(|fresh| fresh.jobs.push(job))?;
        }
    }

    let use_multi = engine::should_use_multi(
        probe.supports_ranges,
        probe.content_length,
        segments,
    );

    let result = if use_multi {
        let total = probe.content_length.unwrap();
        engine::download_multi(
            &url,
            &dest_path,
            total,
            engine::Mode::Fresh { segments },
            probe.etag.clone(),
            probe.last_modified.clone(),
            bar.clone(),
            abort_flag.clone(),
            throttle,
            Some(progress_reporter(id)),
        )
    } else {
        let report_progress = progress_reporter(id);
        let progress_bar = bar.clone();
        let progress_abort = abort_flag.clone();
        match download::download(&url, &dest_path, &abort_flag, &throttle, move |bytes, total| {
            report_progress(bytes);
            if let Some(t) = total {
                progress_bar.set_length(t);
            }
            progress_bar.set_position(bytes);
            !progress_abort.load(Ordering::SeqCst)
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
                        url: url.clone(),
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

    let outcome: Result<()> = match result {
        Ok(MultiResult::Completed(r)) => {
            bar.finish_and_clear();
            update_job_state(id, |j| {
                j.downloaded_bytes = r.bytes;
                j.status = JobStatus::Completed;
                j.finished_at = Some(state::now_unix_secs());
            })?;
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
            update_job_state(id, |j| {
                j.downloaded_bytes = downloaded;
                j.status = JobStatus::Paused;
            })?;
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
            let err_text = e.to_string();
            update_job_state(id, |j| {
                j.status = JobStatus::Failed;
                j.error = Some(err_text.clone());
                j.finished_at = Some(state::now_unix_secs());
            })?;
            Err(e)
        }
    };

    abort::remove(id);
    outcome
}

pub fn cmd_resume(id: u64, cfg: &Config) -> Result<()> {
    let registry = state::load_registry();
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

    let _claim = abort::claim(id).context("job is already being started")?;

    let active = count_active_jobs();
    let active_in_queue = count_active_jobs_in_queue(&job.queue);
    let queue_limit = config::queue_limit(cfg, &job.queue);
    if active >= cfg.max_concurrent_jobs || active_in_queue >= queue_limit {
        state::update_registry(|registry| {
            if let Some(job) = registry.jobs.iter_mut().find(|j| j.id == id) {
                job.status = JobStatus::Queued;
            }
        })?;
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
            state::update_registry(|registry| {
                if let Some(job) = registry.jobs.iter_mut().find(|j| j.id == id) {
                    job.status = JobStatus::Failed;
                    job.error = Some("server file changed since pause; re-add to download fresh".into());
                    job.finished_at = Some(state::now_unix_secs());
                }
            })?;
            bail!("server file changed since pause; run `sdm add` again to start fresh");
        }
        ValidationResult::Unknown => {
            eprintln!("warning: cannot validate server file hasn't changed (no ETag/Last-Modified)");
        }
        ValidationResult::Unchanged => {}
    }

    // A non-range server cannot continue from a byte offset. Reuse the same
    // job and destination, but let the normal single-download path truncate
    // the partial file and restart it cleanly instead of issuing a Range
    // request that is guaranteed to fail.
    if !probe.supports_ranges {
        eprintln!("server does not support byte ranges; restarting job {id} from the beginning");
        state::delete_state(&dest_path)?;
        drop(_claim);
        return start_download(Some(id), &job.url, None, None, None, None, cfg);
    }

    let bar = render::progress_bar(Some(saved_state.total_bytes), &job.file_name);
    let abort_flag = abort::register(id);
    let abort_handler = abort_flag.clone();
    let throttle = Throttle::new(cfg.speed_limit_kb * 1024);
    let _ = ctrlc::set_handler(move || {
        abort_handler.store(true, Ordering::SeqCst);
    });

    update_job_state(id, |j| {
        j.status = JobStatus::Downloading;
        j.error = None;
        j.last_try_at = Some(state::now_unix_secs());
    })?;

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
        Some(progress_reporter(id)),
    );

    let outcome: Result<()> = match result? {
        MultiResult::Completed(r) => {
            bar.finish_and_clear();
            state::delete_state(&dest_path)?;
            update_job_state(id, |j| {
                j.downloaded_bytes = r.bytes;
                j.status = JobStatus::Completed;
                j.finished_at = Some(state::now_unix_secs());
            })?;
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
            update_job_state(id, |j| {
                j.downloaded_bytes = downloaded;
                j.status = JobStatus::Paused;
            })?;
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
    };

    abort::remove(id);
    outcome
}

pub fn cmd_cancel(id: u64) -> Result<()> {
    // Stop any in-process worker first, then clean up files.
    abort::abort(id);
    for _ in 0..40 {
        if !abort::is_active(id) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    let registry = state::load_registry();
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

    state::update_registry(|registry| {
        if let Some(job) = registry.jobs.iter_mut().find(|j| j.id == id) {
            job.status = JobStatus::Cancelled;
            job.finished_at = Some(state::now_unix_secs());
        }
    })?;
    println!("cancelled job {id}");
    Ok(())
}

pub fn cmd_clear_completed() -> Result<()> {
    // Only removes entries from the job registry; downloaded files stay on disk.
    let removed = state::update_registry(|registry| {
        let before = registry.jobs.len();
        registry.jobs.retain(|j| j.status != JobStatus::Completed);
        before - registry.jobs.len()
    })?;
    println!("cleared {removed} completed download(s)");
    Ok(())
}

/// Removes inactive entries from the download list without interrupting a
/// running transfer. Downloaded files and paused partial files are left on
/// disk; this only clears the registry/history just like Clear Completed.
pub fn cmd_clear_queue() -> Result<()> {
    let removed = state::update_registry(|registry| {
        let before = registry.jobs.len();
        registry
            .jobs
            .retain(|job| matches!(job.status, JobStatus::Downloading | JobStatus::Paused));
        before - registry.jobs.len()
    })?;
    println!("cleared {removed} inactive queue download(s)");
    Ok(())
}

pub fn cmd_pause(id: u64, _url: &str, _cfg: &Config) -> Result<()> {
    // Ask any in-process worker to stop; the worker saves the paused state
    // and sets the status itself. Also directly pause queued jobs.
    abort::abort(id);

    state::update_registry(|registry| {
        if let Some(job) = registry.jobs.iter_mut().find(|j| j.id == id) {
            if job.status == JobStatus::Queued {
                job.status = JobStatus::Paused;
            }
        }
    })?;
    println!("paused job {id}");
    Ok(())
}

/// Applies an update to a job in a freshly-loaded registry and saves it.
/// Workers must use this instead of saving a registry snapshot captured
/// before a long download — a stale snapshot would clobber concurrent
/// updates made by other jobs/threads.
fn update_job_state<F: FnOnce(&mut DownloadJob)>(id: u64, f: F) -> Result<()> {
    state::update_registry(|registry| {
        if let Some(job) = registry.jobs.iter_mut().find(|j| j.id == id) {
            f(job);
        }
    })?;
    Ok(())
}

fn resolve_dest(
    out: &Option<PathBuf>,
    file_name: &str,
    category: &str,
    cfg: &Config,
) -> (PathBuf, String) {
    let default_dir = config::category_download_dir(cfg, category)
        .unwrap_or_else(|| config::effective_download_dir(cfg));
    match out {
        // A path without an extension is treated as a destination directory.
        // This also makes a configured directory that has not been created yet
        // work naturally from the GUI.
        Some(p) if p.is_dir() || p.extension().is_none() => (p.clone(), file_name.to_owned()),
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
        _ => (default_dir, file_name.to_owned()),
    }
}

/// Starts queued jobs while download slots are free. Each started job runs in
/// its own thread; when a job finishes it re-invokes this function so the next
/// queued job picks up the freed slot.
pub fn cmd_run_queue(cfg: &Config) -> Result<()> {
    let mut started_ids: Vec<u64> = Vec::new();

    loop {
        let registry = state::load_registry();
        let mut queue_loads: HashMap<String, usize> = HashMap::new();
        let mut active = 0;
        for job in &registry.jobs {
            if job.status == JobStatus::Downloading {
                active += 1;
                *queue_loads.entry(job.queue.to_ascii_lowercase()).or_default() += 1;
            }
        }
        // A started thread may not have persisted its Downloading status yet.
        // Keep its slot reserved until this invocation completes.
        for id in &started_ids {
            if let Some(job) = registry.jobs.iter().find(|job| job.id == *id) {
                if job.status != JobStatus::Downloading {
                    active += 1;
                    *queue_loads.entry(job.queue.to_ascii_lowercase()).or_default() += 1;
                }
            }
        }
        if active >= cfg.max_concurrent_jobs {
            break;
        }

        let next = registry
            .jobs
            .iter()
            .find(|job| {
                job.status == JobStatus::Queued
                    && !started_ids.contains(&job.id)
                    && queue_loads
                        .get(&job.queue.to_ascii_lowercase())
                        .copied()
                        .unwrap_or(0)
                        < config::queue_limit(cfg, &job.queue)
            })
            .cloned();
        let Some(job) = next else { break };

        started_ids.push(job.id);
        *queue_loads.entry(job.queue.to_ascii_lowercase()).or_default() += 1;
        println!("starting job {}: {}", job.id, job.url);

        let cfg2 = cfg.clone();
        std::thread::spawn(move || {
            let dest_path = PathBuf::from(&job.dest_dir).join(&job.file_name);
            let has_state = state::load_state(&dest_path)
                .map(|s| s.is_some())
                .unwrap_or(false)
                && part_path(&dest_path).exists();

            let result = if has_state {
                cmd_resume(job.id, &cfg2)
            } else {
                start_download(Some(job.id), &job.url, None, None, None, None, &cfg2)
            };
            if let Err(e) = result {
                eprintln!("job {} failed: {e}", job.id);
            }
            // Freed a slot — kick off the next queued job, if any.
            let _ = cmd_run_queue(&cfg2);
        });
    }

    Ok(())
}

fn cmd_list() -> Result<()> {
    let registry = state::load_registry();
    if registry.jobs.is_empty() {
        println!("(no downloads)");
        return Ok(());
    }
    println!(
        "{:>4}  {:12}  {:>12}  {:12}  {:12}  {}",
        "ID", "STATUS", "SIZE", "CATEGORY", "QUEUE", "FILE"
    );
    for j in &registry.jobs {
        let size = j
            .total_bytes
            .map(render::human_bytes)
            .unwrap_or_else(|| "-".to_owned());
        println!(
            "{:>4}  {:12}  {:>12}  {:12}  {:12}  {}",
            j.id,
            j.status.as_str(),
            size,
            j.category,
            j.queue,
            j.file_name,
        );
    }
    Ok(())
}

pub fn add_download_with_options(
    url: &str,
    out: Option<String>,
    segments: u64,
    category: Option<String>,
    queue: Option<String>,
) -> Result<()> {
    let cfg = config::load();
    let url = url.to_string();
    let out = out.map(PathBuf::from);
    let segments = Some(segments as usize);
    let category = category.filter(|value| !value.trim().is_empty());
    let queue = queue.filter(|value| !value.trim().is_empty());

    std::thread::spawn(move || {
        if let Err(e) = cmd_add_with_options(
            &url,
            out,
            segments,
            category.as_deref(),
            queue.as_deref(),
            &cfg,
        ) {
            eprintln!("Download failed: {}", e);
        }
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;

    const BODY_LEN: u64 = 20 * 1024 * 1024;

    // These tests mutate the process-global APPDATA env var, so serialize them.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Serves one HEAD + one slow GET so a download can be aborted mid-flight.
    fn slow_server(listener: TcpListener) {
        for stream in listener.incoming() {
            let mut stream = match stream {
                Ok(s) => s,
                Err(_) => break,
            };
            let mut req = String::new();
            let mut buf = [0u8; 1024];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        req.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if req.contains("\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                BODY_LEN
            );
            if req.starts_with("HEAD") {
                let _ = stream.write_all(head.as_bytes());
            } else if req.starts_with("GET") {
                if stream.write_all(head.as_bytes()).is_err() {
                    break;
                }
                let chunk = [0u8; 32768];
                let mut sent = 0u64;
                while sent < BODY_LEN {
                    if stream.write_all(&chunk).is_err() {
                        break;
                    }
                    sent += chunk.len() as u64;
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
    }

    fn test_job(id: u64, status: JobStatus) -> DownloadJob {
        DownloadJob {
            id,
            url: "https://example.test/file.bin".to_owned(),
            file_name: format!("file-{id}.bin"),
            dest_dir: "downloads".to_owned(),
            category: "General".to_owned(),
            queue: "main".to_owned(),
            total_bytes: Some(10),
            downloaded_bytes: 0,
            status,
            error: None,
            created_at: 0,
            finished_at: None,
            last_try_at: None,
        }
    }

    #[test]
    fn clear_queue_keeps_only_ongoing_downloads() {
        let _env = ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir().join(format!("sdm-clear-queue-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::env::set_var("APPDATA", &tmp);

        state::update_registry(|registry| {
            registry.jobs = vec![
                test_job(1, JobStatus::Downloading),
                test_job(2, JobStatus::Queued),
                test_job(3, JobStatus::Paused),
                test_job(4, JobStatus::Completed),
                test_job(5, JobStatus::Failed),
            ];
        })
        .unwrap();

        cmd_clear_queue().unwrap();

        let registry = state::load_registry();
        assert_eq!(registry.jobs.len(), 2);
        assert_eq!(registry.jobs[0].id, 1);
        assert_eq!(registry.jobs[0].status, JobStatus::Downloading);
        assert_eq!(registry.jobs[1].id, 3);
        assert_eq!(registry.jobs[1].status, JobStatus::Paused);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_pause_aborts_running_download() {
        let _env = ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir().join(format!("sdm-abort-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::env::set_var("APPDATA", &tmp);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // Detached: the thread is left blocked in accept() and dies with the process.
        std::thread::spawn(move || slow_server(listener));

        let cfg = Config {
            default_download_dir: Some(tmp.to_string_lossy().into_owned()),
            ..Config::default()
        };
        let url = format!("http://{}/slow.bin", addr);

        let url2 = url.clone();
        let cfg2 = cfg.clone();
        let worker = std::thread::spawn(move || cmd_add(&url2, None, Some(1), &cfg2));

        std::thread::sleep(std::time::Duration::from_millis(1000));

        let registry = state::load_registry();
        assert_eq!(registry.jobs.len(), 1, "job should be registered");
        let id = registry.jobs[0].id;
        assert_eq!(
            registry.jobs[0].status,
            JobStatus::Downloading,
            "download unexpectedly stopped: {:?}",
            registry.jobs[0].error
        );
        assert!(
            registry.jobs[0].downloaded_bytes > 0,
            "active download progress should be persisted for the GUI and recovery"
        );

        cmd_pause(id, "", &cfg).unwrap();
        worker.join().unwrap().unwrap();

        let registry = state::load_registry();
        let job = &registry.jobs[0];
        assert_eq!(job.status, JobStatus::Paused, "abort should pause the job");
        assert!(
            job.downloaded_bytes > 0 && job.downloaded_bytes < BODY_LEN,
            "download should have been stopped partway (got {} of {})",
            job.downloaded_bytes,
            BODY_LEN
        );

        let dest = PathBuf::from(&job.dest_dir).join(&job.file_name);
        assert!(
            state::load_state(&dest).unwrap().is_some(),
            "resume state must be saved"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_resume_restarts_when_server_does_not_support_ranges() {
        let _env = ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir().join(format!("sdm-restart-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::env::set_var("APPDATA", &tmp);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || slow_server(listener));

        let cfg = Config {
            default_download_dir: Some(tmp.to_string_lossy().into_owned()),
            ..Config::default()
        };
        let url = format!("http://{}/slow.bin", addr);

        let worker_url = url.clone();
        let worker_cfg = cfg.clone();
        let worker = std::thread::spawn(move || cmd_add(&worker_url, None, Some(1), &worker_cfg));

        std::thread::sleep(std::time::Duration::from_millis(1000));
        let registry = state::load_registry();
        let id = registry.jobs[0].id;
        assert_eq!(registry.jobs[0].status, JobStatus::Downloading);

        cmd_pause(id, "", &cfg).unwrap();
        worker.join().unwrap().unwrap();

        let dest = PathBuf::from(&registry.jobs[0].dest_dir).join(&registry.jobs[0].file_name);
        assert!(state::load_state(&dest).unwrap().is_some());

        cmd_resume(id, &cfg).unwrap();

        let registry = state::load_registry();
        assert_eq!(registry.jobs[0].status, JobStatus::Completed);
        assert_eq!(registry.jobs[0].downloaded_bytes, BODY_LEN);
        assert!(dest.exists());
        assert!(state::load_state(&dest).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_run_queue_reuses_job_id() {
        let _env = ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir().join(format!("sdm-queue-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::env::set_var("APPDATA", &tmp);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || slow_server(listener));

        // max_concurrent_jobs = 1 so a second add while the first is running
        // must queue. Downloads go into the temp dir, not the real one.
        let cfg = Config {
            max_concurrent_jobs: 1,
            default_download_dir: Some(tmp.to_string_lossy().into_owned()),
            ..Config::default()
        };
        let url = format!("http://{}/slow.bin", addr);

        let url2 = url.clone();
        let cfg2 = cfg.clone();
        let first = std::thread::spawn(move || cmd_add(&url2, None, Some(1), &cfg2));
        std::thread::sleep(std::time::Duration::from_millis(500));
        let url3 = url.clone();
        let cfg3 = cfg.clone();
        let second = std::thread::spawn(move || cmd_add(&url3, None, Some(1), &cfg3));
        second.join().unwrap().unwrap();

        let registry = state::load_registry();
        assert_eq!(registry.jobs.len(), 2, "no duplicate jobs should be created");

        // Pause the running one (if still running), then drain the queue in-process.
        cmd_pause(registry.jobs[0].id, "", &cfg).unwrap();
        first.join().unwrap().unwrap();
        cmd_run_queue(&cfg).unwrap();

        // Queue must have started — never duplicated. (The status flips from
        // Queued asynchronously once the probe finishes, so poll below.)
        let registry = state::load_registry();
        assert_eq!(registry.jobs.len(), 2, "run-queue must not duplicate jobs");

        // Wait for the second job to finish (it downloads 20MB from localhost).
        for _ in 0..120 {
            let registry = state::load_registry();
            if registry.jobs[1].status == JobStatus::Completed {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let registry = state::load_registry();
        assert_eq!(registry.jobs[1].status, JobStatus::Completed);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
