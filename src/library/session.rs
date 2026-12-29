//! Private FIFO cache of the exact decoded byte intervals that were visible.
//! A missing interval is bounded by the next one, so entries never overlap.
use super::{Pin, delivery::Reference};
use crate::{Error, Result};
use std::{
    collections::{BTreeMap, VecDeque},
    ops::Range,
};

type Key = (Reference, usize);

struct Fragment {
    bytes: Vec<u8>,
    /// Offset among new literal bytes when serving a transfer session.
    position: u64,
}

/// Use one instance per authenticated principal. Discard on logout or policy
/// change. A change of source pin or a failed operation drops every entry.
/// Disabled by default. The entry cap bounds index overhead separately.
#[derive(Default)]
pub struct Session {
    source: Option<Pin>,
    data: BTreeMap<Key, Fragment>,
    sent: Option<u64>,
    order: VecDeque<Key>,
    size: usize,
    max_entries: usize,
    max_bytes: usize,
}

pub(super) enum Hit<'a> {
    Cached(&'a [u8], Option<u64>),
    Gap(usize),
}

impl Session {
    pub fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            max_bytes,
            max_entries,
            ..Self::default()
        }
    }
    pub(super) fn sending(window: u32, entries: usize) -> Self {
        Self {
            sent: Some(0),
            ..Self::new(window as usize, entries)
        }
    }
    pub fn bytes(&self) -> usize {
        self.size
    }
    pub fn entries(&self) -> usize {
        self.data.len()
    }
    pub fn clear(&mut self) {
        self.data.clear();
        self.order.clear();
        self.source = None;
        self.size = 0;
        if self.sent.is_some() {
            self.sent = Some(0)
        }
    }
    pub(super) fn bind(&mut self, source: Pin) {
        if self.source != Some(source) {
            self.clear();
            self.source = Some(source)
        }
    }
    pub(super) fn run<T>(
        &mut self,
        source: Pin,
        op: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.bind(source);
        let result = op(self);
        if result.is_err() {
            self.clear()
        }
        result
    }
    pub(super) fn lookup(&self, id: Reference, range: Range<usize>) -> Hit<'_> {
        let key = (id, range.start);
        if let Some(((_, offset), fragment)) = self.covering(id, range.start) {
            let from = range.start - offset;
            let end = (range.end - offset).min(fragment.bytes.len());
            let back = self.sent.map(|sent| sent - fragment.position - from as u64);
            return Hit::Cached(&fragment.bytes[from..end], back);
        }
        if let Some((&(next, offset), _)) = self.data.range(key..).next()
            && next == id
        {
            return Hit::Gap(range.end.min(offset));
        }
        Hit::Gap(range.end)
    }
    pub(super) fn remember(
        &mut self,
        id: Reference,
        offset: usize,
        bytes: &[u8],
        evict: bool,
    ) -> Result<()> {
        // During completion later fragments can be the only surviving copy of approved bytes.
        // A remote recipient has a sliding window even during completion.
        if self.sent.is_none()
            && !evict
            && (bytes.len() > self.max_bytes - self.size || self.data.len() >= self.max_entries)
        {
            return Ok(());
        }
        if self.max_bytes == 0 || self.max_entries == 0 || bytes.is_empty() {
            return Ok(());
        }
        let position = self.sent.unwrap_or(0);
        if let Some(sent) = &mut self.sent {
            *sent = sent
                .checked_add(bytes.len() as u64)
                .ok_or(Error::Limit("transfer history"))?;
        }
        let skip = bytes.len().saturating_sub(self.max_bytes);
        let bytes = &bytes[skip..];
        while self.size > self.max_bytes - bytes.len() || self.data.len() >= self.max_entries {
            let key = self.order.pop_front().ok_or(Error::Integrity)?;
            self.size -= self.data.remove(&key).ok_or(Error::Integrity)?.bytes.len();
        }
        let key = (id, offset + skip);
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(bytes.len())
            .map_err(|_| Error::Allocation)?;
        owned.extend_from_slice(bytes);
        self.size += owned.len();
        self.data.insert(
            key,
            Fragment {
                bytes: owned,
                position: position + skip as u64,
            },
        );
        self.order.push_back(key);
        Ok(())
    }
}

// A successful operation can defer projecting a slice until the last
// authority check has passed and the mutable session borrow has ended.
pub(super) struct Projection {
    key: Key,
    bytes: Range<usize>,
}

impl Session {
    fn covering(&self, id: Reference, start: usize) -> Option<(Key, &Fragment)> {
        let (&key, fragment) = self.data.range(..=(id, start)).next_back()?;
        (key.0 == id && start - key.1 < fragment.bytes.len()).then_some((key, fragment))
    }

    pub(super) fn projection(&self, id: Reference, range: Range<usize>) -> Option<Projection> {
        let (key, fragment) = self.covering(id, range.start)?;
        let bytes = range.start - key.1..range.end - key.1;
        (bytes.end <= fragment.bytes.len()).then_some(Projection { key, bytes })
    }

    pub(super) fn project(&self, slot: Projection) -> &[u8] {
        // Issued for a complete hit only. No eviction or insertion between
        // the successful check and projection under the same exclusive borrow.
        &self.data[&slot.key].bytes[slot.bytes]
    }
}
