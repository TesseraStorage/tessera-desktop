//! Enough of an ISO BMFF parser to see whether `moov` sits after `mdat`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxHit {
    pub kind: [u8; 4],
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Mp4Error {
    #[error("truncated box header")]
    Truncated,
}

/// Top-level boxes in `data`. A truncated trailing box is returned as far as
/// the header can be read; the caller decides whether to fetch more.
pub fn top_level_boxes(data: &[u8]) -> Result<Vec<BoxHit>, Mp4Error> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + 8 <= data.len() {
        let size32 = u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap());
        let mut kind = [0u8; 4];
        kind.copy_from_slice(&data[offset + 4..offset + 8]);
        let (header, size) = if size32 == 1 {
            if offset + 16 > data.len() {
                return Err(Mp4Error::Truncated);
            }
            let size = u64::from_be_bytes(data[offset + 8..offset + 16].try_into().unwrap());
            (16u64, size)
        } else if size32 == 0 {
            (8u64, (data.len() - offset) as u64)
        } else {
            (8u64, size32 as u64)
        };
        if size < header {
            return Err(Mp4Error::Truncated);
        }
        out.push(BoxHit {
            kind,
            offset: offset as u64,
            size,
        });
        let next = offset as u64 + size;
        if next > data.len() as u64 {
            break;
        }
        offset = next as usize;
    }
    Ok(out)
}

pub fn moov_follows_mdat(data: &[u8]) -> bool {
    let Ok(boxes) = top_level_boxes(data) else {
        return false;
    };
    let moov = boxes.iter().find(|b| &b.kind == b"moov");
    let mdat = boxes.iter().find(|b| &b.kind == b"mdat");
    match (moov, mdat) {
        (Some(moov), Some(mdat)) => moov.offset > mdat.offset,
        _ => false,
    }
}

/// Duration from the first `mvhd` atom, in seconds.
pub fn media_duration_seconds(data: &[u8]) -> Option<f64> {
    let idx = data.windows(4).position(|window| window == b"mvhd")?;
    let version = *data.get(idx + 4)?;
    let (timescale, duration) = if version == 0 {
        let timescale = u32::from_be_bytes(data.get(idx + 16..idx + 20)?.try_into().ok()?);
        let duration = u32::from_be_bytes(data.get(idx + 20..idx + 24)?.try_into().ok()?) as u64;
        (timescale, duration)
    } else {
        let timescale = u32::from_be_bytes(data.get(idx + 24..idx + 28)?.try_into().ok()?);
        let duration = u64::from_be_bytes(data.get(idx + 28..idx + 36)?.try_into().ok()?);
        (timescale, duration)
    };
    if timescale == 0 {
        return None;
    }
    Some(duration as f64 / f64::from(timescale))
}

/// File offset where `moov` ends, when its header is in `data` but its body is not.
pub fn truncated_moov_end(data: &[u8]) -> Option<u64> {
    let moov = top_level_boxes(data)
        .ok()?
        .into_iter()
        .find(|b| &b.kind == b"moov")?;
    let end = moov.offset.checked_add(moov.size)?;
    if end > data.len() as u64 {
        Some(end)
    } else {
        None
    }
}

pub fn contains_box(data: &[u8], kind: &[u8; 4]) -> bool {
    top_level_boxes(data)
        .map(|boxes| boxes.iter().any(|b| &b.kind == kind))
        .unwrap_or(false)
}

/// A file whose `moov` atom already sits before `mdat`. The player can read it as stored.
pub fn starts_fast(head: &[u8]) -> bool {
    let Ok(boxes) = top_level_boxes(head) else {
        return false;
    };
    let Some(moov) = boxes
        .iter()
        .find(|b| &b.kind == b"moov" && b.offset + b.size <= head.len() as u64)
    else {
        return false;
    };
    match boxes.iter().find(|b| &b.kind == b"mdat") {
        Some(mdat) => moov.offset < mdat.offset,
        None => true,
    }
}

