use async_trait::async_trait;
use bytes::Bytes;
use tokio_util::sync::CancellationToken;

use crate::range_math::{self, ByteRange};

#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum SourceError {
    #[error("cancelled")]
    Cancelled,
    #[error("slab {0} is out of range")]
    MissingSlab(usize),
    #[error("{0}")]
    Other(String),
}

#[async_trait]
pub trait RangeSource: Send + Sync {
    fn len(&self) -> u64;
    fn bounds(&self) -> Vec<u64>;
    async fn read_slab(
        &self,
        index: usize,
        cancel: &CancellationToken,
    ) -> Result<Bytes, SourceError>;

    /// Bytes in `[start, end)`. The storage client should fetch only this
    /// span, not the whole slab that contains it.
    async fn read_range(
        &self,
        range: ByteRange,
        cancel: &CancellationToken,
    ) -> Result<Bytes, SourceError> {
        let bounds = self.bounds();
        let mut out = Vec::with_capacity(range.len() as usize);
        for index in range_math::covering_slabs(&bounds, range) {
            let slab = self.read_slab(index, cancel).await?;
            let span = range_math::slab_span(&bounds, index).ok_or(SourceError::MissingSlab(index))?;
            let piece = ByteRange {
                start: range.start.max(span.start),
                end: range.end.min(span.end),
            };
            out.extend_from_slice(&slice_slab(&slab, span, piece));
        }
        Ok(Bytes::from(out))
    }
}

pub struct MemorySource {
    data: Bytes,
    slab: u64,
}

impl MemorySource {
    pub fn new(data: impl Into<Bytes>, slab: u64) -> Self {
        Self {
            data: data.into(),
            slab: slab.max(1),
        }
    }

    pub fn bytes(&self) -> &Bytes {
        &self.data
    }
}

#[async_trait]
impl RangeSource for MemorySource {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn bounds(&self) -> Vec<u64> {
        range_math::bounds_for_len(self.len(), self.slab)
    }

    async fn read_slab(
        &self,
        index: usize,
        cancel: &CancellationToken,
    ) -> Result<Bytes, SourceError> {
        if cancel.is_cancelled() {
            return Err(SourceError::Cancelled);
        }
        let span =
            range_math::slab_span(&self.bounds(), index).ok_or(SourceError::MissingSlab(index))?;
        let start = span.start as usize;
        let end = span.end as usize;
        Ok(self.data.slice(start..end))
    }
}

pub fn slice_slab(slab: &Bytes, span: ByteRange, wanted: ByteRange) -> Bytes {
    let offset = wanted.start.saturating_sub(span.start) as usize;
    let end = wanted.end.saturating_sub(span.start) as usize;
    let end = end.min(slab.len());
    let offset = offset.min(end);
    slab.slice(offset..end)
}
