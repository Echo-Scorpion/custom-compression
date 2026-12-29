//! Search within an approved text or caption view of one revision.
//! The host must authorize each destination separately.
//!
//! ```
//! use compression_formats::{FormatLimits, Result, search::*};
//! use custom_compression::{Engine, library::*};
//!
//! # fn main() -> Result<()> {
//! let bytes = b"example manual";
//! let revision = Revision {scope:Scope(3),item:17,version:1};
//! let mut store = Library::new(Engine::default(),MemoryStore::default());
//! let producer = |r,_| r == revision;
//! let pin = store.retain(revision,bytes.as_slice(),Retention::default(),&producer)?.pin;
//! let excerpt = page_text(bytes,&[Page{number:5,text:"M-05-03 Clamp"}],
//!     b"reviewed-excerpts-v1", FormatLimits::default())?;
//! let text = excerpt.prepare(&mut store,pin,&producer)?.pin;
//! let search = Search::pages(text,SearchLimits::default())?
//!     .with_layout(Layout::Sorted).with_partitions(8)?;
//! let options=store.view_options();
//! let index = search.prepare(&mut store,options,&producer)?.pin;
//! // In production consult the current user and policy on each call.
//! let approved = |r,a| r == revision &&
//!     (a == Access::View(text.recipe) || a == Access::View(index.recipe));
//! let matches = search.with_index(&store,index,&approved,|session| {
//!     assert!(session.find("05")?.locations.is_empty());
//!     session.find("m-05-03")
//! })?;
//! assert_eq!(matches.locations,[Location::Page(5)]);
//! assert!(store.reader(pin,&approved).restore().is_err());
//! # Ok(()) }
//! ```
mod build;
mod pages;
mod read;
mod text;
use crate::{Error, Result, captions::Transcript};
use custom_compression::{
    digest,
    library::{Authorize, Fidelity, Library, ReadStats, Revision, Store, ViewKind, ViewPin},
};
pub use pages::{Page, page_text};
pub use read::IndexReader;
pub use text::TextReader;

/// Retained capacity of the main heap buffers in a live search session.
/// Excludes temporary storage, results, the backing store, dictionary maps,
/// allocation overhead and stack space. This is not a peak memory bound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SearchBuffers {
    /// Approved UTF-8 text for a scan.
    pub text_bytes: usize,
    /// Addresses and their offsets in the scan.
    pub location_bytes: usize,
    /// Index partition boundaries and lexical separators.
    pub directory_bytes: usize,
    /// Source and recipe tables for an open index.
    pub table_bytes: usize,
    /// The current decoded frame in the index file.
    pub frame_bytes: usize,
}

/// Limits per operation, in addition to the engine's view and read limits.
#[derive(Clone, Copy, Debug)]
pub struct SearchLimits {
    /// Size of the approved, uncompressed text view.
    pub max_text_bytes: usize,
    /// Pages or timed cues in the text.
    pub max_locations: usize,
    /// Unique normalized terms per index.
    pub max_terms: usize,
    /// Pairs of a term and an address per index.
    pub max_postings: usize,
    /// Total size of an uncompressed index.
    pub max_index_bytes: usize,
    /// Maximum size of a single uncompressed partition.
    pub max_partition_bytes: usize,
    /// Distinct locations returned. An additional match sets `truncated`.
    pub max_hits: usize,
}
impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            max_text_bytes: 8 << 20,
            max_locations: 16384,
            max_terms: 100_000,
            max_postings: 1_000_000,
            max_index_bytes: 16 << 20,
            max_partition_bytes: 256 << 10,
            max_hits: 256,
        }
    }
}

/// An address within the pinned revision. No authority to read the destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    /// One-based page number.
    Page(u32),
    /// Half-open interval measured from the beginning of the media.
    Interval { start_ms: u64, end_ms: u64 },
}

#[derive(Debug)]
pub struct SearchResult {
    pub revision: Revision,
    pub locations: Vec<Location>,
    pub truncated: bool,
    pub stats: ReadStats,
}
impl SearchResult {
    fn new(revision: Revision, stats: ReadStats) -> Self {
        Self {
            revision,
            locations: Vec::new(),
            truncated: false,
            stats,
        }
    }
    fn push(&mut self, location: Location, limit: usize) -> Result<()> {
        if self.locations.len() >= limit {
            self.truncated = true;
        } else {
            self.locations
                .try_reserve(1)
                .map_err(|_| Error::Allocation)?;
            self.locations.push(location);
        }
        Ok(())
    }
}

/// Layout is part of the index recipe. Use the same setting for read and write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// Hash partitions keep terms in place across edits.
    #[default]
    Hashed,
    /// Lexical groups share prefixes and collapse repeated address strides.
    Sorted,
}

impl Layout {
    fn marker(self) -> &'static [u8; 4] {
        match self {
            Self::Hashed => b"SIX1",
            Self::Sorted => b"SIX2",
        }
    }
}

// The term count fits u32 and there are at most 256 nonempty groups.
fn ordinal(part: usize, groups: usize, terms: usize) -> usize {
    (part as u64 * terms as u64 / groups as u64) as usize
}

