//! Bounded parsing for a directory and one independently verified partition.
mod sorted;
use super::{Input, Layout, Location, Search, SearchResult};
use crate::{Error, Result};
use custom_compression::library::{
    Access, Authorize, Library, ReadStats, Session, Store, ViewFile, ViewPin,
};
use std::ops::Range;

impl Input<'_> {
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub(super) fn variable(&mut self) -> Result<u32> {
        let mut value = 0;
        for shift in [0, 7, 14, 21, 28] {
            let b = self.byte()?;
            if (shift == 28 && b > 15) || (shift > 0 && b == 0) {
                return Err(Error::Invalid("search integer"));
            }
            value |= u32::from(b & 127) << shift;
            if b < 128 {
                return Ok(value);
            }
        }
        Err(Error::Invalid("search integer"))
    }
    fn location(&mut self, previous: &mut u32, duration: Option<u64>) -> Result<Location> {
        let next = previous
            .checked_add(self.variable()?)
            .ok_or(Error::Invalid("address"))?;
        if let Some(end) = duration {
            let len = self.variable()?;
            let stop = next
                .checked_add(len)
                .filter(|&t| len > 0 && u64::from(t) <= end)
                .ok_or(Error::Invalid("caption interval"))?;
            *previous = stop;
            Ok(Location::Interval {
                start_ms: u64::from(next),
                end_ms: u64::from(stop),
            })
        } else {
            if next <= *previous {
                return Err(Error::Invalid("page order"));
            }
            *previous = next;
            Ok(Location::Page(next))
        }
    }
}

fn canonical(word: &str) -> bool {
    if word.is_ascii() {
        return super::words(word).next() == Some(word)
            && !word.bytes().any(|b| b.is_ascii_uppercase());
    }
    // Lowercase U+0130 can introduce a combining dot inside a term.
    // For spelling validation only, undo this expansion before splitting.
    let original = word.replace("i\u{307}", "İ");
    super::words(&original).next() == Some(original.as_str()) && original.to_lowercase() == word
}

