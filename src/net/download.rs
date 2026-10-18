use anyhow::{bail, Context, Result};
use indicatif::ProgressBar;
use percent_encoding::percent_decode_str;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, ETAG, LAST_MODIFIED};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::core::segment::Range;
use crate::core::state;
use crate::core::throttle::Throttle;

pub struct Probe {
    pub content_length: Option<u64>,
    pub content_disposition: Option<String>,
    pub final_url: String,
    pub supports_ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

pub struct DownloadResult {
    pub bytes: u64,
    pub file_path: PathBuf,
    pub completed: bool,
}

fn build_client() -> Result<Client> {
    Ok(Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .user_agent("sdm/0.1")
        .build()?)
}

pub fn probe(url: &str) -> Result<Probe> {
    let client = build_client()?;
    let resp = client.head(url).send();
    let resp = match resp {
        Ok(r) if r.status().is_success() || r.status().is_redirection() => r,
        _ => client.get(url).send()?,
    };
    let status = resp.status();
    if !status.is_success() {
        bail!("HTTP {}", status);
    }
    let headers = resp.headers();
    let content_length = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    let content_disposition = headers
        .get(CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let supports_ranges = headers
        .get(ACCEPT_RANGES)
        .map(|v| v.as_bytes().eq_ignore_ascii_case(b"bytes"))
        .unwrap_or(false);
    let etag = headers
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let last_modified = headers
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    Ok(Probe {
        content_length,
        content_disposition,
        final_url: resp.url().as_str().to_owned(),
        supports_ranges,
        etag,
        last_modified,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationResult {
    Unchanged,
    Changed,
    Unknown,
}

pub fn probe_validate(
    url: &str,
    stored_etag: Option<&str>,
    stored_last_modified: Option<&str>,
) -> Result<(Probe, ValidationResult)> {
    let client = build_client()?;
    let resp = client.head(url).send()?;
    let status = resp.status();
    if !status.is_success() {
        bail!("HTTP {}", status);
    }
    let headers = resp.headers();
    let content_length = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    let content_disposition = headers
        .get(CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let supports_ranges = headers
        .get(ACCEPT_RANGES)
        .map(|v| v.as_bytes().eq_ignore_ascii_case(b"bytes"))
        .unwrap_or(false);
    let etag = headers
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let last_modified = headers
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let validation = if let (Some(stored), Some(current)) = (stored_etag, etag.as_deref()) {
        if stored == current {
            ValidationResult::Unchanged
        } else {
            ValidationResult::Changed
        }
    } else if let (Some(stored), Some(current)) = (stored_last_modified, last_modified.as_deref()) {
        if stored == current {
            ValidationResult::Unchanged
        } else {
            ValidationResult::Changed
        }
    } else {
        ValidationResult::Unknown
    };

    Ok((
        Probe {
            content_length,
            content_disposition,
            final_url: resp.url().as_str().to_owned(),
            supports_ranges,
            etag,
            last_modified,
        },
        validation,
    ))
}

pub fn download(
    url: &str,
    dest: &Path,
    abort: &AtomicBool,
    throttle: &Throttle,
    mut progress: impl FnMut(u64, Option<u64>) -> bool,
) -> Result<DownloadResult> {
    let client = build_client()?;
    let mut resp = client
        .get(url)
        .send()
        .with_context(|| format!("start download request for {url}"))?;
    let status = resp.status();
    if !status.is_success() {
        bail!("HTTP {}", status);
    }
    let total = resp.content_length();

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create download directory {}", parent.display()))?;
    }
    let part = state::part_path(dest);
    let mut file = fs::File::create(&part)
        .with_context(|| format!("create partial download {}", part.display()))?;

    let mut buf = vec![0u8; 128 * 1024];
    let mut downloaded: u64 = 0;
    loop {
        let n = match resp.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return Err(e).context("read download response"),
        };
        throttle.wait(n as u64);
        file.write_all(&buf[..n])
            .with_context(|| format!("write partial download {}", part.display()))?;
        downloaded += n as u64;
        if !progress(downloaded, total) {
            break;
        }
    }
    file.flush()
        .with_context(|| format!("flush partial download {}", part.display()))?;
    drop(file);

    let interrupted = abort.load(Ordering::SeqCst)
        || total.map(|t| downloaded < t).unwrap_or(false);
    if !interrupted {
        fs::rename(&part, dest)
            .with_context(|| format!("finalize download as {}", dest.display()))?;
        Ok(DownloadResult {
            bytes: downloaded,
            file_path: dest.to_path_buf(),
            completed: true,
        })
    } else {
        Ok(DownloadResult {
            bytes: downloaded,
            file_path: part,
            completed: false,
        })
    }
}

pub fn resolve_filename(probe: &Probe, original_url: &str) -> String {
    if let Some(name) = parse_content_disposition_filename(probe.content_disposition.as_deref()) {
        if !name.is_empty() {
            return name;
        }
    }
    url_basename(&probe.final_url)
        .or_else(|| url_basename(original_url))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "download".to_owned())
}

fn url_basename(u: &str) -> Option<String> {
    let url = reqwest::Url::parse(u).ok()?;
    let last = url.path_segments()?.last()?;
    let decoded = percent_decode_str(last).decode_utf8_lossy().into_owned();
    if decoded.is_empty() {
        None
    } else {
        Some(decoded)
    }
}

fn parse_content_disposition_filename(header: Option<&str>) -> Option<String> {
    let h = header?;
    for part in h.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("filename*=") {
            if let Some(idx) = rest.find("''") {
                let value = &rest[idx + 2..];
                let decoded = percent_decode_str(value).decode_utf8_lossy().into_owned();
                if !decoded.is_empty() {
                    return Some(decoded);
                }
            }
        }
    }
    for part in h.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("filename=") {
            let mut v = rest.trim();
            if v.starts_with('"') && v.ends_with('"') && v.len() >= 2 {
                v = &v[1..v.len() - 1];
            }
            let decoded = percent_decode_str(v).decode_utf8_lossy().into_owned();
            if !decoded.is_empty() {
                return Some(decoded);
            }
        }
    }
    None
}

pub fn unique_path(p: &Path) -> PathBuf {
    let exists_or_part = |p: &Path| p.exists() || state::part_path(p).exists();
    if !exists_or_part(p) {
        return p.to_path_buf();
    }
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = p.extension().map(|s| s.to_string_lossy().into_owned());
    let parent = p.parent().unwrap_or_else(|| Path::new(""));
    for i in 1.. {
        let name = match ext.as_deref() {
            Some(e) => format!("{stem}-{i}.{e}"),
            None => format!("{stem}-{i}"),
        };
        let candidate = parent.join(&name);
        if !exists_or_part(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_content_disposition_simple() {
        let header = r#"attachment; filename="test.zip""#;
        let result = parse_content_disposition_filename(Some(header));
        assert_eq!(result, Some("test.zip".to_string()));
    }

    #[test]
    fn test_parse_content_disposition_no_quotes() {
        let header = "attachment; filename=test.zip";
        let result = parse_content_disposition_filename(Some(header));
        assert_eq!(result, Some("test.zip".to_string()));
    }

    #[test]
    fn test_parse_content_disposition_rfc5987() {
        let header = r#"attachment; filename*=UTF-8''t%C3%A4st.zip"#;
        let result = parse_content_disposition_filename(Some(header));
        assert_eq!(result, Some("täst.zip".to_string()));
    }

    #[test]
    fn test_parse_content_disposition_none() {
        let result = parse_content_disposition_filename(None);
        assert_eq!(result, None);
    }

    #[test]
    fn test_url_basename_simple() {
        let result = url_basename("https://example.com/path/file.zip");
        assert_eq!(result, Some("file.zip".to_string()));
    }

    #[test]
    fn test_url_basename_encoded() {
        let result = url_basename("https://example.com/path/my%20file.zip");
        assert_eq!(result, Some("my file.zip".to_string()));
    }

    #[test]
    fn test_url_basename_no_path() {
        let result = url_basename("https://example.com/");
        assert_eq!(result, None);
    }
}

pub fn download_segment(
    url: &str,
    range: Range,
    part_path: &Path,
    bar: &ProgressBar,
    abort: &AtomicBool,
    throttle: &Throttle,
    on_bytes: impl Fn(u64),
) -> Result<u64> {
    let client = Client::builder()
        .user_agent("sdm/0.1")
        .connect_timeout(Duration::from_secs(15))
        .build()?;
    let mut resp = client
        .get(url)
        .header("Range", format!("bytes={}-{}", range.start, range.end))
        .send()?;
    let status = resp.status();
    if status.as_u16() != 206 {
        bail!("expected 206 Partial Content, got {status}");
    }

    let mut file = fs::OpenOptions::new().write(true).open(part_path)?;
    file.seek(SeekFrom::Start(range.start))?;

    let mut buf = vec![0u8; 64 * 1024];
    let mut downloaded = 0u64;
    let expected = range.end - range.start + 1;

    loop {
        if abort.load(Ordering::Relaxed) {
            return Ok(downloaded);
        }
        let n = match resp.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return Err(e.into()),
        };
        throttle.wait(n as u64);
        file.write_all(&buf[..n])?;
        downloaded += n as u64;
        bar.inc(n as u64);
        on_bytes(n as u64);
    }

    if downloaded < expected {
        bail!("incomplete segment: got {downloaded}/{expected} bytes");
    }
    Ok(downloaded)
}
