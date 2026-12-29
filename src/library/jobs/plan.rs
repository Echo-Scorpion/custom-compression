//! Check all selected outputs and reserve compulsory metadata before writing.
use super::{Job, JobReceipt, Selection, layout::FOOTER, portable};
use crate::{Digest, Engine, Error, Method, Result, StreamOptions, TransformId};

/// Portable export settings for a single approved original or view.
#[derive(Debug, Clone, Copy)]
pub struct JobItem<'a> {
    pub selection: Selection,
    /// Without explicit ends, use fixed blocks. With ends, block_size caps each part.
    pub options: StreamOptions,
    ends: Option<&'a [u64]>,
}

impl<'a> JobItem<'a> {
    /// Cut at strictly increasing byte offsets in the selected output itself.
    /// Include the final length. A zero-length output requires an empty list.
    pub fn with_ends(mut self, ends: &'a [u64]) -> Self {
        self.ends = Some(ends);
        self
    }

    pub(super) fn input(&self) -> Input<'_> {
        Input {
            selection: &self.selection,
            options: &self.options,
            ends: self.ends,
        }
    }

    /// Select fixed-size blocks, allowing the last block to be shorter.
    pub fn new(selection: Selection, options: StreamOptions) -> Self {
        Self {
            selection,
            options,
            ends: None,
        }
    }
}

#[derive(Copy, Clone)]
pub(super) struct Input<'a> {
    pub selection: &'a Selection,
    pub options: &'a StreamOptions,
    pub ends: Option<&'a [u64]>,
}

pub(super) struct Entry<'a> {
    pub input: Input<'a>,
    pub count: u32,
    capacity: usize,
}

impl Entry<'_> {
    pub fn lengths(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.count as usize).map(|i| {
            if let Some(ends) = self.input.ends {
                let previous = if i == 0 { 0 } else { ends[i - 1] };
                (ends[i] - previous) as usize
            } else {
                let size = self.input.options.block_size as u64;
                size.min(self.input.selection.output().len - size * i as u64) as usize
            }
        })
    }
}

impl<'a> Input<'a> {
    fn plan(self, engine: &Engine) -> Result<Entry<'a>> {
        let options = *self.options;
        let encoding = options.encoding;
        if options.block_size == 0
            || options.block_size > engine.limits().max_block.min(u32::MAX as usize)
        {
            return Err(Error::Limit("job options"));
        }
        if encoding.dictionary.is_some()
            || encoding.transform != TransformId::NONE
            || matches!(encoding.method,Method::Prefer(c)|Method::Require(c) if !portable(c))
        {
            return Err(Error::Invalid("job dependency"));
        }
        let len = self.selection.output().len;
        let (count, capacity) = if let Some(ends) = self.ends {
            if ends.last().copied().unwrap_or(0) != len {
                return Err(Error::Invalid("job boundary coverage"));
            }
            let max = crate::library::Boundary::Ends(ends).capacity(engine.limits())?;
            if max > options.block_size {
                return Err(Error::Limit("job part"));
            }
            (ends.len() as u32, if len == 0 { 0 } else { max })
        } else {
            let count = len
                .div_ceil(options.block_size as u64)
                .try_into()
                .map_err(|_| Error::Limit("job references"))?;
            (count, len.min(options.block_size as u64) as usize)
        };
        Ok(Entry {
            input: self,
            count,
            capacity,
        })
    }
}

/// Reserve the entire index before allocating a new encoded block. A
/// nonempty block needs a frame plus at least one payload byte.
pub(super) fn require_frame_room(
    receipt: JobReceipt,
    engine: &Engine,
    plain: usize,
    options: StreamOptions,
) -> Result<()> {
    let limits = engine.limits();
    let overhead = receipt.index_size(limits)? as u64 + FOOTER as u64;
    let room = limits
        .max_stored_bytes
        .checked_sub(overhead)
        .and_then(|n| n.checked_sub(receipt.stored_len))
        .ok_or(Error::Limit("job bytes"))?
        .min(limits.max_encoded_block as u64)
        .min(u32::MAX as u64);
    let payload = if engine.preferred_codec(plain, options.encoding) == crate::CodecId::STORE {
        plain
    } else {
        1
    };
    if room < (crate::block::HEADER + crate::block::CHECK) as u64 + payload as u64 {
        return Err(Error::Limit("job frame budget"));
    }
    Ok(())
}

pub(super) struct Plan<'a> {
    pub sorted: Vec<Entry<'a>>,
    pub receipt: JobReceipt,
    pub capacity: usize,
}

pub(super) fn validate<'a>(
    engine: &Engine,
    job: Job,
    list: impl ExactSizeIterator<Item = Input<'a>>,
) -> Result<Plan<'a>> {
    let limits = engine.limits();
    if list.len() > limits.max_chunks as usize {
        return Err(Error::Limit("job options"));
    }
    let mut receipt = JobReceipt {
        job,
        entries: list.len() as u32,
        blocks: 0,
        references: 0,
        logical_bytes: 0,
        root: Digest::default(),
        stored_len: 4,
    };
    receipt.index_size(limits)?;
    let mut sorted = Vec::new();
    sorted
        .try_reserve_exact(list.len())
        .map_err(|_| Error::Allocation)?;
    let mut capacity = 0;
    for input in list {
        engine.checkpoint()?;
        let selection = input.selection;
        if selection.source().revision.scope != job.scope {
            return Err(Error::Denied);
        }
        receipt.logical_bytes = receipt
            .logical_bytes
            .checked_add(selection.output().len)
            .ok_or(Error::Limit("job output"))?;
        let entry = input.plan(engine)?;
        receipt.references = receipt
            .references
            .checked_add(entry.count)
            .ok_or(Error::Limit("job references"))?;
        receipt.index_size(limits)?;
        capacity = capacity.max(entry.capacity);
        sorted.push(entry);
    }
    sorted.sort_unstable_by_key(|e| e.input.selection.entry().key());
    for pair in sorted.windows(2) {
        let (a, b) = (pair[0].input.selection, pair[1].input.selection);
        if a.entry().key() == b.entry().key()
            || a.source().revision == b.source().revision && a.source() != b.source()
        {
            return Err(Error::Conflict);
        }
    }
    for entry in &sorted {
        if entry.capacity > 0 {
            require_frame_room(
                JobReceipt {
                    blocks: 1,
                    ..receipt
                },
                engine,
                entry.capacity,
                *entry.input.options,
            )?;
        }
    }
    Ok(Plan {
        receipt,
        sorted,
        capacity,
    })
}
