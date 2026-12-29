use super::manifest::{DICTIONARY, Dictionaries};
use super::series::{Cache, Encoded};
use super::{
    Access, Authorize, Boundary, ChunkPlan, Key, Library, Pin, Revision, Store,
    chunks::Chunks,
    manifest::{ENTRY, HEADER, Manifest, Part},
};
use crate::{Error, Identity, Options, Result, digest};
use sha2::{Digest as _, Sha256};
use std::io::Read;

/// The candidate original chunk or view literal. The host may select an encoding based on
/// trusted offsets or the actual input. Keep private dictionaries scoped.
pub struct Chunk<'a> {
    /// Zero-based original chunk number, or literal block number within a view.
    pub index: u32,
    /// Start in the logical original or view. Includes preceding original
    /// ranges in a view, although these do not increment the literal index.
    pub offset: u64,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug)]
pub struct Retention<'a> {
    pub boundary: Boundary<'a>,
    pub encoding: Options,
    pub expected: Option<Identity>,
}
impl Default for Retention<'_> {
    fn default() -> Self {
        Self {
            boundary: Boundary::Fixed(256 * 1024),
            encoding: Options::default(),
            expected: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Retained {
    pub pin: Pin,
    pub chunks: u32,
    pub created_chunks: u32,
    pub reused_chunks: u32,
    pub manifest_bytes: u64,
    pub dictionary_bytes: u64,
    /// New physical object bytes, excluding filesystem overhead.
    pub added_bytes: u64,
    /// All logical references, including repetitions, and one manifest.
    pub referenced_bytes: u64,
}

pub(super) enum Encoding<'a> {
    Fixed,
    Choose(&'a mut dyn FnMut(Chunk<'_>) -> Result<ChunkPlan>),
    Series(&'a mut Cache),
}

impl<S: Store> Library<S> {
    /// Stream into immutable chunks and publish the manifest last. Keep the returned
    /// pin separately. A failed write may leave unreferenced chunks for later collection.
    pub fn retain(
        &mut self,
        revision: Revision,
        input: impl Read,
        settings: Retention<'_>,
        authorize: &Authorize<'_>,
    ) -> Result<Retained> {
        self.retain_using(revision, input, settings, authorize, Encoding::Fixed)
    }
    /// Select a separate block policy for each chunk. The callback replaces settings.encoding.
    pub fn retain_with(
        &mut self,
        revision: Revision,
        input: impl Read,
        settings: Retention<'_>,
        authorize: &Authorize<'_>,
        mut choose: impl FnMut(Chunk<'_>) -> Result<Options>,
    ) -> Result<Retained> {
        self.retain_planned(revision, input, settings, authorize, |chunk| {
            choose(chunk).map(ChunkPlan::Block)
        })
    }
    /// Encode a whole chunk or process its regions under one block identity.
    /// The trusted callback replaces `settings.encoding`. It sees only the
    /// current chunk and must bound its own memory and execution time.
    pub fn retain_planned(
        &mut self,
        revision: Revision,
        input: impl Read,
        settings: Retention<'_>,
        authorize: &Authorize<'_>,
        mut choose: impl FnMut(Chunk<'_>) -> Result<ChunkPlan>,
    ) -> Result<Retained> {
        self.retain_using(
            revision,
            input,
            settings,
            authorize,
            Encoding::Choose(&mut choose),
        )
    }
    pub(super) fn retain_using(
        &mut self,
        revision: Revision,
        mut input: impl Read,
        settings: Retention<'_>,
        authorize: &Authorize<'_>,
        mut mode: Encoding<'_>,
    ) -> Result<Retained> {
        self.check(revision, Access::Retain, authorize)?;
        let limits = self.engine.limits();
        if HEADER > limits.max_manifest_bytes || HEADER as u64 > limits.max_stored_bytes {
            return Err(Error::Limit("manifest"));
        }
        let mut parts = Vec::new();
        let mut dictionaries = Dictionaries::new();
        let mut dictionary_bytes = 0u64;
        let mut metadata = HEADER;
        let mut hash = Sha256::new();
        let mut len = 0;
        let mut added = 0;
        let mut created = 0;
        let mut total = HEADER as u64;
        let ceiling = settings.expected.map_or(limits.max_total_bytes, |x| {
            x.len.min(limits.max_total_bytes)
        });
        let mut chunks = Chunks::new(settings.boundary, limits, ceiling)?;
        loop {
            self.check(revision, Access::Retain, authorize)?;
            let bytes = chunks.next(&self.engine, &mut input, len, parts.len())?;
            let n = bytes.len();
            if n == 0 {
                break;
            }
            metadata = metadata
                .checked_add(ENTRY)
                .ok_or(Error::Limit("manifest bytes"))?;
            if parts.len() >= limits.max_chunks as usize || metadata > limits.max_manifest_bytes {
                return Err(Error::Limit("chunks"));
            }
            let plan = match &mut mode {
                Encoding::Choose(choose) => {
                    self.check(revision, Access::Retain, authorize)?;
                    let chosen = choose(Chunk {
                        index: parts.len() as u32,
                        offset: len,
                        bytes,
                    })?;
                    self.check(revision, Access::Retain, authorize)?;
                    chosen
                }
                _ => ChunkPlan::Block(settings.encoding),
            };
            let options = plan.options();
            let Encoded {
                bytes: frame,
                hash: id,
            } = match &mut mode {
                Encoding::Series(cache) => cache.encode(&self.engine, bytes, options)?,
                _ => Encoded::new(plan.encode(&self.engine, bytes)?),
            };
            if frame.len() > u32::MAX as usize {
                return Err(Error::Limit("stored part"));
            }
            total = total
                .checked_add(ENTRY as u64 + frame.len() as u64)
                .filter(|t| *t <= limits.max_stored_bytes)
                .ok_or(Error::Limit("stored bytes"))?;
            if options.dictionary.is_some()
                && let Some(id) = self.engine.inspect(&frame)?.dictionary
                && !dictionaries.contains_key(&id)
            {
                let dict = self.engine.dictionary(crate::CodecId::ZSTD, Some(id))?;
                metadata = metadata
                    .checked_add(DICTIONARY)
                    .ok_or(Error::Limit("manifest bytes"))?;
                if metadata > limits.max_manifest_bytes || dict.len() > u32::MAX as usize {
                    return Err(Error::Limit("dictionary index"));
                }
                dictionary_bytes = dictionary_bytes
                    .checked_add(dict.len() as u64)
                    .filter(|n| *n <= limits.max_dictionary_set as u64)
                    .ok_or(Error::Limit("dictionary set"))?;
                total = total
                    .checked_add(DICTIONARY as u64 + dict.len() as u64)
                    .filter(|t| *t <= limits.max_stored_bytes)
                    .ok_or(Error::Limit("stored bytes"))?;
                self.check(revision, Access::Retain, authorize)?;
                if self
                    .store
                    .create(Key::Dictionary(revision.scope, id), dict)?
                {
                    added += dict.len() as u64
                }
                dictionaries.insert(id, dict.len() as u32);
            }
            self.check(revision, Access::Retain, authorize)?;
            if self.store.create(Key::Block(revision.scope, id), &frame)? {
                created += 1;
                added += frame.len() as u64;
            }
            parts.try_reserve(1).map_err(|_| Error::Allocation)?;
            parts.push(Part {
                start: len,
                len: n as u32,
                stored: frame.len() as u32,
                hash: id,
            });
            hash.update(bytes);
            len += n as u64;
        }
        let original = Identity {
            len,
            digest: hash.finalize().into(),
        };
        if settings.expected.is_some_and(|id| id != original) {
            return Err(Error::Integrity);
        }
        let chunks = parts.len() as u32;
        let bytes = Manifest::encode(revision, original, &parts, &dictionaries)?;
        let pin = Pin {
            revision,
            original,
            manifest: digest(&bytes),
        };
        self.check(revision, Access::Retain, authorize)?;
        if self.store.create(Key::Manifest(revision), &bytes)? {
            added += bytes.len() as u64;
        }
        self.check(revision, Access::Retain, authorize)?;
        Ok(Retained {
            pin,
            chunks,
            created_chunks: created,
            reused_chunks: chunks - created,
            manifest_bytes: bytes.len() as u64,
            dictionary_bytes,
            added_bytes: added,
            referenced_bytes: total,
        })
    }
}
