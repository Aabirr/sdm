use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

use super::state::config_dir;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DownloadCategory {
    pub name: String,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub site_patterns: Vec<String>,
    #[serde(default)]
    pub download_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DownloadQueue {
    pub name: String,
    /// Zero uses the global concurrent-download limit.
    #[serde(default)]
    pub max_concurrent_jobs: usize,
}

fn default_categories() -> Vec<DownloadCategory> {
    vec![
        DownloadCategory {
            name: "General".into(),
            extensions: vec![],
            site_patterns: vec![],
            download_dir: None,
        },
        DownloadCategory {
            name: "Video".into(),
            extensions: vec!["mp4".into(), "mkv".into(), "webm".into(), "mov".into()],
            site_patterns: vec![],
            download_dir: None,
        },
        DownloadCategory {
            name: "Music".into(),
            extensions: vec!["mp3".into(), "flac".into(), "m4a".into(), "ogg".into()],
            site_patterns: vec![],
            download_dir: None,
        },
        DownloadCategory {
            name: "Compressed".into(),
            extensions: vec!["zip".into(), "rar".into(), "7z".into(), "tar".into(), "gz".into()],
            site_patterns: vec![],
            download_dir: None,
        },
        DownloadCategory {
            name: "Documents".into(),
            extensions: vec!["pdf".into(), "doc".into(), "docx".into(), "xls".into(), "xlsx".into()],
            site_patterns: vec![],
            download_dir: None,
        },
        DownloadCategory {
            name: "Programs".into(),
            extensions: vec!["exe".into(), "msi".into(), "msix".into(), "zip".into()],
            site_patterns: vec![],
            download_dir: None,
        },
    ]
}

fn default_queues() -> Vec<DownloadQueue> {
    vec![DownloadQueue {
        name: "main".into(),
        max_concurrent_jobs: 0,
    }]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub max_concurrent_jobs: usize,
    pub default_segments: usize,
    pub speed_limit_kb: u64,
    pub default_download_dir: Option<String>,
    #[serde(default)]
    pub ask_download_dir: bool,
    #[serde(default = "default_categories")]
    pub categories: Vec<DownloadCategory>,
    #[serde(default = "default_queues")]
    pub queues: Vec<DownloadQueue>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_concurrent_jobs: 3,
            default_segments: 8,
            speed_limit_kb: 0,
            default_download_dir: None,
            ask_download_dir: false,
            categories: default_categories(),
            queues: default_queues(),
        }
    }
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn load() -> Config {
    let path = config_path();
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => Config::default(),
    }
}

pub fn save(cfg: &Config) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;
    let json = serde_json::to_string_pretty(cfg)?;
    fs::write(config_path(), json)?;
    Ok(())
}

pub fn effective_download_dir(cfg: &Config) -> PathBuf {
    if let Some(dir) = &cfg.default_download_dir {
        let p = PathBuf::from(dir);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    super::state::default_download_dir()
}

pub fn category_by_name<'a>(cfg: &'a Config, name: &str) -> Option<&'a DownloadCategory> {
    cfg.categories
        .iter()
        .find(|category| category.name.eq_ignore_ascii_case(name))
}

pub fn queue_by_name<'a>(cfg: &'a Config, name: &str) -> Option<&'a DownloadQueue> {
    cfg.queues
        .iter()
        .find(|queue| queue.name.eq_ignore_ascii_case(name))
}

pub fn choose_category(cfg: &Config, file_name: &str, url: &str) -> String {
    let file_path = PathBuf::from(file_name);
    let extension = file_path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase));

    category_by_match(cfg, extension, host.as_deref())
        .map(|category| category.name.clone())
        .unwrap_or_else(|| "General".into())
}

pub fn category_download_dir(cfg: &Config, category: &str) -> Option<PathBuf> {
    category_by_name(cfg, category)
        .and_then(|category| category.download_dir.as_deref())
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

pub fn require_category(cfg: &Config, name: &str) -> Result<String> {
    category_by_name(cfg, name)
        .map(|category| category.name.clone())
        .ok_or_else(|| anyhow!("category '{name}' does not exist"))
}

pub fn require_queue(cfg: &Config, name: &str) -> Result<String> {
    queue_by_name(cfg, name)
        .map(|queue| queue.name.clone())
        .ok_or_else(|| anyhow!("queue '{name}' does not exist"))
}

pub fn queue_limit(cfg: &Config, queue: &str) -> usize {
    queue_by_name(cfg, queue)
        .map(|queue| queue.max_concurrent_jobs)
        .filter(|limit| *limit > 0)
        .unwrap_or(cfg.max_concurrent_jobs)
}

fn category_by_match<'a>(
    cfg: &'a Config,
    extension: &str,
    host: Option<&str>,
) -> Option<&'a DownloadCategory> {
    cfg.categories.iter().find(|category| {
        category
            .extensions
            .iter()
            .any(|candidate| candidate.trim_start_matches('.').eq_ignore_ascii_case(extension))
            || host.is_some_and(|host| {
                category
                    .site_patterns
                    .iter()
                    .any(|pattern| host_matches_pattern(host, pattern))
            })
    })
}

fn host_matches_pattern(host: &str, pattern: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(suffix) => host == suffix || host.ends_with(&format!(".{suffix}")),
        None => host == pattern,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_download_dir_is_used_before_it_exists() {
        let path = PathBuf::from("downloads-created-by-sdm");
        let cfg = Config {
            default_download_dir: Some(path.to_string_lossy().into_owned()),
            ..Config::default()
        };

        assert_eq!(effective_download_dir(&cfg), path);
    }

    #[test]
    fn category_matching_supports_extensions_and_site_wildcards() {
        let mut cfg = Config::default();
        cfg.categories = vec![DownloadCategory {
            name: "Media".into(),
            extensions: vec!["mp4".into()],
            site_patterns: vec!["*.media.example".into()],
            download_dir: None,
        }];

        assert_eq!(choose_category(&cfg, "movie.mp4", "https://example.test/movie.mp4"), "Media");
        assert_eq!(choose_category(&cfg, "file.bin", "https://cdn.media.example/file.bin"), "Media");
        assert_eq!(choose_category(&cfg, "file.bin", "https://example.test/file.bin"), "General");
    }

    #[test]
    fn test_ask_download_dir_default_and_serde() {
        let default_cfg = Config::default();
        assert!(!default_cfg.ask_download_dir);

        let json = r#"{"max_concurrent_jobs":2,"default_segments":4,"speed_limit_kb":0,"default_download_dir":null,"ask_download_dir":true}"#;
        let decoded: Config = serde_json::from_str(json).unwrap();
        assert!(decoded.ask_download_dir);
    }
}
