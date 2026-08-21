use indicatif::{ProgressBar, ProgressStyle};

pub fn progress_bar(total: Option<u64>, label: &str) -> ProgressBar {
    let pb = match total {
        Some(t) if t > 0 => ProgressBar::new(t),
        _ => ProgressBar::new_spinner(),
    };
    pb.set_prefix(label.to_owned());
    pb.set_style(
        ProgressStyle::with_template(
            "{prefix:>16} [{bar:40.cyan/blue}] {bytes}/{total_bytes} {bytes_per_sec} ETA {eta}",
        )
        .unwrap(),
    );
    pb
}

pub fn human_bytes(b: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    for u in UNITS {
        if v < 1024.0 || *u == *UNITS.last().unwrap() {
            return if v < 10.0 {
                format!("{:.2} {}", v, u)
            } else if v < 100.0 {
                format!("{:.1} {}", v, u)
            } else {
                format!("{:.0} {}", v, u)
            };
        }
        v /= 1024.0;
    }
    format!("{b} B")
}
