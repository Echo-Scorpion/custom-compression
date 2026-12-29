//! Optional storage of overlapping layouts over the same immutable original.
//! Ordinary library operations still authenticate the full encoded frame and
//! apply their own grants. The backend itself belongs to the storage owner.
mod index;
mod stage;
use super::{Key, Pin, Scope, Store, manifest::Manifest};
use crate::{
    CodecId, Control, Digest, Engine, Error, Identity, Result, TransformId, archive, block,
};
use index::Span;
use std::{
    io::{Read, Seek, SeekFrom},
    sync::Mutex,
};

/// Keep this binding in a protected catalog. It carries no authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceBinding {
    pub pin: Pin,
    pub index: Identity,
}

/// Additional limits on one layout. Ordinary engine limits still apply.
#[derive(Clone, Copy, Debug)]
pub struct SourceLimits {
    /// Encoded index, separately bounded by the engine's metadata limit.
    pub max_index_bytes: usize,
    /// Encoded manifest, temporary parsed manifest and source lookup table together.
    pub max_table_bytes: usize,
    pub max_views: usize,
    /// Total bytes hashed as complete view outputs, including repeated ranges.
    pub max_view_bytes: u64,
    /// Cumulative original and selected view decoding during staging.
    pub max_decoded_bytes: u64,
    /// Cumulative bytes offered to the supplemental store, including repeats.
    pub max_supplement_bytes: u64,
}
impl Default for SourceLimits {
    fn default() -> Self {
        Self {
            max_index_bytes: 16 << 20,
            max_table_bytes: 64 << 20,
            max_views: 64,
            max_view_bytes: 64 << 30,
            max_decoded_bytes: 128 << 30,
            max_supplement_bytes: 80 << 30,
        }
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceStats {
    /// Exact bytes written to the source sink, including nonmapped data.
    pub source_bytes: u64,
    /// Number of original occurrences served by source spans.
    pub mapped_chunks: u32,
    /// Full view output lengths, including repeated ranges.
    pub view_bytes: u64,
    /// Original plus complete selected view verification.
    pub decoded_bytes: u64,
    /// Bytes offered to the supplemental store, including repeated objects.
    pub offered_bytes: u64,
    /// New objects by byte size, excluding the source, index and trusted bindings.
    pub added_bytes: u64,
}

/// Publish together only after all private outputs are durable and verified.
#[derive(Debug)]
pub struct SourceLayout {
    pub binding: SourceBinding,
    pub index: Vec<u8>,
    pub stats: SourceStats,
}

struct LoadedManifest {
    raw: Vec<u8>,
    parsed: Manifest,
    span_budget: usize,
}

impl SourceLimits {
    fn load(
        self,
        engine: &Engine,
        pin: Pin,
        store: &impl Store,
        check: impl Fn() -> Result<()>,
    ) -> Result<LoadedManifest> {
        let cap = self
            .table_cap(engine, 0)?
            .min(engine.limits().metadata_cap());
        check()?;
        let raw = store.get(Key::Manifest(pin.revision), cap)?;
        check()?;
        let remaining = self.table_cap(engine, raw.capacity())?;
        let parsed = Manifest::parse(&raw, pin, engine.limits(), remaining)?;
        let span_budget = remaining - parsed.table_capacity_bytes();
        Ok(LoadedManifest {
            raw,
            parsed,
            span_budget,
        })
    }
}

/// Read-only storage for one layout of one revision. The source must remain
/// immutable. Use independent cursors per layout or worker. The manifest is
/// held in memory and the source cursor is serialized within a handle.
pub struct SourceStore<S, R> {
    binding: SourceBinding,
    manifest: Vec<u8>,
    spans: Vec<Span>,
    source: Mutex<R>,
    extra: S,
    control: Option<Control>,
}

impl<S: Store, R: Read + Seek> SourceStore<S, R> {
    /// Privileged metadata open. Validate the catalog binding, index, manifest
    /// and source length. Payload integrity is checked by Library on access.
    /// Use a fresh audited source before publishing. No content grant is implied.
    pub fn open(
        engine: &Engine,
        binding: SourceBinding,
        index: &[u8],
        mut source: R,
        extra: S,
        limits: SourceLimits,
    ) -> Result<Self> {
        engine.checkpoint()?;
        if index.len() > limits.index_cap(engine) {
            return Err(Error::Limit("source index"));
        }
        binding.index.verify(index)?;
        let pin = binding.pin;
        let loaded = limits.load(engine, pin, &extra, || engine.checkpoint())?;
        let spans = index::table(engine, &loaded.parsed, binding, index, loaded.span_budget)?;
        engine.checkpoint()?;
        if source.seek(SeekFrom::End(0))? != pin.original.len {
            return Err(Error::Integrity);
        }
        engine.checkpoint()?;
        Ok(Self {
            binding,
            manifest: loaded.raw,
            spans,
            source: Mutex::new(source),
            extra,
            control: engine.control(),
        })
    }

    /// Resident vector capacities including the encoded manifest. Excludes
    /// caller storage, backend internals, fixed fields and in-flight reads.
    pub fn table_capacity_bytes(&self) -> usize {
        self.manifest.capacity() + self.spans.capacity() * size_of::<Span>()
    }

    /// Privileged whole-file audit. Check every source byte, even repeated
    /// occurrences and bytes whose stored representation uses a different
    /// method. Audit ordinary supplemental objects and views separately.
    pub fn verify_source(&self) -> Result<Identity> {
        self.checkpoint()?;
        let expected = self.binding.pin.original;
        let mut source = self.cursor()?;
        if source.seek(SeekFrom::End(0))? != expected.len {
            return Err(Error::Integrity);
        }
        super::store::verify_at(&mut *source, 0, expected, || self.checkpoint())?;
        if source.seek(SeekFrom::End(0))? != expected.len {
            return Err(Error::Integrity);
        }
        self.checkpoint()?;
        Ok(expected)
    }

    fn cursor(&self) -> Result<std::sync::MutexGuard<'_, R>> {
        let guard = self
            .source
            .lock()
            .map_err(|_| Error::Invalid("source cursor"))?;
        self.checkpoint()?;
        Ok(guard)
    }

    fn checkpoint(&self) -> Result<()> {
        self.control.as_ref().map_or(Ok(()), Control::check)
    }

    fn frame(&self, span: &Span, cap: usize) -> Result<Vec<u8>> {
        // Manifest parsing checked the complete size against the engine cap.
        let n = span.len as usize;
        let len = block::HEADER + n + block::CHECK;
        if len > cap {
            return Err(Error::Limit("stored object"));
        }
        let mut out = crate::buffer(len)?;
        block::write_header(
            &mut out,
            CodecId::STORE,
            TransformId::NONE,
            false,
            Identity {
                len: n as u64,
                digest: span.plain,
            },
            span.len,
            span.len,
        );
        out[len - block::CHECK..].copy_from_slice(&span.crc);
        let mut source = self.cursor()?;
        if source.seek(SeekFrom::Start(span.start))? != span.start {
            return Err(Error::Integrity);
        }
        archive::read_exact_checked(
            &mut *source,
            &mut out[block::HEADER..block::HEADER + n],
            || self.checkpoint(),
        )?;
        Ok(out)
    }
}

impl<S: Store, R: Read + Seek> Store for SourceStore<S, R> {
    fn get(&self, key: Key, cap: usize) -> Result<Vec<u8>> {
        self.checkpoint()?;
        let revision = self.binding.pin.revision;
        if key.scope() != revision.scope {
            return Err(Error::Missing);
        }
        match key {
            Key::Manifest(r) => {
                if r != revision {
                    return Err(Error::Missing);
                }
                if self.manifest.len() > cap {
                    return Err(Error::Limit("stored object"));
                }
                let mut bytes = crate::buffer(self.manifest.len())?;
                bytes.copy_from_slice(&self.manifest);
                return Ok(bytes);
            }
            Key::Block(_, digest) => {
                if let Ok(i) = self.spans.binary_search_by_key(&digest, |s| s.hash) {
                    return self.frame(&self.spans[i], cap);
                }
            }
            _ => {}
        }
        let bytes = self.extra.get(key, cap)?;
        self.checkpoint()?;
        Ok(bytes)
    }

    fn get_literal(&self, scope: Scope, hash: Digest, cap: usize) -> Result<Vec<u8>> {
        self.checkpoint()?;
        if scope != self.binding.pin.revision.scope {
            return Err(Error::Missing);
        }
        let bytes = self.extra.get_literal(scope, hash, cap)?;
        self.checkpoint()?;
        Ok(bytes)
    }

    fn create(&mut self, _: Key, _: &[u8]) -> Result<bool> {
        Err(Error::Denied)
    }
}
