use super::{Location, Search, SearchResult, matches_term, query, words};
use crate::{Error, Result};
use custom_compression::library::{Authorize, Library, ReadStats, Revision, Store};

/// An approved, in-memory scan confined to a single operation.
pub struct TextReader<'a> {
    revision: Revision,
    limit: usize,
    text: String,
    ends: Vec<(Location, usize)>,
    check: &'a dyn Fn() -> Result<()>,
    failed: bool,
    stats: ReadStats,
}

impl TextReader<'_> {
    /// Capacity held by the scan between queries.
    pub fn buffers(&self) -> super::SearchBuffers {
        super::SearchBuffers {
            text_bytes: self.text.capacity(),
            location_bytes: self
                .ends
                .capacity()
                .saturating_mul(size_of::<(Location, usize)>()),
            ..Default::default()
        }
    }

    /// Only opening this session requires a storage read.
    pub fn stats(&self) -> ReadStats {
        self.stats
    }

    /// Search a fresh term without loading the text again.
    pub fn find(&mut self, term: &str) -> Result<SearchResult> {
        let query = query(term)?;
        if self.failed {
            return Err(Error::Denied);
        }
        self.failed = true;
        (self.check)()?;
        let mut result = SearchResult::new(self.revision, ReadStats::default());
        let mut offset = 0;
        for &(location, end) in &self.ends {
            (self.check)()?;
            let text = &self.text[offset..end];
            if words(text).any(|word| matches_term(word, &query)) {
                result.push(location, self.limit)?;
                if result.truncated {
                    break;
                }
            }
            offset = end;
        }
        (self.check)()?;
        self.failed = false;
        Ok(result)
    }
}

impl Search<'_> {
    /// Validate and parse the approved text once for several live queries.
    /// The scan copies the text and stores one end offset and address per
    /// location. See [TextReader::buffers] for capacities including spare
    /// space. The operation must stay within one principal's session.
    pub fn with_text<S: Store, T>(
        &self,
        lib: &Library<S>,
        authorize: &Authorize<'_>,
        use_text: impl FnOnce(&mut TextReader<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut contents = String::new();
        let mut ends = Vec::new();
        let stats = self.visit(lib, authorize, |loc, text| {
            if ends.is_empty() {
                // The view has now passed the byte cap, identity and access checks.
                contents
                    .try_reserve_exact(self.text.output.len as usize)
                    .map_err(|_| Error::Allocation)?;
            }
            contents
                .try_reserve(text.len())
                .map_err(|_| Error::Allocation)?;
            contents.push_str(text);
            ends.try_reserve(1).map_err(|_| Error::Allocation)?;
            ends.push((loc, contents.len()));
            Ok(())
        })?;
        let reader = lib.reader(self.text.source, authorize);
        let mut session = TextReader {
            revision: self.text.source.revision,
            limit: self.limits.max_hits,
            text: contents,
            ends,
            check: &|| reader.check_view_access(self.text),
            failed: false,
            stats,
        };
        let output = use_text(&mut session)?;
        if session.failed {
            return Err(Error::Denied);
        }
        reader.check_view_access(self.text)?;
        Ok(output)
    }
}
