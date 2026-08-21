use anyhow::Result;
use arboard::Clipboard;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

pub struct ClipboardWatcher {
    last_text: String,
    seen_urls: Vec<String>,
}

impl ClipboardWatcher {
    pub fn new() -> Result<Self> {
        Ok(Self {
            last_text: String::new(),
            seen_urls: Vec::new(),
        })
    }

    pub fn poll(&mut self) -> Result<Option<String>> {
        let mut clipboard = Clipboard::new()?;
        let text = clipboard.get_text().unwrap_or_default();

        if text == self.last_text {
            return Ok(None);
        }
        self.last_text = text.clone();

        let url = extract_url(&text)?;
        if let Some(u) = url {
            if self.seen_urls.contains(&u) {
                return Ok(None);
            }
            self.seen_urls.push(u.clone());
            if self.seen_urls.len() > 100 {
                self.seen_urls.remove(0);
            }
            return Ok(Some(u));
        }

        Ok(None)
    }

    pub fn load_seen_urls(&mut self, registry: &crate::core::state::Registry) {
        self.seen_urls = registry.jobs.iter().map(|j| j.url.clone()).collect();
    }
}

fn extract_url(text: &str) -> Result<Option<String>> {
    let text = text.trim();
    if text.starts_with("http://") || text.starts_with("https://") {
        if let Ok(url) = reqwest::Url::parse(text) {
            return Ok(Some(url.as_str().to_owned()));
        }
    }

    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("http://") || line.starts_with("https://") {
            if let Ok(url) = reqwest::Url::parse(line) {
                return Ok(Some(url.as_str().to_owned()));
            }
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_url_simple() {
        let result = extract_url("https://example.com/file.zip").unwrap();
        assert_eq!(result, Some("https://example.com/file.zip".to_string()));
    }

    #[test]
    fn test_extract_url_with_whitespace() {
        let result = extract_url("  https://example.com/file.zip  ").unwrap();
        assert_eq!(result, Some("https://example.com/file.zip".to_string()));
    }

    #[test]
    fn test_extract_url_multiline() {
        let text = "some text\nhttps://example.com/file.zip\nmore text";
        let result = extract_url(text).unwrap();
        assert_eq!(result, Some("https://example.com/file.zip".to_string()));
    }

    #[test]
    fn test_extract_url_no_url() {
        let result = extract_url("just some text").unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn test_extract_url_invalid() {
        let result = extract_url("https://").unwrap();
        assert_eq!(result, None);
    }
}

pub fn watch_loop(
    mut on_url: impl FnMut(&str) -> Result<()>,
    abort: Arc<AtomicBool>,
) -> Result<()> {
    let mut watcher = ClipboardWatcher::new()?;
    let registry = crate::core::state::load_registry();
    watcher.load_seen_urls(&registry);

    println!("watching clipboard for URLs (Ctrl+C to stop)...");

    while !abort.load(Ordering::SeqCst) {
        match watcher.poll() {
            Ok(Some(url)) => {
                println!("detected URL: {}", url);
                if let Err(e) = on_url(&url) {
                    eprintln!("failed to add {}: {}", url, e);
                }
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("clipboard error: {}", e);
            }
        }
        thread::sleep(Duration::from_secs(1));
    }

    println!("stopped watching");
    Ok(())
}
