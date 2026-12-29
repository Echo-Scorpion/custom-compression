//! Per-handle verified bytes. No job root, permission or storage calls are cached.
use crate::{Error, Result};
use std::collections::{HashMap, VecDeque};

/// Data retained by a single job handle. Byte counts use allocation capacities.
/// Table overhead, active decode buffers and staged read output are separate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobCacheStats {
    pub bytes: usize,
    pub blocks: usize,
    pub peak_bytes: usize,
    pub peak_blocks: usize,
    /// Number of block visits served without fetching and decoding a new frame.
    pub hits: u64,
    pub evictions: u64,
}

pub(super) struct Buffer {
    max_bytes: usize,
    max_blocks: usize,
    // With one slot avoid a table entirely. Otherwise this is a temporary
    // oversized block used for adjacent repeated references in a single read.
    single: Option<(usize, Vec<u8>)>,
    frames: HashMap<usize, Vec<u8>>,
    order: VecDeque<usize>,
    pub stats: JobCacheStats,
}

impl Buffer {
    pub fn new(max_bytes: usize, max_blocks: usize) -> Self {
        Self {
            max_bytes,
            max_blocks,
            single: None,
            frames: HashMap::new(),
            order: VecDeque::new(),
            stats: JobCacheStats::default(),
        }
    }

    pub fn clear(&mut self) {
        self.single = None;
        self.frames.clear();
        self.order.clear();
        self.stats.bytes = 0;
        self.stats.blocks = 0;
    }

    pub fn finish_read(&mut self) {
        if self.max_blocks != 1 || self.stats.blocks == 0 {
            self.single = None;
        }
    }

    fn evict(&mut self, size: usize) {
        self.stats.bytes -= size;
        self.stats.blocks -= 1;
        self.stats.evictions = self.stats.evictions.saturating_add(1);
    }

    fn charge(&mut self, size: usize) {
        self.stats.bytes += size;
        self.stats.blocks += 1;
        self.stats.peak_bytes = self.stats.peak_bytes.max(self.stats.bytes);
        self.stats.peak_blocks = self.stats.peak_blocks.max(self.stats.blocks);
    }

    pub fn visit(&mut self, block: usize, load: impl FnOnce() -> Result<Vec<u8>>) -> Result<&[u8]> {
        if self.single.as_ref().is_some_and(|(id, _)| *id == block) {
            self.stats.hits = self.stats.hits.saturating_add(1);
            return self.active();
        }
        if self.max_blocks > 1 && self.frames.contains_key(&block) {
            self.single = None;
            self.stats.hits = self.stats.hits.saturating_add(1);
            return self.cached(block);
        }
        if let Some((_, old)) = self.single.take()
            && self.max_blocks == 1
            && self.stats.blocks == 1
        {
            self.evict(old.capacity());
        }
        let value = load()?;
        let size = value.capacity();
        if self.max_blocks <= 1 || size > self.max_bytes {
            if self.max_blocks == 1 && size <= self.max_bytes {
                self.charge(size);
            }
            self.single = Some((block, value));
            return self.active();
        }
        while self.stats.blocks >= self.max_blocks || self.stats.bytes > self.max_bytes - size {
            let oldest = self.order.pop_front().ok_or(Error::Integrity)?;
            let old = self.frames.remove(&oldest).ok_or(Error::Integrity)?;
            self.evict(old.capacity());
        }
        self.frames.try_reserve(1).map_err(|_| Error::Allocation)?;
        self.order.try_reserve(1).map_err(|_| Error::Allocation)?;
        self.frames.insert(block, value);
        self.order.push_back(block);
        self.charge(size);
        self.cached(block)
    }
    fn active(&self) -> Result<&[u8]> {
        self.single
            .as_ref()
            .map(|(_, bytes)| bytes.as_slice())
            .ok_or(Error::Integrity)
    }
    fn cached(&self, block: usize) -> Result<&[u8]> {
        self.frames
            .get(&block)
            .map(Vec::as_slice)
            .ok_or(Error::Integrity)
    }
}