struct Directory {
    spans: Vec<Range<u64>>,
    keys: Option<sorted::Keys>,
    locations: u32,
    terms: u32,
    postings: u32,
    nonempty: u32,
}
impl Directory {
    // A lookup sees only one nonempty partition, but the others must still
    // have room for every remaining term and its distinct locations.
    fn reconcile(&self, terms: u32, postings: u32) -> Result<()> {
        let left = self
            .terms
            .checked_sub(terms)
            .ok_or(Error::Invalid("term count"))?;
        let rest = self
            .postings
            .checked_sub(postings)
            .ok_or(Error::Invalid("posting count"))?;
        let other = self
            .nonempty
            .checked_sub(1)
            .ok_or(Error::Invalid("partition count"))?;
        if left < other
            || (other == 0 && left != 0)
            || rest < left
            || rest > left.saturating_mul(self.locations)
        {
            return Err(Error::Invalid("search totals"));
        }
        Ok(())
    }
}
impl Search<'_> {
    fn directory(&self, data: &[u8], len: u64) -> Result<Directory> {
        let mut input = Input(data);
        let sorted = self.layout == Layout::Sorted;
        if input.take(4)? != self.layout.marker()
            || input.take(2)? != self.partitions.to_le_bytes()
            || input.take(2)? != u16::from(self.track.is_some()).to_le_bytes()
        {
            return Err(Error::Invalid("search header"));
        }
        let locations = input.u32_le()?;
        let terms = input.u32_le()?;
        let postings = input.u32_le()?;
        if locations == 0 || terms > postings || postings > terms.saturating_mul(locations) {
            return Err(Error::Invalid("search counts"));
        }
        if locations as usize > self.limits.max_locations
            || terms as usize > self.limits.max_terms
            || postings as usize > self.limits.max_postings
        {
            return Err(Error::Limit("search counts"));
        }
        let groups = if sorted {
            if input.u32_le()? as usize != data.len() {
                return Err(Error::Invalid("sorted header size"));
            }
            usize::from(self.partitions).min(terms as usize)
        } else {
            usize::from(self.partitions)
        };
        let mut previous = data.len() as u64;
        let mut spans = Vec::new();
        spans
            .try_reserve_exact(groups)
            .map_err(|_| Error::Allocation)?;
        let mut nonempty = 0u32;
        for _ in 0..groups {
            let next = u64::from(input.u32_le()?);
            let size = next
                .checked_sub(previous)
                .ok_or(Error::Invalid("partition order"))?;
            if size > self.limits.max_partition_bytes as u64 {
                return Err(Error::Limit("partition bytes"));
            }
            if size > 0 {
                nonempty += 1;
            }
            spans.push(previous..next);
            previous = next;
        }
        let keys = if sorted {
            if nonempty as usize != groups {
                return Err(Error::Invalid("empty sorted partition"));
            }
            Some(sorted::Keys::read(&mut input, groups)?)
        } else {
            None
        };
        input.finish()?;
        if previous != len || nonempty > terms || (nonempty == 0 && terms != 0) {
            return Err(Error::Invalid("search directory"));
        }
        Ok(Directory {
            spans,
            keys,
            locations,
            terms,
            postings,
            nonempty,
        })
    }

    fn lookup(
        &self,
        data: &[u8],
        directory: &Directory,
        part: usize,
        target: &str,
        out: &mut SearchResult,
    ) -> Result<()> {
        if let Some(keys) = &directory.keys {
            return keys.lookup(self, directory, data, part, target, out);
        }
        let mut src = Input(data);
        let (mut terms, mut postings) = (0u32, 0u32);
        let mut last = "";
        let duration = self.track.map(|t| t.duration_ms());
        while !src.0.is_empty() {
            let len = src.byte()? as usize;
            let word =
                std::str::from_utf8(src.take(len)?).map_err(|_| Error::Invalid("term UTF-8"))?;
            if word <= last || usize::from(self.partition(word)) != part || !canonical(word) {
                return Err(Error::Invalid("term order or spelling"));
            }
            last = word;
            let count = src.variable()?;
            terms = terms
                .checked_add(1)
                .filter(|&n| n <= directory.terms)
                .ok_or(Error::Invalid("term count"))?;
            postings = postings
                .checked_add(count)
                .filter(|&n| n <= directory.postings)
                .ok_or(Error::Invalid("posting count"))?;
            if count == 0 || count > directory.locations {
                return Err(Error::Invalid("term locations"));
            }
            let mut previous = 0;
            for _ in 0..count {
                let location = src.location(&mut previous, duration)?;
                if word == target {
                    out.push(location, self.limits.max_hits)?;
                }
            }
        }
        directory.reconcile(terms, postings)
    }

    /// Check live grants to both approved views, verify the directory, and
    /// read only the requested term's partition. An empty partition needs no read.
    /// The host retains responsibility for the currency of both pins.
    pub fn find<S: Store>(
        &self,
        lib: &Library<S>,
        index: ViewPin,
        term: &str,
        authorize: &Authorize<'_>,
    ) -> Result<SearchResult> {
        let target = super::query(term)?;
        self.with_index(lib, index, authorize, |session| {
            let mut result = session.lookup(&target)?;
            result.stats = session.stats();
            Ok(result)
        })
    }

    /// Open a verified directory once for a series of independently authorized
    /// queries. Keep this scope short and confined to one principal. The
    /// result of the operation is released only after a final access check.
    pub fn with_index<S: Store, T>(
        &self,
        lib: &Library<S>,
        index: ViewPin,
        authorize: &Authorize<'_>,
        use_index: impl FnOnce(&mut IndexReader<'_, S>) -> Result<T>,
    ) -> Result<T> {
        let both = |r, a| authorize(r, a) && authorize(r, Access::View(self.text.recipe));
        let reader = lib.reader(self.text.source, &both);
        reader.check_view_access(index)?;
        if index.spec != self.spec() {
            return Err(Error::Integrity);
        }
        if index.output.len > self.limits.max_index_bytes as u64
            || index.output.len > u64::from(u32::MAX)
            || self.text.output.len > self.limits.max_text_bytes as u64
        {
            return Err(Error::Limit("search bytes"));
        }
        // SIX2 has at most 256 offsets and length-prefixed separators.
        let header_cap = if self.layout == Layout::Sorted {
            24 + 260 * usize::from(self.partitions)
        } else {
            self.directory_len()
        };
        let mut file = lib.reader(self.text.source, &both).into_view_file(
            index,
            Session::default(),
            header_cap.max(self.limits.max_partition_bytes),
        )?;
        let mut header = file.read_range(
            0..if self.layout == Layout::Sorted {
                24
            } else {
                self.directory_len() as u64
            },
        )?;
        if self.layout == Layout::Sorted {
            let size = Input(&header.bytes[20..]).u32_le()? as usize;
            if !(24..=header_cap).contains(&size) {
                return Err(Error::Invalid("directory size"));
            }
            if size != 24 {
                header
                    .bytes
                    .try_reserve_exact(size - 24)
                    .map_err(|_| Error::Allocation)?;
                header
                    .bytes
                    .extend_from_slice(&file.read_range(24..size as u64)?.bytes);
            }
        }
        let directory = self.directory(&header.bytes, index.output.len)?;
        let mut session = IndexReader {
            search: self,
            file,
            directory,
            check: &|| reader.check_view_access(index),
            failed: false,
        };
        let value = use_index(&mut session)?;
        session.check()?;
        Ok(value)
    }
}

