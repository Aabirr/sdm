use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            JobStatus::Queued => "queued",
            JobStatus::Downloading => "downloading",
            JobStatus::Paused => "paused",
            JobStatus::Completed => "completed",
            JobStatus::Failed => "failed",
            JobStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadJob {
    pub id: u64,
    pub url: String,
    pub file_name: String,
    pub dest_dir: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default = "default_queue")]
    pub queue: String,
    pub total_bytes: Option<u64>,
    pub downloaded_bytes: u64,
    pub status: JobStatus,
    pub error: Option<String>,
    pub created_at: u64,
    pub finished_at: Option<u64>,
    #[serde(default)]
    pub last_try_at: Option<u64>,
}

fn default_category() -> String {
    "General".into()
}

fn default_queue() -> String {
    "main".into()
}