/// Virtual layout that presents `[header][moov][mdat…]` without rewriting the object.
///
/// `moov` at the end forces WebKit to wait, and a full remux reads the file.
/// This map serves the relocated `moov` from memory and translates later range
/// requests back to the original bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastStart {
    pub virtual_len: u64,
    head_end: u64,
    moov: Vec<u8>,
    body_start: u64,
    body_end: u64,
    after: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastPiece {
    Original { start: u64, end: u64 },
    Moov { offset: usize, len: usize },
}

impl FastStart {
    pub fn moov(&self) -> &[u8] {
        &self.moov
    }

    /// End of the relocated header (`ftyp` plus `moov`) in the virtual file.
    pub fn header_end(&self) -> u64 {
        self.head_end + self.moov.len() as u64
    }

    pub fn pieces(&self, start: u64, end: u64) -> Vec<FastPiece> {
        let end = end.min(self.virtual_len);
        if start >= end {
            return Vec::new();
        }
        let moov_len = self.moov.len() as u64;
        let body_len = self.body_end.saturating_sub(self.body_start);
        let regions = [
            (0u64, self.head_end, Region::Head),
            (self.head_end, self.head_end + moov_len, Region::Moov),
            (
                self.head_end + moov_len,
                self.head_end + moov_len + body_len,
                Region::Body,
            ),
            (
                self.head_end + moov_len + body_len,
                self.virtual_len,
                Region::After,
            ),
        ];
        let mut out = Vec::new();
        for (region_start, region_end, kind) in regions {
            let from = start.max(region_start);
            let to = end.min(region_end);
            if from >= to {
                continue;
            }
            let piece = match kind {
                Region::Head => FastPiece::Original { start: from, end: to },
                Region::Moov => FastPiece::Moov {
                    offset: (from - self.head_end) as usize,
                    len: (to - from) as usize,
                },
                Region::Body => {
                    let origin = self.body_start + (from - (self.head_end + moov_len));
                    FastPiece::Original {
                        start: origin,
                        end: origin + (to - from),
                    }
                }
                Region::After => {
                    let region = self.head_end + moov_len + body_len;
                    let origin = self.after + (from - region);
                    FastPiece::Original {
                        start: origin,
                        end: origin + (to - from),
                    }
                }
            };
            out.push(piece);
        }
        out
    }
}

#[derive(Clone, Copy)]
enum Region {
    Head,
    Moov,
    Body,
    After,
}

/// Build a fast-start map when `tail` contains a complete `moov` atom.
///
/// `head` is the start of the file (enough to see `ftyp` and the start of
/// `mdat`). `tail_off` is the file offset of `tail[0]`. Returns `None` when
/// the atom is not fully inside `tail` or its chunk offsets cannot be patched.
pub fn faststart_from_tail(
    file_len: u64,
    head: &[u8],
    tail_off: u64,
    tail: &[u8],
) -> Option<FastStart> {
    if file_len == 0 || starts_fast(head) {
        return None;
    }
    let (moov_off, moov_size) = find_moov(tail, tail_off, file_len)?;
    if moov_off < tail_off || moov_off + moov_size > tail_off + tail.len() as u64 {
        return None;
    }
    let local = (moov_off - tail_off) as usize;
    let mut moov = tail[local..local + moov_size as usize].to_vec();
    let head_end = insert_point(head).unwrap_or(0);
    if head_end > moov_off {
        return None;
    }
    patch_moov(&mut moov, moov_size)?;
    Some(FastStart {
        virtual_len: file_len,
        head_end,
        moov,
        body_start: head_end,
        body_end: moov_off,
        after: moov_off + moov_size,
    })
}

