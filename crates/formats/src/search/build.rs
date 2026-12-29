//! Build one sorted, delta-coded posting list per normalized term.
mod sorted;
use super::{Layout, Location, MAX_TERM, Search, SearchLimits, words};

struct Encoded {
    bytes: Vec<u8>,
    header: usize,
    offsets: std::ops::Range<usize>,
}
use crate::{Error, Result};
use custom_compression::{
    Identity, StreamOptions,
    library::{Access, Authorize, Library, Piece, Prepared, Store},
};
use std::{borrow::Cow, collections::HashMap};

fn normalized(word: &str) -> Option<Cow<'_, str>> {
    if word.len() > MAX_TERM {
        return None;
    }
    if word
        .bytes()
        .all(|b| b.is_ascii() && !b.is_ascii_uppercase())
    {
        return Some(Cow::Borrowed(word));
    }
    let folded = word.to_lowercase();
    (folded.len() <= MAX_TERM).then_some(Cow::Owned(folded))
}

fn variable(out: &mut Vec<u8>, mut value: u32) {
    while value >= 128 {
        out.push((value as u8 & 127) | 128);
        value >>= 7;
    }
    out.push(value as u8);
}

#[derive(Default)]
struct List {
    count: u32,
    last: Option<Location>,
    bytes: Vec<u8>,
}

impl List {
    fn record(&mut self, location: Location) -> Result<()> {
        let previous = match self.last {
            Some(Location::Page(n)) => u64::from(n),
            Some(Location::Interval { end_ms, .. }) => end_ms,
            None => 0,
        };
        self.count = self.count.checked_add(1).ok_or(Error::Limit("postings"))?;
        self.bytes.try_reserve(10).map_err(|_| Error::Allocation)?;
        // Pages are strictly increasing. Timed cues cannot overlap and
        // the transcript profile caps duration below 360 million ms.
        match location {
            Location::Page(n) => variable(&mut self.bytes, n - previous as u32),
            Location::Interval { start_ms, end_ms } => {
                variable(&mut self.bytes, (start_ms - previous) as u32);
                variable(&mut self.bytes, (end_ms - start_ms) as u32);
            }
        }
        self.last = Some(location);
        Ok(())
    }
}

