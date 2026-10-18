use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use super::job::DownloadJob;
use super::segment::SegmentState;

static REGISTRY_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Registry {
    pub next_id: u64,
    pub jobs: Vec<DownloadJob>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadState {
    pub url: String,
    pub file_name: String,
    pub dest_dir: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub total_bytes: u64,
    pub segments: Vec<SegmentState>,
}

impl DownloadState {
    pub fn downloaded_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.downloaded).sum()
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("APPDATA") {
        return PathBuf::from(dir).join("sdm");
    }
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(dir).join("sdm");
    }
    let home = std::env::var_os("HOME").unwrap_or_else(|| ".".into());
    PathBuf::from(home).join(".config").join("sdm")
}

pub fn registry_path() -> PathBuf {
    config_dir().join("jobs.json")
}

fn registry_lock() -> &'static Mutex<()> {
    REGISTRY_LOCK.get_or_init(|| Mutex::new(()))
}

pub fn default_download_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("USERPROFILE") {
        let d = PathBuf::from(p).join("Downloads");
        if d.is_dir() {
            return d;
        }
    }
    if let Some(p) = std::env::var_os("HOME") {
        let d = PathBuf::from(&p).join("Downloads");
        if d.is_dir() {
            return d;
        }
        return PathBuf::from(p);
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn load_registry() -> Registry {
    load_registry_checked().unwrap_or_default()
}

fn load_registry_checked() -> Result<Registry> {
    let path = registry_path();
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Runs an in-process registry mutation as one serialized read-modify-write
/// operation. Download workers must use this instead of independently loading
/// and saving snapshots, which can otherwise overwrite one another.
pub fn update_registry<T>(update: impl FnOnce(&mut Registry) -> T) -> Result<T> {
    let _guard = registry_lock().lock().unwrap();
    let mut registry = load_registry_checked()?;
    let result = update(&mut registry);
    save_registry_unlocked(&registry)?;
    Ok(result)
}

/// Reserves a job id before a worker starts probing or downloading. Reserving
/// the counter independently prevents concurrent additions from selecting the
/// same id.
pub fn allocate_job_id() -> Result<u64> {
    update_registry(|registry| {
        let id = registry.next_id;
        registry.next_id = registry.next_id.saturating_add(1);
        id
    })
}

fn save_registry_unlocked(reg: &Registry) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let target = registry_path();
    let tmp = target.with_extension(format!("json.{}.tmp", std::process::id()));
    let json = serde_json::to_string_pretty(reg)?;
    fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, &target).with_context(|| format!("rename {}", target.display()))?;
    Ok(())
}

pub fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

pub fn state_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(".sdm.json");
    PathBuf::from(s)
}

pub fn load_state(dest: &Path) -> Result<Option<DownloadState>> {
    let path = state_path(dest);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let state: DownloadState =
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    Ok(Some(state))
}

pub fn save_state(dest: &Path, state: &DownloadState) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let target = state_path(dest);
    let tmp = {
        let mut s = target.as_os_str().to_os_string();
        s.push(".tmp");
        PathBuf::from(s)
    };
    let json = serde_json::to_string_pretty(state)?;
    fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, &target).with_context(|| format!("rename {}", target.display()))?;
    Ok(())
}

pub fn delete_state(dest: &Path) -> Result<()> {
    let p = state_path(dest);
    if p.exists() {
        fs::remove_file(&p).with_context(|| format!("remove {}", p.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::job::JobStatus;

    #[test]
    fn test_registry_serialization() {
        let reg = Registry {
            next_id: 5,
            jobs: vec![DownloadJob {
                id: 1,
                url: "https://example.com/file.zip".to_string(),
                file_name: "file.zip".to_string(),
                dest_dir: "/tmp".to_string(),
                category: "General".to_string(),
                queue: "main".to_string(),
                total_bytes: Some(1000),
                downloaded_bytes: 500,
                status: JobStatus::Paused,
                error: None,
                created_at: 1234567890,
                finished_at: None,
                last_try_at: None,
            }],
        };
        let json = serde_json::to_string(&reg).unwrap();
        let decoded: Registry = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.next_id, 5);
        assert_eq!(decoded.jobs.len(), 1);
        assert_eq!(decoded.jobs[0].status, JobStatus::Paused);
    }

    #[test]
    fn test_download_state_serialization() {
        let state = DownloadState {
            url: "https://example.com/file.zip".to_string(),
            file_name: "file.zip".to_string(),
            dest_dir: "/tmp".to_string(),
            etag: Some("\"abc123\"".to_string()),
            last_modified: None,
            total_bytes: 1000,
            segments: vec![
                SegmentState { start: 0, end: 499, downloaded: 250 },
                SegmentState { start: 500, end: 999, downloaded: 0 },
            ],
        };
        let json = serde_json::to_string(&state).unwrap();
        let decoded: DownloadState = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.downloaded_bytes(), 250);
        assert_eq!(decoded.segments.len(), 2);
    }
}