fn insert_point(head: &[u8]) -> Option<u64> {
    let boxes = top_level_boxes(head).ok()?;
    if let Some(mdat) = boxes.iter().find(|b| &b.kind == b"mdat") {
        return Some(mdat.offset);
    }
    let mut end = 0u64;
    for b in &boxes {
        if b.offset + b.size <= head.len() as u64 {
            end = b.offset + b.size;
        }
    }
    Some(end)
}

/// A `moov` box that ends at `file_len` and is fully inside `tail`.
fn find_moov(tail: &[u8], tail_off: u64, file_len: u64) -> Option<(u64, u64)> {
    let mut index = 0usize;
    let mut found = None;
    while index + 4 <= tail.len() {
        let Some(rel) = tail[index..].windows(4).position(|w| w == b"moov") else {
            break;
        };
        let at = index + rel;
        if at >= 4 {
            let size32 = u32::from_be_bytes(tail[at - 4..at].try_into().ok()?);
            let (header, size) = if size32 == 1 {
                if at + 12 > tail.len() {
                    index = at + 4;
                    continue;
                }
                let size = u64::from_be_bytes(tail[at + 4..at + 12].try_into().ok()?);
                (16u64, size)
            } else if size32 > 8 {
                (8u64, size32 as u64)
            } else {
                index = at + 4;
                continue;
            };
            let start = tail_off + at as u64 - 4;
            if size >= header && start + size == file_len && start >= tail_off {
                let local_end = (start - tail_off) + size;
                if local_end <= tail.len() as u64 {
                    found = Some((start, size));
                }
            }
        }
        index = at + 4;
    }
    found
}

const CONTAINERS: [[u8; 4]; 8] = [
    *b"moov", *b"trak", *b"mdia", *b"minf", *b"stbl", *b"edts", *b"udta", *b"mvex",
];

fn patch_moov(moov: &mut [u8], delta: u64) -> Option<()> {
    patch_container(moov, delta)
}

fn patch_container(container: &mut [u8], delta: u64) -> Option<()> {
    let mut offset = header_len(container)?;
    while offset + 8 <= container.len() {
        let (header, size) = box_at(container, offset)?;
        let size = usize::try_from(size).ok()?;
        if size < header || offset + size > container.len() {
            return None;
        }
        let mut kind = [0u8; 4];
        kind.copy_from_slice(&container[offset + 4..offset + 8]);
        if &kind == b"cmov" {
            return None;
        }
        if &kind == b"stco" {
            patch_stco(&mut container[offset..offset + size], delta)?;
        } else if &kind == b"co64" {
            patch_co64(&mut container[offset..offset + size], delta)?;
        } else if CONTAINERS.iter().any(|name| *name == kind) {
            patch_container(&mut container[offset..offset + size], delta)?;
        }
        offset += size;
    }
    Some(())
}

fn header_len(data: &[u8]) -> Option<usize> {
    let (header, _) = box_at(data, 0)?;
    Some(header)
}

fn box_at(data: &[u8], offset: usize) -> Option<(usize, u64)> {
    if offset + 8 > data.len() {
        return None;
    }
    let size32 = u32::from_be_bytes(data[offset..offset + 4].try_into().ok()?);
    if size32 == 1 {
        if offset + 16 > data.len() {
            return None;
        }
        let size = u64::from_be_bytes(data[offset + 8..offset + 16].try_into().ok()?);
        Some((16, size))
    } else if size32 >= 8 {
        Some((8, size32 as u64))
    } else {
        None
    }
}

fn patch_stco(data: &mut [u8], delta: u64) -> Option<()> {
    let header = header_len(data)?;
    if data.len() < header + 8 {
        return None;
    }
    let count = u32::from_be_bytes(data[header + 4..header + 8].try_into().ok()?) as usize;
    let entries = header + 8;
    if data.len() < entries + count * 4 {
        return None;
    }
    for index in 0..count {
        let at = entries + index * 4;
        let value = u32::from_be_bytes(data[at..at + 4].try_into().ok()?) as u64;
        let next = value.checked_add(delta)?;
        let next = u32::try_from(next).ok()?;
        data[at..at + 4].copy_from_slice(&next.to_be_bytes());
    }
    Some(())
}