/// Session scoped to the authorized operation in [`Search::with_index`].
/// Metadata and the directory stay pinned. No positive or negative result
/// substitutes for a new authorization check.
pub struct IndexReader<'a, S> {
    search: &'a Search<'a>,
    file: ViewFile<'a, S>,
    directory: Directory,
    check: &'a dyn Fn() -> Result<()>,
    failed: bool,
}
impl<S: Store> IndexReader<'_, S> {
    /// Capacity held by the index reader between queries.
    pub fn buffers(&self) -> super::SearchBuffers {
        let spans = self
            .directory
            .spans
            .capacity()
            .saturating_mul(size_of::<Range<u64>>());
        let keys = self
            .directory
            .keys
            .as_ref()
            .map_or(0, sorted::Keys::capacity_bytes);
        super::SearchBuffers {
            directory_bytes: spans.saturating_add(keys),
            table_bytes: self.file.table_capacity_bytes(),
            frame_bytes: self.file.frame_capacity_bytes(),
            ..Default::default()
        }
    }

    /// Cumulative counters including the directory and metadata.
    pub fn stats(&self) -> ReadStats {
        self.file.stats()
    }

    /// Return one term's locations and the incremental read cost only.
    /// A failed read ends this session. Open another to retry.
    pub fn find(&mut self, term: &str) -> Result<SearchResult> {
        let target = super::query(term)?;
        self.lookup(&target)
    }
    fn check(&self) -> Result<()> {
        if self.failed {
            return Err(Error::Denied);
        }
        (self.check)()
    }
    fn lookup(&mut self, target: &str) -> Result<SearchResult> {
        self.check().inspect_err(|_| self.failed = true)?;
        self.failed = true;
        let part = match &self.directory.keys {
            Some(keys) => keys.select(target),
            None => Some(usize::from(self.search.partition(target))),
        };
        let mut result = SearchResult::new(self.search.text.source.revision, ReadStats::default());
        if let Some(part) = part
            && !self.directory.spans[part].is_empty()
        {
            let span = self.directory.spans[part].clone();
            let partition = self.file.read_range(span)?;
            result.stats = partition.stats;
            self.search
                .lookup(&partition.bytes, &self.directory, part, target, &mut result)?;
        }
        (self.check)()?;
        self.failed = false;
        Ok(result)
    }
}
