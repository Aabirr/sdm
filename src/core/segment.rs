use serde::{Deserialize, Serialize};

pub struct Range {
    pub start: u64,
    pub end: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentState {
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
}

impl SegmentState {
    pub fn size(&self) -> u64 {
        self.end - self.start + 1
    }

    pub fn remaining(&self) -> u64 {
        self.size().saturating_sub(self.downloaded)
    }

    pub fn is_done(&self) -> bool {
        self.downloaded >= self.size()
    }
}

pub fn split(total: u64, n: usize) -> Vec<Range> {
    let n = n.min(total as usize).max(1);
    let base = total / n as u64;
    let extra = total % n as u64;
    let mut ranges = Vec::with_capacity(n);
    let mut start = 0u64;
    for i in 0..n {
        let size = base + if (i as u64) < extra { 1 } else { 0 };
        if size == 0 {
            continue;
        }
        ranges.push(Range {
            start,
            end: start + size - 1,
        });
        start += size;
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_even() {
        let ranges = split(100, 4);
        assert_eq!(ranges.len(), 4);
        assert_eq!(ranges[0].start, 0);
        assert_eq!(ranges[0].end, 24);
        assert_eq!(ranges[3].start, 75);
        assert_eq!(ranges[3].end, 99);
    }

    #[test]
    fn test_split_uneven() {
        let ranges = split(100, 3);
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0].end - ranges[0].start + 1, 34);
        assert_eq!(ranges[1].end - ranges[1].start + 1, 33);
        assert_eq!(ranges[2].end - ranges[2].start + 1, 33);
        let total: u64 = ranges.iter().map(|r| r.end - r.start + 1).sum();
        assert_eq!(total, 100);
    }

    #[test]
    fn test_split_more_segments_than_bytes() {
        let ranges = split(5, 10);
        assert_eq!(ranges.len(), 5);
        for r in &ranges {
            assert_eq!(r.end - r.start + 1, 1);
        }
    }

    #[test]
    fn test_split_single() {
        let ranges = split(1000, 1);
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].start, 0);
        assert_eq!(ranges[0].end, 999);
    }
}
