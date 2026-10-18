use anyhow::{bail, Result};
use indicatif::ProgressBar;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use super::segment::{self, Range, SegmentState};
use super::throttle::Throttle;
use crate::core::state::DownloadState;
use crate::net::download::{self, DownloadResult};

const MIN_MULTI_BYTES: u64 = 1024 * 1024;

pub type ProgressCallback = Arc<dyn Fn(u64) + Send + Sync>;

pub enum Mode {
    Fresh { segments: usize },
    Resume(Vec<SegmentState>),
}

pub enum MultiResult {
    Completed(DownloadResult),
    Paused {
        state: DownloadState,
        segment_errors: Vec<String>,
    },
}

pub fn should_use_multi(
    supports_ranges: bool,
    content_length: Option<u64>,
    segments: usize,
) -> bool {
    segments > 1
        && supports_ranges
        && content_length.map(|l| l >= MIN_MULTI_BYTES).unwrap_or(false)
}

pub fn download_multi(
    url: &str,
    dest: &Path,
    total: u64,
    mode: Mode,
    etag: Option<String>,
    last_modified: Option<String>,
    bar: ProgressBar,
    abort: Arc<AtomicBool>,
    throttle: Throttle,
    on_progress: Option<ProgressCallback>,
) -> Result<MultiResult> {
    let part_path = crate::core::state::part_path(dest);

    let mut states: Vec<SegmentState> = match mode {
        Mode::Fresh { segments } => {
            let f = fs::File::create(&part_path)?;
            f.set_len(total)?;
            drop(f);
            segment::split(total, segments)
                .into_iter()
                .map(|r| SegmentState {
                    start: r.start,
                    end: r.end,
                    downloaded: 0,
                })
                .collect()
        }
        Mode::Resume(states) => {
            if !part_path.exists() {
                bail!("part file missing for resume");
            }
            states
        }
    };

    let downloaded_this_run: Vec<Arc<AtomicU64>> = states
        .iter()
        .map(|_| Arc::new(AtomicU64::new(0)))
        .collect();
    let downloaded_total = Arc::new(AtomicU64::new(
        states.iter().map(|segment| segment.downloaded).sum(),
    ));
    let errors: Arc<Mutex<Vec<(usize, String)>>> = Arc::new(Mutex::new(Vec::new()));

    let mut handles = Vec::with_capacity(states.len());
    for (i, seg) in states.iter().enumerate() {
        let remaining = seg.remaining();
        if remaining == 0 {
            continue;
        }
        let range = Range {
            start: seg.start + seg.downloaded,
            end: seg.end,
        };
        let url = url.to_string();
        let part = part_path.clone();
        let abort = abort.clone();
        let bar = bar.clone();
        let errors = errors.clone();
        let counter = downloaded_this_run[i].clone();
        let downloaded_total = downloaded_total.clone();
        let throttle = throttle.clone();
        let on_progress = on_progress.clone();
        handles.push(thread::spawn(move || {
            match download::download_segment(&url, range, &part, &bar, &abort, &throttle, |bytes| {
                let downloaded = downloaded_total.fetch_add(bytes, Ordering::SeqCst) + bytes;
                if let Some(callback) = &on_progress {
                    callback(downloaded);
                }
            }) {
                Ok(bytes) => {
                    counter.store(bytes, Ordering::SeqCst);
                    Ok(bytes)
                }
                Err(e) => {
                    abort.store(true, Ordering::SeqCst);
                    errors.lock().unwrap().push((i, e.to_string()));
                    Err(e)
                }
            }
        }));
    }

    for h in handles {
        let _ = h.join();
    }

    for (i, seg) in states.iter_mut().enumerate() {
        seg.downloaded += downloaded_this_run[i].load(Ordering::SeqCst);
    }

    let all_done = states.iter().all(|s| s.is_done());
    if all_done {
        fs::rename(&part_path, dest)?;
        return Ok(MultiResult::Completed(DownloadResult {
            bytes: total,
            file_path: dest.to_path_buf(),
            completed: true,
        }));
    }

    let errs = errors.lock().unwrap();
    let segment_errors: Vec<String> = errs
        .iter()
        .map(|(i, e)| format!("segment {i}: {e}"))
        .collect();

    let state = DownloadState {
        url: url.to_string(),
        file_name: dest
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        dest_dir: dest
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
        etag,
        last_modified,
        total_bytes: total,
        segments: states,
    };

    Ok(MultiResult::Paused {
        state,
        segment_errors,
    })
}
