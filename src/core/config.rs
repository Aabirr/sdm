use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

use super::state::config_dir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub max_concurrent_jobs: usize,
    pub default_segments: usize,
    pub speed_limit_kb: u64,
    pub default_download_dir: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_concurrent_jobs: 3,
            default_segments: 8,
            speed_limit_kb: 0,
            default_download_dir: None,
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
        if p.is_dir() {
            return p;
        }
    }
    super::state::default_download_dir()
}
