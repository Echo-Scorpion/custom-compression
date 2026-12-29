//! Offline planning on trusted range frequencies. Only the resulting ordinary
//! end offsets are used at retention time. Keep the observations private.
mod grid;
mod solve;

use super::{
    Boundary,
    manifest::{ENTRY, HEADER},
};
use crate::{Engine, Error, Limits, Result, block, planning::Memory};
use std::ops::Range;

const FRAME: usize = block::HEADER + block::CHECK;
const COST_LIMIT: &str = "boundary cost";

/// One nonempty half-open interval in original coordinates. A positive
/// weight counts independent reads, with no reuse between observations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeightedRange {
    pub range: Range<u64>,
    pub weight: u64,
}

/// Offline objective and search limits. Both charges are in equivalent
/// decoded bytes. A score is a model, never a grant or a latency measurement.
#[derive(Clone, Copy, Debug)]
pub struct BoundaryPlanner {
    /// Maximum chunk length, also bounded by the engine and Store framing.
    pub max_block: usize,
    /// Charge once per chunk fetched on each read.
    pub read_charge: u64,
    /// Charge once per retained chunk, even if no reads touch it.
    pub chunk_charge: u64,
    /// Maximum endpoint events before merging duplicates, including the
    /// origin, required ends, size fillers and two per observation.
    pub max_events: usize,
    /// Maximum predecessor examinations across all search passes.
    pub max_transitions: u64,
}

impl Default for BoundaryPlanner {
    fn default() -> Self {
        Self {
            max_block: 256 << 10,
            read_charge: 0,
            chunk_charge: (ENTRY + FRAME) as u64,
            max_events: 262_144,
            max_transitions: 4_194_304,
        }
    }
}

/// Estimates before compression. No cache, manifest reads or partial
/// block decodes. The score additionally includes the configured charges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoundaryCost {
    pub weighted_bytes: u128,
    pub weighted_reads: u128,
    pub score: u128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundaryPlan {
    /// Use as `Boundary::Ends(&plan.ends)` on this exact source.
    pub ends: Vec<u64>,
    pub cost: BoundaryCost,
    /// Distinct offsets including zero and the file length.
    pub points: usize,
    pub transitions: u64,
}

struct Bounds {
    block: u64,
    guard: u64,
    chunks: usize,
}

impl BoundaryPlanner {
    /// Minimize score over the candidate offsets, then number of chunks,
    /// then prefer earlier predecessor offsets working back from the end.
    /// Required ends must be strictly increasing in 1..=length. The last
    /// end is implicit. Candidate cuts are required ends, read endpoints
    /// and a maximum-size grid starting at zero and each required end.
    /// The plan leaves room for plain Store and a dictionary-free manifest.
    /// Normal retention, authority, encoding and reader checks still apply.
    pub fn plan(
        &self,
        engine: &Engine,
        length: u64,
        required: &[u64],
        reads: &[WeightedRange],
    ) -> Result<BoundaryPlan> {
        self.plan_guarded(engine, length, required, reads, self.max_block)
    }

    /// Apply a second maximum to **any** chunk containing a byte that
    /// no observation covers. Overlapping and abutting reads count as a
    /// union. A single-byte hole interrupts coverage regardless of weights.
    ///
    /// Also consider the guard-size grid from the left of each required
    /// interval, adding positions strictly inside unobserved spans. A
    /// guard at or above the effective maximum leaves the plan unchanged.
    /// This bounds decoded chunk sizes, not total I/O or latency.
    pub fn plan_guarded(
        &self,
        engine: &Engine,
        length: u64,
        required: &[u64],
        reads: &[WeightedRange],
        max_unobserved_block: usize,
    ) -> Result<BoundaryPlan> {
        let mut bounds = self.bounds(engine, length, required, reads)?;
        if max_unobserved_block == 0 {
            return Err(Error::Invalid("unobserved block"));
        }
        bounds.guard = bounds.block.min(max_unobserved_block as u64);
        let mut memory = Memory::new(engine, "boundary memory");
        let points = grid::build(self, engine, &bounds, &mut memory, length, required, reads)?;
        let (ends, transitions, score) =
            solve::search(self, engine, &points, bounds.chunks, &mut memory)?;
        let cost = self.evaluate(engine, length, &ends, reads)?;
        if cost.score != score {
            return Err(Error::Invalid("boundary score"));
        }
        Ok(BoundaryPlan {
            ends,
            cost,
            points: points.len(),
            transitions,
        })
    }

