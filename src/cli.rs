use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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
    },
    List,
    Resume {
        id: u64,
    },
    Cancel {
        id: u64,
    },
    ClearCompleted,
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
        Command::ClearCompleted => cmd_clear_completed(),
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

pub fn cmd_add(url: &str, out: Option<PathBuf>, segments: Option<usize>, cfg: &Config) -> Result<()> {
    start_download(None, url, out, segments, cfg)
}

/// Starts a download. When `existing_id` is given (queued/paused/failed job),
/// the existing registry entry and its reserved destination path are reused
/// instead of creating a new job.
fn start_download(
    existing_id: Option<u64>,
    url_in: &str,
    out: Option<PathBuf>,
    segments: Option<usize>,
    cfg: &Config,
) -> Result<()> {
    let mut registry = state::load_registry();
    let existing = existing_id
        .and_then(|id| registry.jobs.iter().find(|j| j.id == id).cloned());

    let url = existing
        .as_ref()
        .map(|j| j.url.clone())
        .unwrap_or_else(|| url_in.to_string());
    let probe = download::probe(&url).context("failed to probe URL")?;

    let (dest_path, final_name) = match &existing {
        Some(job) => (
            PathBuf::from(&job.dest_dir).join(&job.file_name),
            job.file_name.clone(),
        ),
        None => {
            let (dest_dir, file_name) = resolve_dest(&out, &probe, &url, cfg);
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
        None => {
            let id = registry.next_id;
            registry.next_id += 1;
            id
        }
    };

    let _claim = abort::claim(id).context("job is already being started")?;

    let active = count_active_jobs();
    if active >= cfg.max_concurrent_jobs {
        match existing {
            Some(_) => {
                update_job_state(id, |j| j.status = JobStatus::Queued)?;
                println!("job {id} queued ({} active, max {})", active, cfg.max_concurrent_jobs);
            }
            None => {
                let job = DownloadJob {
                    id,
                    url,
                    file_name: final_name,
                    dest_dir: dest_path.parent().unwrap().to_string_lossy().into_owned(),
                    total_bytes: probe.content_length,
                    downloaded_bytes: 0,
                    status: JobStatus::Queued,
                    error: None,
                    created_at: state::now_unix_secs(),
                    finished_at: None,
                    last_try_at: None,
                };
                let mut fresh = state::load_registry();
                fresh.next_id = fresh.next_id.max(id + 1);
                fresh.jobs.push(job);
                state::save_registry(&fresh)?;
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
                total_bytes: total,
                downloaded_bytes: 0,
                status: JobStatus::Downloading,
                error: None,
                created_at: now,
                finished_at: None,
                last_try_at: Some(now),
            };
            let mut fresh = state::load_registry();
            fresh.next_id = fresh.next_id.max(id + 1);
            fresh.jobs.push(job);
            state::save_registry(&fresh)?;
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
        )
    } else {
        match download::download(&url, &dest_path, &abort_flag, |bytes, total| {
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

    let _claim = abort::claim(id).context("job is already being started")?;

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

pub fn cmd_clear_completed() -> Result<()> {
    let mut registry = state::load_registry();
    let before = registry.jobs.len();
    // Only removes entries from the job registry; downloaded files stay on disk.
    registry.jobs.retain(|j| j.status != JobStatus::Completed);
    let removed = before - registry.jobs.len();
    if removed > 0 {
        state::save_registry(&registry)?;
    }
    println!("cleared {removed} completed download(s)");
    Ok(())
}

pub fn cmd_pause(id: u64, _url: &str, _cfg: &Config) -> Result<()> {
    // Ask any in-process worker to stop; the worker saves the paused state
    // and sets the status itself. Also directly pause queued jobs.
    abort::abort(id);

    let mut registry = state::load_registry();
    for j in &mut registry.jobs {
        if j.id == id && j.status == JobStatus::Queued {
            j.status = JobStatus::Paused;
        }
    }
    state::save_registry(&registry)?;
    println!("paused job {id}");
    Ok(())
}

/// Applies an update to a job in a freshly-loaded registry and saves it.
/// Workers must use this instead of saving a registry snapshot captured
/// before a long download — a stale snapshot would clobber concurrent
/// updates made by other jobs/threads.
fn update_job_state<F: FnOnce(&mut DownloadJob)>(id: u64, f: F) -> Result<()> {
    let mut registry = state::load_registry();
    if let Some(job) = registry.jobs.iter_mut().find(|j| j.id == id) {
        f(job);
        state::save_registry(&registry)?;
    }
    Ok(())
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

/// Starts queued jobs while download slots are free. Each started job runs in
/// its own thread; when a job finishes it re-invokes this function so the next
/// queued job picks up the freed slot.
pub fn cmd_run_queue(cfg: &Config) -> Result<()> {
    let mut started_ids: Vec<u64> = Vec::new();

    loop {
        let registry = state::load_registry();
        let active = count_active_jobs() + started_ids.len();
        if active >= cfg.max_concurrent_jobs {
            break;
        }

        let next = registry
            .jobs
            .iter()
            .find(|j| j.status == JobStatus::Queued && !started_ids.contains(&j.id))
            .cloned();
        let Some(job) = next else { break };

        started_ids.push(job.id);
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
                start_download(Some(job.id), &job.url, None, None, &cfg2)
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
        assert_eq!(registry.jobs[0].status, JobStatus::Downloading);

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