impl Search<'_> {
    fn write_header(&self, data: &mut Vec<u8>, locations: u32, terms: usize, postings: u32) {
        data.extend_from_slice(self.layout.marker());
        data.extend_from_slice(&self.partitions.to_le_bytes());
        data.extend_from_slice(&u16::from(self.track.is_some()).to_le_bytes());
        for value in [locations, terms as u32, postings] {
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
}

#[derive(Default)]
struct Vocabulary {
    terms: HashMap<String, List>,
    locations: u32,
    postings: u32,
}
impl Vocabulary {
    fn add(&mut self, location: Location, text: &str, limits: SearchLimits) -> Result<()> {
        self.locations = self
            .locations
            .checked_add(1)
            .ok_or(Error::Limit("locations"))?;
        for term in words(text).filter_map(normalized) {
            let list = if let Some(list) = self.terms.get_mut(term.as_ref()) {
                list
            } else {
                if self.terms.len() >= limits.max_terms.min(u32::MAX as usize) {
                    return Err(Error::Limit("terms"));
                }
                self.terms.try_reserve(1).map_err(|_| Error::Allocation)?;
                self.terms.entry(term.into_owned()).or_default()
            };
            if list.last == Some(location) {
                continue;
            }
            if self.postings as usize >= limits.max_postings {
                return Err(Error::Limit("postings"));
            }
            self.postings = self
                .postings
                .checked_add(1)
                .ok_or(Error::Limit("postings"))?;
            list.record(location)?;
        }
        Ok(())
    }

    fn pack(self, search: &Search<'_>, check: impl Fn() -> Result<()>) -> Result<Encoded> {
        if search.layout == Layout::Sorted {
            return self.sorted(search, check);
        }
        let size = search.directory_len();
        let limits = search.limits;
        let cap = limits.max_index_bytes.min(u32::MAX as usize);
        if size > cap {
            return Err(Error::Limit("index bytes"));
        }
        let mut data = Vec::new();
        data.try_reserve_exact(size)
            .map_err(|_| Error::Allocation)?;
        search.write_header(&mut data, self.locations, self.terms.len(), self.postings);
        data.resize(size, 0);
        let mut sorted = Vec::new();
        sorted
            .try_reserve_exact(self.terms.len())
            .map_err(|_| Error::Allocation)?;
        for (word, list) in self.terms {
            sorted.push((search.partition(&word), word, list));
        }
        sorted.sort_unstable_by(|(a, x, _), (b, y, _)| a.cmp(b).then_with(|| x.cmp(y)));
        let mut entries = sorted.into_iter().peekable();
        for p in 0..search.partitions {
            check()?;
            let end = cap.min(data.len().saturating_add(limits.max_partition_bytes));
            while let Some((_, word, list)) = entries.next_if(|e| e.0 == p) {
                let digits = (32 - list.count.leading_zeros()).div_ceil(7) as usize;
                let len = list
                    .bytes
                    .len()
                    .checked_add(1 + word.len() + digits)
                    .filter(|&n| n <= end - data.len())
                    .ok_or(Error::Limit("partition or index bytes"))?;
                data.try_reserve(len).map_err(|_| Error::Allocation)?;
                data.push(word.len() as u8);
                data.extend_from_slice(word.as_bytes());
                variable(&mut data, list.count);
                data.extend_from_slice(&list.bytes);
            }
            let offset = 20 + 4 * p as usize;
            let stop = data.len() as u32;
            data[offset..offset + 4].copy_from_slice(&stop.to_le_bytes());
        }
        Ok(Encoded {
            bytes: data,
            header: size,
            offsets: 20..size,
        })
    }
}

impl Search<'_> {
    /// Build an optional, separately protected index. Requires access to
    /// the text view and the usual producer and original permissions.
    pub fn prepare<S: Store>(
        &self,
        lib: &mut Library<S>,
        options: StreamOptions,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        // Every nonempty partition is at least one byte.
        self.prepare_grouped(lib, options, 1, authorize)
    }

    /// Pack adjacent small partitions into one literal up to `group_bytes`
    /// (1 through the block size). Larger partitions stand alone and split
    /// at the block size. Keep the directory separate. A lookup can decode
    /// adjacent authorized terms in that group. Set engine read limits too.
    pub fn prepare_grouped<S: Store>(
        &self,
        lib: &mut Library<S>,
        options: StreamOptions,
        group_bytes: usize,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        if !(1..=options.block_size).contains(&group_bytes) {
            return Err(Error::Invalid("search group bytes"));
        }
        let privileged = |r, a| {
            authorize(r, a) && authorize(r, Access::Prepare) && authorize(r, Access::Original)
        };
        let mut vocabulary = Vocabulary::default();
        self.visit(lib, &privileged, |loc, text| {
            vocabulary.add(loc, text, self.limits)
        })?;
        let reader = lib.reader(self.text.source, &privileged);
        let Encoded {
            bytes,
            header,
            offsets,
        } = vocabulary.pack(self, || reader.check_view_access(self.text))?;
        let mut parts = Vec::new();
        parts
            .try_reserve_exact(1 + self.partitions as usize)
            .map_err(|_| Error::Allocation)?;
        let mut previous = header;
        let mut start = header;
        parts.push(Piece::Literal(&bytes[..previous]));
        for end in bytes[offsets].chunks_exact(4) {
            let end = u32::from_le_bytes(end.try_into().map_err(|_| Error::Integrity)?) as usize;
            if end - start > group_bytes && previous > start {
                parts.push(Piece::Literal(&bytes[start..previous]));
                start = previous;
            }
            previous = end;
        }
        if previous > start {
            parts.push(Piece::Literal(&bytes[start..previous]));
        }
        lib.prepare_view_with(
            self.text.source,
            self.spec(),
            Identity::of(&bytes),
            &parts,
            options,
            &|r, a| authorize(r, a) && authorize(r, Access::View(self.text.recipe)),
        )
    }
}
