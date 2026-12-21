//! Group small files so a multi-file upload can share 40 MB blocks.
//!
//! A single file, or a file that already fills a block, stays on the ordinary
//! upload path. Two or more smaller files are packed in batches of about 40 MB
//! so progress moves in steps and an interrupted run can resume after the last
//! finished batch.

use crate::paths::SLAB_BYTES;

/// One planned upload. `Packed` is used only when two or more small files
/// share a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadBatch {
    Single(usize),
    Packed(Vec<usize>),
}

/// Plan upload batches for `sizes`, in the same order as the input.
///
/// `sizes` are file lengths in bytes. A length of 0 is treated as a small file.
pub fn plan_upload_batches(sizes: &[u64]) -> Vec<UploadBatch> {
    if sizes.len() < 2 {
        return sizes
            .iter()
            .enumerate()
            .map(|(index, _)| UploadBatch::Single(index))
            .collect();
    }

    let mut batches = Vec::new();
    let mut small: Vec<usize> = Vec::new();
    let mut small_bytes = 0u64;

    let flush_small = |batches: &mut Vec<UploadBatch>, small: &mut Vec<usize>, small_bytes: &mut u64| {
        if small.is_empty() {
            return;
        }
        if small.len() == 1 {
            batches.push(UploadBatch::Single(small[0]));
        } else {
            batches.push(UploadBatch::Packed(std::mem::take(small)));
        }
        small.clear();
        *small_bytes = 0;
    };

    for (index, size) in sizes.iter().copied().enumerate() {
        if size >= SLAB_BYTES {
            flush_small(&mut batches, &mut small, &mut small_bytes);
            batches.push(UploadBatch::Single(index));
            continue;
        }
        if !small.is_empty() && small_bytes.saturating_add(size) > SLAB_BYTES {
            flush_small(&mut batches, &mut small, &mut small_bytes);
        }
        small.push(index);
        small_bytes = small_bytes.saturating_add(size);
    }
    flush_small(&mut batches, &mut small, &mut small_bytes);
    batches
}

/// True when this file is small enough to share a block with others.
pub fn is_packable(size: u64) -> bool {
    size < SLAB_BYTES
}

/// Plan rewrite batches for Optimize storage.
///
/// Large files keep their own packed stream, and small files fill the unused
/// tail of that stream before leftover small files share later batches.
pub fn plan_optimize_batches(sizes: &[u64]) -> Vec<UploadBatch> {
    if sizes.len() < 2 {
        return sizes
            .iter()
            .enumerate()
            .map(|(index, _)| UploadBatch::Single(index))
            .collect();
    }
    let mut used = vec![false; sizes.len()];
    let mut batches = Vec::new();
    for (index, size) in sizes.iter().copied().enumerate() {
        if size < SLAB_BYTES {
            continue;
        }
        used[index] = true;
        let mut group = vec![index];
        let mut filled = size;
        for (small_index, small) in sizes.iter().copied().enumerate() {
            if used[small_index] || small >= SLAB_BYTES {
                continue;
            }
            let room = match filled % SLAB_BYTES {
                0 => 0,
                rem => SLAB_BYTES - rem,
            };
            if room == 0 || small > room {
                continue;
            }
            used[small_index] = true;
            group.push(small_index);
            filled = filled.saturating_add(small);
        }
        if group.len() == 1 {
            batches.push(UploadBatch::Single(index));
        } else {
            batches.push(UploadBatch::Packed(group));
        }
    }
    let leftover: Vec<usize> = used
        .iter()
        .enumerate()
        .filter(|(_, taken)| !**taken)
        .map(|(index, _)| index)
        .collect();
    let leftover_sizes: Vec<u64> = leftover.iter().map(|index| sizes[*index]).collect();
    for batch in plan_upload_batches(&leftover_sizes) {
        match batch {
            UploadBatch::Single(index) => batches.push(UploadBatch::Single(leftover[index])),
            UploadBatch::Packed(indexes) => {
                batches.push(UploadBatch::Packed(
                    indexes.into_iter().map(|index| leftover[index]).collect(),
                ));
            }
        }
    }
    batches
}

/// Stored bytes those batches will occupy after the rewrite.
pub fn stored_bytes_for_batches(sizes: &[u64], batches: &[UploadBatch]) -> u64 {
    let mut blocks = 0u64;
    for batch in batches {
        let bytes = match batch {
            UploadBatch::Single(index) => sizes.get(*index).copied().unwrap_or(0),
            UploadBatch::Packed(indexes) => indexes
                .iter()
                .map(|index| sizes.get(*index).copied().unwrap_or(0))
                .sum(),
        };
        if bytes == 0 {
            blocks = blocks.saturating_add(1);
        } else {
            blocks = blocks.saturating_add(bytes.div_ceil(SLAB_BYTES));
        }
    }
    blocks.saturating_mul(SLAB_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    #[test]
    fn a_single_file_stays_on_the_ordinary_path() {
        assert_eq!(plan_upload_batches(&[12]), vec![UploadBatch::Single(0)]);
        assert_eq!(
            plan_upload_batches(&[SLAB_BYTES + 10]),
            vec![UploadBatch::Single(0)]
        );
    }

    #[test]
    fn two_small_files_share_one_packed_batch() {
        assert_eq!(
            plan_upload_batches(&[100, 200]),
            vec![UploadBatch::Packed(vec![0, 1])]
        );
    }

    #[test]
    fn small_files_split_into_about_40_mb_batches() {
        let sizes = vec![20 * MB, 20 * MB, 20 * MB];
        assert_eq!(
            plan_upload_batches(&sizes),
            vec![
                UploadBatch::Packed(vec![0, 1]),
                UploadBatch::Single(2),
            ]
        );
    }

    #[test]
    fn mixed_small_and_large_files_keep_large_files_alone() {
        let sizes = vec![2 * MB, SLAB_BYTES, 3 * MB, 4 * MB];
        assert_eq!(
            plan_upload_batches(&sizes),
            vec![
                UploadBatch::Single(0),
                UploadBatch::Single(1),
                UploadBatch::Packed(vec![2, 3]),
            ]
        );
    }

    #[test]
    fn a_folder_of_tiny_files_fills_one_block() {
        let sizes = vec![10 * 1024; 50];
        let batches = plan_upload_batches(&sizes);
        assert_eq!(batches.len(), 1);
        match &batches[0] {
            UploadBatch::Packed(indexes) => assert_eq!(indexes.len(), 50),
            other => panic!("expected one packed batch, got {other:?}"),
        }
    }

    #[test]
    fn empty_files_can_join_a_packed_batch() {
        assert_eq!(
            plan_upload_batches(&[0, 0, 8]),
            vec![UploadBatch::Packed(vec![0, 1, 2])]
        );
    }

    #[test]
    fn optimize_packs_a_large_file_tail_with_a_small_file() {
        let sizes = vec![50 * MB, MB];
        let batches = plan_optimize_batches(&sizes);
        assert_eq!(batches, vec![UploadBatch::Packed(vec![0, 1])]);
        assert_eq!(stored_bytes_for_batches(&sizes, &batches), 2 * SLAB_BYTES);
    }

    #[test]
    fn optimize_preview_matches_solo_large_files_when_nothing_fits_the_tail() {
        let sizes = vec![50 * MB, 35 * MB];
        let batches = plan_optimize_batches(&sizes);
        assert_eq!(
            batches,
            vec![UploadBatch::Single(0), UploadBatch::Single(1)]
        );
        assert_eq!(stored_bytes_for_batches(&sizes, &batches), 3 * SLAB_BYTES);
    }
}