/// Search configuration for exactly one trusted text view.
pub struct Search<'a> {
    track: Option<&'a Transcript>,
    text: ViewPin,
    limits: SearchLimits,
    partitions: u16,
    layout: Layout,
}

impl<'a> Search<'a> {
    pub fn pages(text: ViewPin, limits: SearchLimits) -> Result<Self> {
        if text.spec.kind != ViewKind::TEXT
            || text.spec.fidelity != Fidelity::Derived
            || text.spec.request != digest(pages::REQUEST)
        {
            return Err(Error::Integrity);
        }
        Ok(Self {
            text,
            limits,
            track: None,
            partitions: 16,
            layout: Layout::Hashed,
        })
    }

    pub fn captions(text: ViewPin, track: &'a Transcript, limits: SearchLimits) -> Result<Self> {
        track.check_pin(text)?;
        Ok(Self {
            text,
            limits,
            track: Some(track),
            partitions: 16,
            layout: Layout::Hashed,
        })
    }

    /// Configure the index layout for both preparation and lookup. Use a
    /// power of two between 1 and 256, inclusive. The default is 16.
    pub fn with_partitions(mut self, count: u16) -> Result<Self> {
        if !count.is_power_of_two() || count > 256 {
            return Err(Error::Invalid("search partitions"));
        }
        self.partitions = count;
        Ok(self)
    }

    pub fn with_layout(mut self, layout: Layout) -> Self {
        self.layout = layout;
        self
    }

    fn directory_len(&self) -> usize {
        20 + 4 * self.partitions as usize
    }

    fn partition(&self, term: &str) -> u16 {
        u16::from(digest(term.as_bytes())[0]) & (self.partitions - 1)
    }

    fn spec(&self) -> custom_compression::library::ViewSpec {
        use custom_compression::library::{Selection, ViewSpec};
        let mut request = self.layout.marker().to_vec();
        let (major, minor, patch) = char::UNICODE_VERSION;
        request.extend_from_slice(&[major, minor, patch, u8::from(self.track.is_some())]);
        request.extend_from_slice(&self.partitions.to_le_bytes());
        request.extend(Selection::View(self.text).to_bytes());
        ViewSpec::new(
            ViewKind::SEARCH,
            Fidelity::Derived,
            &request,
            b"whole-term-v1",
        )
    }

    /// Scan the entire approved text for one term. Never read the original.
    pub fn scan<S: Store>(
        &self,
        lib: &Library<S>,
        term: &str,
        authorize: &Authorize<'_>,
    ) -> Result<SearchResult> {
        let query = query(term)?;
        let mut result = SearchResult::new(self.text.source.revision, ReadStats::default());
        result.stats = self.visit(lib, authorize, |location, text| {
            if words(text).any(|word| matches_term(word, &query)) {
                result.push(location, self.limits.max_hits)?;
            }
            Ok(())
        })?;
        Ok(result)
    }

    fn visit<S: Store>(
        &self,
        lib: &Library<S>,
        authorize: &Authorize<'_>,
        mut visitor: impl FnMut(Location, &str) -> Result<()>,
    ) -> Result<ReadStats> {
        let reader = lib.reader(self.text.source, authorize);
        reader.check_view_access(self.text)?;
        if self.text.output.len > self.limits.max_text_bytes as u64 {
            return Err(Error::Limit("approved text bytes"));
        }
        let view = reader.view(self.text)?;
        let mut accept = |location, text: &str| {
            reader.check_view_access(self.text)?;
            visitor(location, text)
        };
        let max = self.limits.max_locations;
        if let Some(track) = self.track {
            let mut count = 0;
            track.visit(&view, |cue| {
                if count >= max {
                    return Err(Error::Limit("caption count"));
                }
                count += 1;
                accept(
                    Location::Interval {
                        start_ms: cue.start_ms,
                        end_ms: cue.end_ms,
                    },
                    cue.text,
                )
            })?;
        } else {
            pages::visit(view.as_ref(), max, accept)?;
        }
        reader.check_view_access(self.text)?;
        Ok(view.stats)
    }
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '-' | '_'))
        .map(|t| t.trim_matches(['-', '_']))
        .filter(|t| !t.is_empty())
}
const MAX_TERM: usize = 255;
fn query(term: &str) -> Result<String> {
    if term.len() > MAX_TERM || words(term).next() != Some(term) {
        return Err(Error::Invalid("search term"));
    }
    let normalized = term.to_lowercase();
    if normalized.len() > MAX_TERM {
        return Err(Error::Limit("lowercase term"));
    }
    Ok(normalized)
}
fn matches_term(word: &str, query: &str) -> bool {
    word.len() <= MAX_TERM
        && if word.is_ascii() {
            word.eq_ignore_ascii_case(query)
        } else {
            word.to_lowercase() == query
        }
}

struct Input<'a>(&'a [u8]);
impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (value, tail) = self
            .0
            .split_at_checked(n)
            .ok_or(Error::Invalid("short search data"))?;
        self.0 = tail;
        Ok(value)
    }
    fn u32_le(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| Error::Invalid("search number"))?,
        ))
    }
    fn finish(self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Error::Invalid("trailing search data"))
        }
    }
}