    /// Score any complete layout, including a fixed or content-defined
    /// control. No requirement that its ends occur on a planner grid.
    /// To assess held-out reads give them here after freezing the ends.
    pub fn evaluate(
        &self,
        engine: &Engine,
        length: u64,
        ends: &[u64],
        reads: &[WeightedRange],
    ) -> Result<BoundaryCost> {
        let bounds = self.bounds(engine, length, ends, reads)?;
        if ends.last().copied().unwrap_or(0) != length {
            return Err(Error::Invalid("boundary coverage"));
        }
        if Boundary::Ends(ends).capacity(engine.limits())? as u64 > bounds.block && !ends.is_empty()
        {
            return Err(Error::Limit("boundary block"));
        }
        let mut c = BoundaryCost::default();
        for read in reads {
            engine.checkpoint()?;
            let first = ends.partition_point(|&n| n <= read.range.start);
            let last = ends.partition_point(|&n| n < read.range.end);
            let start = if first == 0 { 0 } else { ends[first - 1] };
            let weight = u128::from(read.weight);
            c.weighted_bytes = c
                .weighted_bytes
                .checked_add(u128::from(ends[last] - start) * weight)
                .ok_or(Error::Limit(COST_LIMIT))?;
            c.weighted_reads = c
                .weighted_reads
                .checked_add((last + 1 - first) as u128 * weight)
                .ok_or(Error::Limit(COST_LIMIT))?;
        }
        c.score = c
            .weighted_reads
            .checked_mul(self.read_charge.into())
            .and_then(|n| n.checked_add(c.weighted_bytes))
            .and_then(|n| n.checked_add(ends.len() as u128 * u128::from(self.chunk_charge)))
            .ok_or(Error::Limit(COST_LIMIT))?;
        engine.checkpoint()?;
        Ok(c)
    }

    fn bounds(
        &self,
        engine: &Engine,
        length: u64,
        required: &[u64],
        reads: &[WeightedRange],
    ) -> Result<Bounds> {
        engine.checkpoint()?;
        if self.max_block == 0 {
            return Err(Error::Invalid("boundary block"));
        }
        if reads.len() > self.max_events / 2 || required.len() > self.max_events {
            return Err(Error::Limit("boundary events"));
        }
        let b = Bounds::store(engine.limits(), length, self.max_block)?;
        let mut prev = 0;
        for &end in required {
            engine.checkpoint()?;
            if end <= prev || end > length {
                return Err(Error::Invalid("required boundary"));
            }
            prev = end;
        }
        if required.len() > b.chunks {
            return Err(Error::Limit("boundary chunks"));
        }
        for r in reads {
            engine.checkpoint()?;
            if r.range.is_empty() || r.range.end > length || r.weight == 0 {
                return Err(Error::Invalid("weighted range"));
            }
        }
        Ok(b)
    }
}

impl Bounds {
    fn store(limits: Limits, length: u64, requested: usize) -> Result<Self> {
        if length > limits.max_total_bytes {
            return Err(Error::Limit("original bytes"));
        }
        let frame = limits
            .max_encoded_block
            .min(limits.max_working_bytes)
            .min(u32::MAX as usize);
        let block = requested
            .min(limits.max_block)
            .min(frame.saturating_sub(FRAME)) as u64;
        if length > 0 && (block == 0 || limits.max_expansion == 0) {
            return Err(Error::Limit("boundary block"));
        }
        let available = limits
            .max_stored_bytes
            .checked_sub(HEADER as u64)
            .and_then(|v| v.checked_sub(length))
            .ok_or(Error::Limit("boundary storage"))?;
        let entries = limits
            .max_manifest_bytes
            .checked_sub(HEADER)
            .ok_or(Error::Limit("manifest"))?
            / ENTRY;
        let chunks = (available / (ENTRY + FRAME) as u64)
            .min(u64::from(limits.max_chunks))
            .min(entries as u64) as usize;
        if length > 0 && length.div_ceil(block) > chunks as u64 {
            return Err(Error::Limit("boundary chunks"));
        }
        Ok(Self {
            block,
            guard: block,
            chunks,
        })
    }
}
