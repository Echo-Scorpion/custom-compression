//! Trusted producer decisions for a single block. No registry or hints
//! are needed at restoration beyond the original block's own dependencies.
use super::Chunk;
use crate::{Engine, Error, Options, Result, Section, TransformId as T, sections::MAX_SECTIONS};
use std::ops::Range;

#[derive(Debug)]
struct Region {
    bytes: Range<u64>,
    transform: T,
    width: u64,
}

/// An optional producer-side map for fixed-width fields. Use logical
/// original offsets for retention or complete output offsets for views.
/// Gaps and partial values stay plain, even when a chunk begins or ends
/// partway through a value. The reader never needs the map.
#[derive(Debug)]
pub struct RegionMap {
    len: u64,
    regions: Vec<Region>,
}

impl RegionMap {
    /// Up to 4,096 ordered, non-overlapping regions with whole values.
    /// Supported transforms are fixed-width shuffles, deltas, packed
    /// integers and exact 64-bit numbers. Supply variable-width regions
    /// directly in [ChunkPlan::Sections] at known complete boundaries.
    pub fn new(len: u64, fields: impl IntoIterator<Item = (Range<u64>, T)>) -> Result<Self> {
        let mut regions = Vec::new();
        let mut previous = 0;
        for (bytes, transform) in fields {
            if regions.len() >= MAX_SECTIONS {
                return Err(Error::Limit("region count"));
            }
            let width = match transform {
                T::SHUFFLE16 | T::DELTA16 => 2,
                T::SHUFFLE32 | T::DELTA32 | T::PACK32 => 4,
                T::SHUFFLE64 | T::DELTA64 | T::PACK64 | T::EXACT64 => 8,
                _ => return Err(Error::Invalid("region transform")),
            };
            if bytes.is_empty()
                || bytes.start < previous
                || bytes.end > len
                || !(bytes.end - bytes.start).is_multiple_of(width)
            {
                return Err(Error::Invalid("region bounds"));
            }
            previous = bytes.end;
            regions.try_reserve(1).map_err(|_| Error::Allocation)?;
            regions.push(Region {
                bytes,
                transform,
                width,
            });
        }
        Ok(Self { len, regions })
    }

    /// Construct a complete non-nested plan for this chunk, checking the
    /// per-block limit of 4,096 sections including gaps. There is no
    /// section directory if one transform or plain bytes suffice.
    pub fn plan(&self, chunk: &Chunk<'_>, options: Options) -> Result<ChunkPlan> {
        if options.transform != T::NONE {
            return Err(Error::Invalid("multiple transforms"));
        }
        let start = chunk.offset;
        let end = start
            .checked_add(chunk.bytes.len() as u64)
            .filter(|&n| start < n && n <= self.len)
            .ok_or(Error::Invalid("region chunk"))?;
        let first = self.regions.partition_point(|r| r.bytes.end <= start);
        if self.regions.get(first).is_none_or(|r| r.bytes.start >= end) {
            return Ok(ChunkPlan::Block(options));
        }
        let mut sections = Vec::new();
        let mut at = start;
        let mut emit = |next, method| -> Result<()> {
            if at < next {
                if sections.len() >= MAX_SECTIONS {
                    return Err(Error::Limit("section count"));
                }
                sections.try_reserve(1).map_err(|_| Error::Allocation)?;
                sections.push(Section::new((next - at) as usize, method));
                at = next;
            }
            Ok(())
        };
        for region in &self.regions[first..] {
            let base = region.bytes.start;
            if base >= end {
                break;
            }
            let width = region.width;
            // Both rounded offsets lie inside the validated region.
            let left = base + start.saturating_sub(base).div_ceil(width) * width;
            let right = base + (end.min(region.bytes.end) - base) / width * width;
            if left >= right {
                continue;
            }
            if left == start && right == end {
                return Ok(ChunkPlan::Block(options.with_transform(region.transform)));
            }
            emit(left, T::NONE)?;
            emit(right, region.transform)?;
        }
        emit(end, T::NONE)?;
        if sections.len() == 1 {
            return Ok(ChunkPlan::Block(options));
        }
        Ok(ChunkPlan::Sections { options, sections })
    }
}

/// Encoding of one actual chunk. A section describes a reversible byte
/// transform inside a block. It never introduces another stored reference
/// or allows an individual section to be verified on its own.
#[derive(Debug, Clone)]
pub enum ChunkPlan {
    /// Ordinary block, including the usual optional transform.
    Block(Options),
    /// Adjacent regions must cover this chunk exactly. Use built-in
    /// non-nested transforms and leave the outer transform unset.
    Sections {
        options: Options,
        sections: Vec<Section>,
    },
}

impl ChunkPlan {
    pub(super) fn options(&self) -> Options {
        match self {
            Self::Block(options) | Self::Sections { options, .. } => *options,
        }
    }
    pub(super) fn encode(self, engine: &Engine, data: &[u8]) -> Result<Vec<u8>> {
        match self {
            Self::Block(options) => engine.encode(data, options),
            Self::Sections { options, sections } => {
                engine.encode_sections(data, &sections, options)
            }
        }
    }
}
