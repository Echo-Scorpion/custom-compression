//! Optional format processing. Use in restricted workers with explicit limits.

pub mod audio;
pub mod captions;
pub mod drawing;
#[cfg(feature = "images")]
pub mod images;
pub mod pdf;
mod plan;
pub mod search;
pub mod video;
pub use custom_compression::{Error, Result};
pub use plan::{GeneratedView, Plan, Shared};
#[cfg(feature = "packages")]
pub mod package;

/// Budgets for one isolated format operation. Also cap the worker process.
#[derive(Clone, Copy, Debug)]
pub struct FormatLimits {
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_decoded_bytes: u64,
    pub max_parts: usize,
    pub max_expansion: usize,
    pub max_pixels: u64,
}
impl Default for FormatLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 64 * 1024 * 1024,
            max_output_bytes: 32 * 1024 * 1024,
            max_decoded_bytes: 256 * 1024 * 1024,
            max_parts: 16384,
            max_expansion: 1024,
            max_pixels: 32_000_000,
        }
    }
}
impl FormatLimits {
    #[cfg(any(feature = "jpeg-recovery", feature = "flac"))]
    pub(crate) fn codec_cap(self, n: usize) -> usize {
        n.saturating_mul(2)
            .saturating_add(4096)
            .min(self.max_output_bytes)
    }
    pub fn check_input(self, bytes: &[u8]) -> Result<()> {
        if bytes.len() > self.max_input_bytes {
            return Err(Error::Limit("format input"));
        }
        Ok(())
    }
    pub fn check_output(self, len: usize) -> Result<()> {
        if len > self.max_output_bytes {
            return Err(Error::Limit("format output"));
        }
        Ok(())
    }
}

/// Make complete, bounded retention boundaries from trusted offsets. Empty spans are ignored.
pub fn boundaries(
    len: usize,
    positions: impl IntoIterator<Item = usize>,
    block: usize,
    parts: usize,
) -> Result<Vec<u64>> {
    if block == 0 {
        return Err(Error::Limit("boundary block"));
    }
    let mut start = 0usize;
    let mut ends = Vec::new();
    for end in positions.into_iter().chain([len]) {
        if end > len || end < start {
            return Err(Error::Invalid("format boundary"));
        }
        while start < end {
            if ends.len() >= parts {
                return Err(Error::Limit("format parts"));
            }
            start = end.min(start.saturating_add(block));
            ends.try_reserve(1).map_err(|_| Error::Allocation)?;
            ends.push(start as u64);
        }
    }
    Ok(ends)
}
