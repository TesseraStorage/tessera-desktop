//! HTTP Range parsing and slab alignment.
//!
//! A Tessera object is an ordered sequence of slabs, about 40 MiB each.
//! A byte range is answered from the slabs that cover it. An open-ended
//! range is clamped to the slab that contains its start so one response
//! does not pull the rest of the file.

use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

impl ByteRange {
    pub fn len(self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RangeError {
    #[error("unsatisfiable range")]
    Unsatisfiable,
    #[error("malformed range")]
    Malformed,
}

/// Exclusive end offset of each slab, in order.
pub fn bounds_from_lengths(lengths: &[u64]) -> Vec<u64> {
    let mut acc = 0u64;
    let mut out = Vec::with_capacity(lengths.len());
    for len in lengths {
        acc = acc.saturating_add(*len);
        out.push(acc);
    }
    out
}

pub fn bounds_for_len(len: u64, slab: u64) -> Vec<u64> {
    if len == 0 {
        return Vec::new();
    }
    let slab = slab.max(1);
    let mut out = Vec::new();
    let mut acc = 0u64;
    while acc < len {
        acc = (acc + slab).min(len);
        out.push(acc);
    }
    out
}

pub fn slab_index(bounds: &[u64], offset: u64) -> Option<usize> {
    if bounds.is_empty() || offset >= *bounds.last().unwrap_or(&0) {
        return None;
    }
    Some(bounds.partition_point(|end| *end <= offset))
}

pub fn slab_span(bounds: &[u64], index: usize) -> Option<ByteRange> {
    let end = *bounds.get(index)?;
    let start = if index == 0 { 0 } else { bounds[index - 1] };
    Some(ByteRange { start, end })
}

/// Slabs that overlap `[start, end)`.
pub fn covering_slabs(bounds: &[u64], range: ByteRange) -> Range<usize> {
    if range.is_empty() || bounds.is_empty() {
        return 0..0;
    }
    let start = slab_index(bounds, range.start).unwrap_or(0);
    let last_byte = range.end.saturating_sub(1);
    let end = slab_index(bounds, last_byte)
        .map(|i| i + 1)
        .unwrap_or(bounds.len());
    start..end.max(start)
}

pub fn parse_range_header(header: &str, total: u64) -> Result<ByteRange, RangeError> {
    let header = header.trim();
    let rest = header.strip_prefix("bytes=").ok_or(RangeError::Malformed)?;
    // A single range. Additional ranges are ignored.
    let spec = rest.split(',').next().unwrap_or("").trim();
    if let Some(suffix) = spec.strip_prefix('-') {
        let n: u64 = suffix.parse().map_err(|_| RangeError::Malformed)?;
        if n == 0 || total == 0 {
            return Err(RangeError::Unsatisfiable);
        }
        let n = n.min(total);
        return Ok(ByteRange {
            start: total - n,
            end: total,
        });
    }
    let (start_s, end_s) = spec.split_once('-').ok_or(RangeError::Malformed)?;
    let start: u64 = start_s.parse().map_err(|_| RangeError::Malformed)?;
    if start >= total && total > 0 {
        return Err(RangeError::Unsatisfiable);
    }
    if total == 0 {
        return Err(RangeError::Unsatisfiable);
    }
    let end = if end_s.is_empty() {
        total
    } else {
        let inclusive: u64 = end_s.parse().map_err(|_| RangeError::Malformed)?;
        inclusive.saturating_add(1).min(total)
    };
    if start >= end {
        return Err(RangeError::Unsatisfiable);
    }
    Ok(ByteRange { start, end })
}

/// Exact when the request fits in one slab. Otherwise stop at the end of the
/// slab that contains `start`, so an open `bytes=0-` does not download the file.
pub fn response_window(bounds: &[u64], requested: ByteRange) -> ByteRange {
    let Some(index) = slab_index(bounds, requested.start) else {
        return requested;
    };
    let span = slab_span(bounds, index).unwrap_or(requested);
    let len = requested.len();
    let mut window = if len <= span.len() {
        requested
    } else {
        ByteRange {
            start: requested.start,
            end: requested.end.min(span.end),
        }
    };
    // A playback window does not need the rest of a 40 MiB slab.
    const CAP: u64 = 2 * 1024 * 1024;
    if window.len() > CAP {
        window.end = window.start + CAP;
    }
    window
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_rejects_ranges() {
        assert_eq!(
            parse_range_header("bytes=0-9", 100).unwrap(),
            ByteRange { start: 0, end: 10 }
        );
        assert_eq!(
            parse_range_header("bytes=10-", 100).unwrap(),
            ByteRange {
                start: 10,
                end: 100
            }
        );
        assert_eq!(
            parse_range_header("bytes=-5", 100).unwrap(),
            ByteRange {
                start: 95,
                end: 100
            }
        );
        assert!(parse_range_header("bytes=100-110", 100).is_err());
        assert!(parse_range_header("items=0-1", 100).is_err());
    }

    #[test]
    fn covering_and_clamp_follow_slab_boundaries() {
        let bounds = bounds_from_lengths(&[100, 100]);
        assert_eq!(
            covering_slabs(
                &bounds,
                ByteRange {
                    start: 90,
                    end: 110
                }
            ),
            0..2
        );
        assert_eq!(
            response_window(&bounds, ByteRange { start: 10, end: 20 }),
            ByteRange { start: 10, end: 20 }
        );
        assert_eq!(
            response_window(
                &bounds,
                ByteRange {
                    start: 10,
                    end: 200
                }
            ),
            ByteRange {
                start: 10,
                end: 100
            }
        );
        assert_eq!(
            response_window(
                &bounds,
                ByteRange {
                    start: 150,
                    end: 180
                }
            ),
            ByteRange {
                start: 150,
                end: 180
            }
        );
        // A short suffix that crosses a boundary is kept whole.
        assert_eq!(
            response_window(
                &bounds,
                ByteRange {
                    start: 90,
                    end: 140
                }
            ),
            ByteRange {
                start: 90,
                end: 140
            }
        );
    }

    #[test]
    fn forty_mebibyte_slab_map() {
        let bounds = bounds_for_len(crate::paths::SLAB_BYTES + 10, crate::paths::SLAB_BYTES);
        assert_eq!(bounds.len(), 2);
        assert_eq!(slab_index(&bounds, 0), Some(0));
        assert_eq!(slab_index(&bounds, crate::paths::SLAB_BYTES), Some(1));
        assert_eq!(slab_index(&bounds, crate::paths::SLAB_BYTES + 10), None);
    }
}
