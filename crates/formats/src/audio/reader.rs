//! Open approved WAVE originals from an independently pinned CCS1 file.
use super::{Pcm, header};
use crate::{Error, FormatLimits, Result};
use custom_compression::{ArchiveReader, RangeRead};
use std::{
    io::{Read, Seek},
    ops::Range,
};

/// Additional block I/O to inspect a WAVE file after opening the archive.
/// Counts length prefixes, not the CCS1 envelope and index or resident dictionaries.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct WaveInspection {
    pub chunks: usize,
    pub decoded_bytes: u64,
    pub stored_bytes: u64,
}

/// For a host allowed to inspect the original. A trusted root pins content only.
/// Never expose this reader or its archive to a clip-only recipient.
pub struct WaveArchive<'e, R> {
    reader: ArchiveReader<'e, R>,
    header: header::Header,
    limits: FormatLimits,
    inspection: WaveInspection,
}

impl<'e, R: Read + Seek> WaveArchive<'e, R> {
    /// Inspect the same headers as Wave::open and discard each decoded
    /// block after use. With Wave::pack_to_staging, no PCM blocks are read.
    /// Other splits may include samples in header blocks and incur their
    /// full cost. Set the engine's range cap to accommodate a header block.
    /// The engine's read work limit and the format's decoded byte limit
    /// both apply to the entire inspection, including any rereads.
    pub fn open(mut reader: ArchiveReader<'e, R>, limits: FormatLimits) -> Result<Self> {
        let receipt = reader.receipt();
        if receipt.blocks as usize > limits.max_parts {
            return Err(Error::Limit("WAVE parts"));
        }
        let len =
            usize::try_from(receipt.original.len).map_err(|_| Error::Limit("format input"))?;
        let budget = reader.limits().max_read_work.min(limits.max_decoded_bytes);
        let mut inspection = WaveInspection::default();
        let info = header::inspect_blocks(len, limits, &mut Vec::new(), |pos, cached| {
            let pos = pos as u64;
            let span = reader.decoded_span(pos..pos + 1)?;
            let size = span.end - span.start;
            if size > budget - inspection.decoded_bytes {
                return Err(Error::Limit("WAVE inspection"));
            }
            drop(std::mem::take(cached));
            let block = reader.read_range(span.clone())?;
            inspection.chunks += 1;
            inspection.stored_bytes += block.stored_bytes;
            inspection.decoded_bytes += size;
            *cached = block.bytes;
            Ok(span.start as usize..span.end as usize)
        })?;
        Ok(Self {
            reader,
            header: info,
            limits,
            inspection,
        })
    }

    pub fn format(&self) -> Pcm {
        self.header.format
    }
    pub fn frames(&self) -> u64 {
        self.header.frames()
    }
    pub fn inspection(&self) -> WaveInspection {
        self.inspection
    }

    /// Verify only intersecting blocks and return interleaved sample bytes
    /// for a nonempty, half-open frame interval. Check current permission
    /// before each operation and again before releasing any bytes.
    pub fn read_frames(&mut self, frames: Range<u64>) -> Result<RangeRead> {
        let span = self.header.span(frames)?;
        self.limits.check_output(span.len())?;
        let bytes = span.start as u64..span.end as u64;
        let work = self.reader.decoded_span(bytes.clone())?;
        if work.end - work.start > self.limits.max_decoded_bytes {
            return Err(Error::Limit("WAVE read work"));
        }
        self.reader.read_range(bytes)
    }
}