fn patch_co64(data: &mut [u8], delta: u64) -> Option<()> {
    let header = header_len(data)?;
    if data.len() < header + 8 {
        return None;
    }
    let count = u32::from_be_bytes(data[header + 4..header + 8].try_into().ok()?) as usize;
    let entries = header + 8;
    if data.len() < entries + count * 8 {
        return None;
    }
    for index in 0..count {
        let at = entries + index * 8;
        let value = u64::from_be_bytes(data[at..at + 8].try_into().ok()?);
        let next = value.checked_add(delta)?;
        data[at..at + 8].copy_from_slice(&next.to_be_bytes());
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = (8 + payload.len()) as u32;
        let mut out = size.to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn detects_moov_after_mdat() {
        let mut fast = bx(b"ftyp", b"isom");
        fast.extend(bx(b"moov", b"head"));
        fast.extend(bx(b"mdat", &[0u8; 32]));
        assert!(!moov_follows_mdat(&fast));

        let mut slow = bx(b"ftyp", b"isom");
        slow.extend(bx(b"mdat", &[0u8; 32]));
        slow.extend(bx(b"moov", b"tail"));
        assert!(moov_follows_mdat(&slow));
        assert!(contains_box(&slow[slow.len() - 16..], b"moov") || contains_box(&slow, b"moov"));
    }

    #[test]
    fn reads_mvhd_duration() {
        let mut payload = vec![0u8; 24];
        payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
        payload[16..20].copy_from_slice(&120_000u32.to_be_bytes());
        let bytes = bx(b"mvhd", &payload);
        let seconds = media_duration_seconds(&bytes).unwrap();
        assert!((seconds - 120.0).abs() < 0.001);
    }

    fn stco(offset: u32) -> Vec<u8> {
        let mut payload = vec![0u8; 8];
        payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        payload.extend_from_slice(&offset.to_be_bytes());
        bx(b"stco", &payload)
    }

    #[test]
    fn relocates_a_trailing_moov_and_shifts_chunk_offsets() {
        let mut file = bx(b"ftyp", b"isom");
        let payload_at = file.len() + 8;
        file.extend(bx(b"mdat", &[9u8; 40]));
        let stbl = bx(b"stbl", &stco(payload_at as u32));
        let moov = bx(b"moov", &stbl);
        file.extend(&moov);
        assert!(!starts_fast(&file[..12]));
        let layout = faststart_from_tail(file.len() as u64, &file[..32], 0, &file).unwrap();
        assert_eq!(layout.virtual_len, file.len() as u64);
        let moov_len = moov.len() as u64;
        let pieces = layout.pieces(0, 12 + moov_len);
        assert!(matches!(pieces[0], FastPiece::Original { start: 0, end: 12 }));
        let FastPiece::Moov { offset, len } = pieces[1] else {
            panic!("expected the relocated moov");
        };
        assert_eq!(offset, 0);
        let moved = &layout.moov()[offset..offset + len];
        assert_eq!(&moved[4..8], b"moov");
        let shifted = u32::from_be_bytes(moved[moved.len() - 4..].try_into().unwrap());
        assert_eq!(shifted as u64, payload_at as u64 + moov_len);
        let body = layout.pieces(12 + moov_len, 12 + moov_len + 8);
        assert_eq!(
            body,
            vec![FastPiece::Original {
                start: 12,
                end: 20
            }]
        );
    }

    #[test]
    fn ignores_a_moov_that_is_already_first() {
        let mut file = bx(b"ftyp", b"isom");
        file.extend(bx(b"moov", b"head"));
        file.extend(bx(b"mdat", &[1u8; 8]));
        assert!(starts_fast(&file));
        assert!(faststart_from_tail(file.len() as u64, &file, 0, &file).is_none());
    }
}
