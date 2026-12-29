//! A short-lived writer scoped to one approved series. All writes still
//! verify the input and compare or create every referenced object.
use super::{Authorize, Boundary, Library, Retained, Retention, Revision, Scope, Store};
use crate::{Digest, Engine, Error, Identity, Options, Result, digest};
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    io::Read,
};

/// Bind the cache to one item and one immutable block encoding configuration.
/// Either cap set to zero disables caching. Entry overhead is additional.
#[derive(Clone, Copy, Debug)]
pub struct SeriesOptions {
    pub scope: Scope,
    pub item: u128,
    pub encoding: Options,
    pub max_bytes: usize,
    pub max_entries: usize,
}

/// Avoided encoder work and current resident frame bytes since the last reset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeriesStats {
    pub reused_encodings: u64,
    pub skipped_bytes: u64,
    pub cache_bytes: usize,
    pub entries: usize,
}

/// One authenticated principal and authorization epoch. End the series on
/// any change of context. Every failed retention clears transient state.
pub struct RevisionSeries<'a, S> {
    library: &'a mut Library<S>,
    options: SeriesOptions,
    authorize: &'a Authorize<'a>,
    cache: Cache,
}

impl<S: Store> Library<S> {
    /// Retain multiple versions of one item with a bounded cache of encoded
    /// frames. The caller can choose new boundaries for each version.
    pub fn series<'a>(
        &'a mut self,
        options: SeriesOptions,
        authorize: &'a Authorize<'a>,
    ) -> RevisionSeries<'a, S> {
        RevisionSeries {
            library: self,
            options,
            authorize,
            cache: Cache::new(options),
        }
    }
}

impl<S: Store> RevisionSeries<'_, S> {
    pub fn stats(&self) -> SeriesStats {
        self.cache.stats
    }
    pub fn clear(&mut self) {
        self.cache = Cache::new(self.options);
    }
    pub fn retain(
        &mut self,
        version: u64,
        input: impl Read,
        expected: Identity,
        boundary: Boundary<'_>,
    ) -> Result<Retained> {
        let spec = self.options;
        let revision = Revision {
            scope: spec.scope,
            item: spec.item,
            version,
        };
        let settings = Retention {
            boundary,
            encoding: spec.encoding,
            expected: Some(expected),
        };
        let outcome = self.library.retain_using(
            revision,
            input,
            settings,
            self.authorize,
            super::retain::Encoding::Series(&mut self.cache),
        );
        if outcome.is_err() {
            self.clear()
        }
        outcome
    }
}

pub(super) struct Encoded<'a> {
    pub bytes: Cow<'a, [u8]>,
    pub hash: Digest,
}
impl Encoded<'_> {
    pub(super) fn new(bytes: Vec<u8>) -> Self {
        Self {
            hash: digest(&bytes),
            bytes: Cow::Owned(bytes),
        }
    }
}
struct Saved {
    hash: Digest,
    bytes: Box<[u8]>,
}

#[derive(Default)]
pub(super) struct Cache {
    max_bytes: usize,
    max_entries: usize,
    frames: HashMap<Identity, Saved>,
    order: VecDeque<Identity>,
    stats: SeriesStats,
}

impl Cache {
    fn new(settings: SeriesOptions) -> Self {
        Self {
            max_bytes: settings.max_bytes,
            max_entries: settings.max_entries,
            ..Self::default()
        }
    }
    fn frame(&self, id: Identity) -> Result<Encoded<'_>> {
        let saved = self.frames.get(&id).ok_or(Error::Invalid("frame index"))?;
        Ok(Encoded {
            bytes: Cow::Borrowed(&saved.bytes),
            hash: saved.hash,
        })
    }
    pub(super) fn encode(
        &mut self,
        engine: &Engine,
        bytes: &[u8],
        encoding: Options,
    ) -> Result<Encoded<'_>> {
        if self.max_entries == 0 || self.max_bytes == 0 {
            return Ok(Encoded::new(engine.encode(bytes, encoding)?));
        }
        engine.checkpoint()?;
        let mut input = crate::block::BlockInput::new(bytes);
        let id = input.identify();
        if self.frames.contains_key(&id) {
            input.check_time(engine)?;
            self.stats.reused_encodings = self.stats.reused_encodings.saturating_add(1);
            self.stats.skipped_bytes = self.stats.skipped_bytes.saturating_add(id.len);
            return self.frame(id);
        }
        let frame = engine.encode_input(input, encoding, engine.limits().max_encoded_block)?;
        if frame.len() > self.max_bytes {
            return Ok(Encoded::new(frame));
        }
        while self.frames.len() >= self.max_entries
            || self.stats.cache_bytes > self.max_bytes - frame.len()
        {
            let oldest = self
                .order
                .pop_front()
                .ok_or(Error::Invalid("frame order"))?;
            let old = self
                .frames
                .remove(&oldest)
                .ok_or(Error::Invalid("frame index"))?;
            self.stats.cache_bytes -= old.bytes.len();
        }
        self.frames.try_reserve(1).map_err(|_| Error::Allocation)?;
        self.order.try_reserve(1).map_err(|_| Error::Allocation)?;
        let saved = Saved {
            hash: digest(&frame),
            bytes: frame.into_boxed_slice(),
        };
        self.stats.cache_bytes += saved.bytes.len();
        self.frames.insert(id, saved);
        self.order.push_back(id);
        self.stats.entries = self.frames.len();
        self.frame(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Limits;
    use std::time::Duration;

    #[test]
    fn checking_an_already_encoded_block_still_observes_the_block_deadline() {
        // Seed the internal cache with the same encoding and a nonzero budget.
        // Public series never switch engines and cannot seed a zero-time cache.
        let settings = SeriesOptions {
            scope: Scope(1),
            item: 4,
            encoding: Options::default(),
            max_bytes: 512,
            max_entries: 2,
        };
        let mut cache = Cache::new(settings);
        cache
            .encode(&Engine::default(), b"stored", settings.encoding)
            .unwrap();
        let late = Engine::new(Limits {
            max_block_time: Some(Duration::ZERO),
            ..Default::default()
        });
        assert!(matches!(
            cache.encode(&late, b"stored", settings.encoding),
            Err(Error::Limit("block time"))
        ));
    }
}
