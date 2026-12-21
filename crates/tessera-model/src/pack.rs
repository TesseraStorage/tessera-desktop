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
}
