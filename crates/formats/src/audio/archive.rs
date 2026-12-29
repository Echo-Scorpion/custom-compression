//! Keep the RIFF wrapper and the sample plane independently addressable.
//! All blocks use ordinary CCS1 records and the caller's engine.
use super::{Wave, header::Header};
use crate::{Error, FormatLimits, Result};
use custom_compression::{ArchiveReceipt, CodecId, Engine, Method, Options, TransformId};
use std::io::Write;
use std::ops::Range;

/// Use a fresh writer registration of PcmDelta for this source format
/// and set samples.transform to PCM_DELTA to opt into prediction.
/// Defaults use ordinary codecs with no extensions.
#[derive(Clone, Copy, Debug)]
pub struct WaveOptions {
    /// Upper bound, also subject to the engine's block size.
    pub frames_per_block: u32,
    pub samples: Options,
    pub metadata: Options,
}

impl Default for WaveOptions {
    fn default() -> Self {
        Self {
            frames_per_block: 24_000,
            samples: Options::default(),
            metadata: Options::default(),
        }
    }
}

impl Wave<'_> {
    /// Exact byte coordinates within this particular WAVE file.
    /// Range lookup grants no permission to read the original.
    pub fn sample_range(&self, frames: std::ops::Range<u64>) -> Result<std::ops::Range<u64>> {
        let span = self.header.span(frames)?;
        Ok(span.start as u64..span.end as u64)
    }

    /// Stage one complete file, splitting only at sample-frame boundaries
    /// within the PCM payload. Check the receipt against the approved file
    /// and discard the entire destination on any error.
    pub fn pack_to_staging(
        &self,
        engine: &Engine,
        dest: impl Write,
        options: WaveOptions,
    ) -> Result<ArchiveReceipt> {
        let plan = Plan::new(
            self.source.len(),
            &self.header,
            self.limits,
            engine,
            options,
        )?;
        let mut writer = engine.segment_writer_bounded(dest, plan.cap)?;
        for (range, encoding) in plan.chunks() {
            writer.push(&self.source[range], encoding)?;
        }
        writer.finish()
    }
}

// The same layout covers borrowed and seekable sources, including odd
// padding and empty tails. Preflight the complete shape before writing.
pub(super) struct Plan {
    regions: [(Range<usize>, usize, Options); 3],
    pub(super) cap: u64,
}
impl Plan {
    pub(super) fn new(
        len: usize,
        header: &Header,
        format_limits: FormatLimits,
        engine: &Engine,
        options: WaveOptions,
    ) -> Result<Self> {
        engine.checkpoint()?;
        let limits = engine.limits();
        let block = limits.max_block.min(u32::MAX as usize);
        let range = &header.range;
        let pcm = header.aligned_block(options.frames_per_block, block)?;
        let regions = [
            (0..range.start, block, options.metadata),
            (range.clone(), pcm, options.samples),
            (range.end..len, block, options.metadata),
        ];
        let chunks = regions
            .iter()
            .map(|(part, step, _)| part.len().div_ceil(*step))
            .sum::<usize>();
        if chunks > format_limits.max_parts || chunks > limits.max_chunks as usize {
            return Err(Error::Limit("WAVE parts"));
        }
        if len as u64 > limits.max_total_bytes {
            return Err(Error::Limit("original bytes"));
        }
        let cap = format_limits.max_output_bytes as u64;
        // CCS1 has an 88-byte envelope. Each segment adds a length,
        // a CCB1 header and check, and one index entry. Only count
        // payload bytes when their size is known before encoding.
        let mut minimum = 88 + 104 * chunks as u64;
        let encoded_cap = limits
            .max_encoded_block
            .min(limits.max_working_bytes)
            .min(u32::MAX as usize) as u64;
        for (range, step, encoding) in &regions {
            if range.is_empty() {
                continue;
            }
            let verbatim = matches!(
                encoding.method,
                Method::Require(CodecId::STORE) | Method::Prefer(CodecId::STORE)
            ) && encoding.transform == TransformId::NONE;
            let largest = if verbatim {
                minimum += range.len() as u64;
                range.len().min(*step) as u64
            } else {
                0
            };
            if 60 + largest > encoded_cap {
                return Err(Error::Limit("WAVE encoded block"));
            }
        }
        if minimum > limits.max_stored_bytes.min(cap) {
            return Err(Error::Limit("WAVE archive"));
        }
        Ok(Self { regions, cap })
    }

    pub(super) fn capacity(&self) -> usize {
        self.regions
            .iter()
            .map(|(part, step, _)| part.len().min(*step))
            .max()
            .unwrap()
    }
    pub(super) fn chunks(&self) -> impl Iterator<Item = (Range<usize>, Options)> + '_ {
        self.regions.iter().flat_map(|(part, step, encoding)| {
            part.clone()
                .step_by(*step)
                .map(move |start| (start..part.end.min(start.saturating_add(*step)), *encoding))
        })
    }
}
