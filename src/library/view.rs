use super::{
    Access, Authorize, Chunk, ChunkPlan, Key, Library, Pin, ReadStats, Reader, Session, Store,
    VerifiedOriginal,
    delivery::Delivery,
    manifest::Part,
    recipe::{self, Link, Piece, ViewPin, ViewSpec},
};
use crate::{Digest, Error, Identity, Result, StreamOptions, archive::range_len, digest};
use sha2::{Digest as _, Sha256};
use std::{io::Write, ops::Range};

/// Choose the maximum size and encoding of each new literal block.
/// Each literal piece starts a new block, even after a short piece.
/// The producer callback must restrict its own resources.
pub struct LiteralPlan<'a> {
    pub block_size: usize,
    pub choose: &'a mut dyn FnMut(Chunk<'_>) -> Result<ChunkPlan>,
}

#[derive(Debug, Clone, Copy)]
pub struct Prepared {
    pub pin: ViewPin,
    /// New object contents, including the recipe when first created.
    pub added_bytes: u64,
    /// Bytes in the recipe itself, including when reused.
    pub recipe_bytes: u64,
    /// Output bytes supplied by original ranges.
    pub source_bytes: u64,
    /// Total referenced stored bytes in literal frames, including headers.
    pub literal_bytes: u64,
}
impl Prepared {
    /// Output bytes supplied by literals after decoding.
    pub fn literal_output_bytes(&self) -> u64 {
        self.pin.output.len.saturating_sub(self.source_bytes)
    }
}

#[derive(Debug)]
pub struct VerifiedView {
    pin: ViewPin,
    bytes: Vec<u8>,
    pub stats: ReadStats,
}
impl VerifiedView {
    pub fn pin(&self) -> ViewPin {
        self.pin
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}
impl AsRef<[u8]> for VerifiedView {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl<S: Store> Library<S> {
    /// Default view block size, clipped to this engine's limit.
    pub fn view_options(&self) -> StreamOptions {
        let mut options = StreamOptions::default();
        options.block_size = self.engine.limits().max_block.min(options.block_size);
        options
    }

    /// Privileged producer operation. The independent output identity must come
    /// from the approved rendition. It is checked before creating a recipe.
    pub fn prepare_view(
        &mut self,
        source: Pin,
        spec: ViewSpec,
        output: Identity,
        pieces: &[Piece<'_>],
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        self.prepare_view_with(source, spec, output, pieces, self.view_options(), authorize)
    }

    /// Use an explicit block size and encoder for literal pieces only.
    /// Smaller blocks reduce seek work at the cost of extra references and headers.
    /// Literals are independent of all external dictionaries.
    pub fn prepare_view_with(
        &mut self,
        source: Pin,
        spec: ViewSpec,
        output: Identity,
        pieces: &[Piece<'_>],
        options: StreamOptions,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        if options.encoding.dictionary.is_some() {
            self.check(source.revision, Access::Prepare, authorize)?;
            return Err(Error::Invalid("dictionary-backed literal"));
        }
        self.prepare_view_planned(
            source,
            spec,
            output,
            pieces,
            LiteralPlan {
                block_size: options.block_size,
                choose: &mut |_| Ok(ChunkPlan::Block(options.encoding)),
            },
            authorize,
        )
    }

    /// Choose an ordinary block or a group of adjacent sections for each
    /// literal block. No dictionary may be needed to recover a literal.
    /// The chooser runs after checking the complete approved output.
    pub fn prepare_view_planned(
        &mut self,
        source: Pin,
        spec: ViewSpec,
        output: Identity,
        pieces: &[Piece<'_>],
        plan: LiteralPlan<'_>,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        self.check(source.revision, Access::Prepare, authorize)?;
        let limits = self.engine.limits();
        let split = plan.block_size;
        if output.len > limits.max_total_bytes
            || pieces.len() > limits.max_chunks as usize
            || split == 0
            || split > limits.max_block
            || split > u32::MAX as usize
        {
            return Err(Error::Limit("view size"));
        }
        let mut count = 0usize;
        let mut meta = recipe::HEADER;
        let mut length = 0u64;
        for piece in pieces {
            let (n, entries, entry_size) = match piece {
                Piece::Source(span) if span.end <= source.original.len && !span.is_empty() => {
                    (span.end - span.start, 1, recipe::SOURCE_BYTES)
                }
                Piece::Literal(bytes) if !bytes.is_empty() => (
                    bytes.len() as u64,
                    bytes.len().div_ceil(split),
                    recipe::LITERAL_BYTES,
                ),
                _ => return Err(Error::Invalid("view piece")),
            };
            length = length
                .checked_add(n)
                .filter(|&n| n <= output.len)
                .ok_or(Error::Integrity)?;
            count = count
                .checked_add(entries)
                .filter(|&n| n <= limits.max_chunks as usize)
                .ok_or(Error::Limit("view pieces"))?;
            meta = meta
                .checked_add(
                    entry_size
                        .checked_mul(entries)
                        .ok_or(Error::Limit("view metadata"))?,
                )
                .ok_or(Error::Limit("view metadata"))?;
        }
        if length != output.len {
            return Err(Error::Integrity);
        }
        if meta > limits.max_manifest_bytes || meta as u64 > limits.max_stored_bytes {
            return Err(Error::Limit("view metadata"));
        }
        let source_bytes = {
            let reader = self.reader(source, authorize);
            let mut read = Delivery::open(&reader, Access::Prepare)?;
            let mut hash = Sha256::new();
            for piece in pieces {
                reader.check(Access::Prepare)?;
                match piece {
                    Piece::Source(span) => read.source(span.clone(), &mut |bytes| {
                        hash.update(bytes);
                        Ok(())
                    })?,
                    Piece::Literal(bytes) => {
                        read.reserve_work(bytes.len() as u64)?;
                        hash.update(bytes)
                    }
                }
            }
            if Digest::from(hash.finalize()) != output.digest {
                return Err(Error::Integrity);
            }
            read.stats.output_bytes
        };
        let mut metadata = Vec::new();
        metadata
            .try_reserve_exact(meta)
            .map_err(|_| Error::Allocation)?;
        recipe::header(source, spec, output, count as u32, &mut metadata);
        let mut added_bytes = 0;
        let mut literal_bytes = 0u64;
        let (mut index, mut offset) = (0, 0);
        for piece in pieces {
            match piece {
                Piece::Source(span) => {
                    let len = span.end - span.start;
                    offset += len;
                    Link::Source {
                        start: span.start,
                        len,
                    }
                    .write(&mut metadata)
                }
                Piece::Literal(bytes) => {
                    for data in bytes.chunks(split) {
                        self.check(source.revision, Access::Prepare, authorize)?;
                        let chosen = (plan.choose)(Chunk {
                            index,
                            offset,
                            bytes: data,
                        })?;
                        self.check(source.revision, Access::Prepare, authorize)?;
                        if chosen.options().dictionary.is_some() {
                            return Err(Error::Invalid("dictionary-backed literal"));
                        }
                        let frame = chosen.encode(&self.engine, data)?;
                        // The preflight already bounded both running totals.
                        offset += data.len() as u64;
                        index += 1;
                        let n =
                            u32::try_from(frame.len()).map_err(|_| Error::Limit("view literal"))?;
                        literal_bytes = literal_bytes
                            .checked_add(n as u64)
                            .filter(|&v| v <= limits.max_stored_bytes - meta as u64)
                            .ok_or(Error::Limit("view storage"))?;
                        let hash = digest(&frame);
                        self.check(source.revision, Access::Prepare, authorize)?;
                        if self
                            .store
                            .create(Key::Block(source.revision.scope, hash), &frame)?
                        {
                            added_bytes += n as u64;
                        }
                        Link::Literal(Part {
                            start: 0,
                            len: data.len() as u32,
                            stored: n,
                            hash,
                        })
                        .write(&mut metadata);
                    }
                }
            }
        }
        if metadata.len() != meta || offset != output.len {
            return Err(Error::Integrity);
        }
        let recipe = digest(&metadata);
        let pin = ViewPin {
            source,
            spec,
            output,
            recipe,
        };
        self.check(source.revision, Access::Prepare, authorize)?;
        if self
            .store
            .create(Key::Recipe(source.revision.scope, recipe), &metadata)?
        {
            added_bytes += meta as u64;
        }
        self.check(source.revision, Access::Prepare, authorize)?;
        Ok(Prepared {
            pin,
            added_bytes,
            recipe_bytes: meta as u64,
            source_bytes,
            literal_bytes,
        })
    }
}

#[derive(Debug)]
pub struct Completion {
    pub original: VerifiedOriginal,
    pub stats: ReadStats,
}

/// A checked result and the corresponding operation's counters.
#[derive(Debug)]
pub struct RangeOutput<B> {
    pub bytes: B,
    pub stats: ReadStats,
}
/// A partial result that owns its bytes.
pub type PartialRead = RangeOutput<Vec<u8>>;

#[derive(Debug)]
pub struct Staged {
    pub original: Identity,
    pub stats: ReadStats,
}

impl<S: Store> Reader<'_, S> {
    /// Finish a download with an identity check, even on a full cache hit.
    pub fn complete(&self, session: &mut Session) -> Result<Completion> {
        session.run(self.pin, |session| {
            let original = self.pin.original;
            let mut read = Delivery::open(self, Access::Original)?.caching(session);
            let mut bytes = self.output(&(0..original.len), original.len)?;
            read.source(0..original.len, &mut |b| {
                bytes.extend_from_slice(b);
                Ok(())
            })?;
            original.verify(&bytes)?;
            self.check(Access::Original)?;
            Ok(Completion {
                original: VerifiedOriginal {
                    pin: self.pin,
                    bytes,
                },
                stats: read.stats,
            })
        })
    }

    /// Reuse verified session fragments while staging a complete original.
    /// The private sink must be discarded on every error.
    pub fn complete_to_staging(&self, session: &mut Session, stage: impl Write) -> Result<Staged> {
        let stats = self.stage(None, session, stage)?;
        Ok(Staged {
            original: self.pin.original,
            stats,
        })
    }

    /// Assemble and check a full view into private staging, subject to the view work cap.
    pub fn view_to_staging(
        &self,
        pin: ViewPin,
        session: &mut Session,
        stage: impl Write,
    ) -> Result<ReadStats> {
        self.stage(Some(pin), session, stage)
    }

    fn stage(
        &self,
        pin: Option<ViewPin>,
        session: &mut Session,
        mut stage: impl Write,
    ) -> Result<ReadStats> {
        session.run(self.pin, |session| {
            let (stats, action) = self.visit(pin, session, u64::MAX, |action, data, _| {
                crate::control::write_all(&mut stage, data, || self.check(action))
            })?;
            stage.flush()?;
            self.check(action)?;
            Ok(stats)
        })
    }
    pub(super) fn visit(
        &self,
        pin: Option<ViewPin>,
        session: &mut Session,
        budget: u64,
        mut emit: impl FnMut(Access, &[u8], Option<u64>) -> Result<()>,
    ) -> Result<(ReadStats, Access)> {
        let (action, expected, links, meta) = if let Some(view) = pin {
            let (links, size) = self.links(view)?;
            (Access::View(view.recipe), view.output, links, size)
        } else {
            let original = self.pin.original;
            (
                Access::Original,
                original,
                vec![Link::Source {
                    start: 0,
                    len: original.len,
                }],
                0,
            )
        };
        let mut read = Delivery::open(self, action)?
            .within(budget)
            .caching(session);
        read.stats.metadata_bytes += meta as u64;
        read.verify_links(&links, expected, |data, back| emit(action, data, back))?;
        Ok((read.stats, action))
    }
    fn output(&self, span: &Range<u64>, len: u64) -> Result<Vec<u8>> {
        let n = range_len(span, len, self.library.engine.limits().max_range_bytes)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
        Ok(bytes)
    }

    /// Recheck cancellation, source binding and live access during work on an
    /// already verified view. This does not load or authenticate any data.
    pub fn check_view_access(&self, pin: ViewPin) -> Result<()> {
        self.check(Access::View(pin.recipe))?;
        if pin.source != self.pin {
            return Err(Error::Integrity);
        }
        Ok(())
    }

    pub(super) fn links(&self, pin: ViewPin) -> Result<(Vec<Link>, usize)> {
        self.check_view_access(pin)?;
        let limits = self.library.engine.limits();
        let metadata = self.library.store.get(
            Key::Recipe(pin.source.revision.scope, pin.recipe),
            limits.metadata_cap(),
        )?;
        let links = recipe::parse(&metadata, pin, limits)?;
        Ok((links, metadata.len()))
    }
    /// Read an approved result. Access to one recipe never permits arbitrary source spans.
    pub fn view(&self, pin: ViewPin) -> Result<VerifiedView> {
        self.view_in(pin, &mut Session::default())
    }
    pub fn view_in(&self, pin: ViewPin, session: &mut Session) -> Result<VerifiedView> {
        session.run(self.pin, |session| {
            let part = self.assemble(pin, 0..pin.output.len, session)?;
            pin.output.verify(&part.bytes)?;
            self.check(Access::View(pin.recipe))?;
            Ok(VerifiedView {
                pin,
                bytes: part.bytes,
                stats: part.stats,
            })
        })
    }
    /// Verify just the dependencies of an interval of the approved result.
    pub fn view_range(
        &self,
        pin: ViewPin,
        span: Range<u64>,
        session: &mut Session,
    ) -> Result<PartialRead> {
        session.run(self.pin, |session| self.assemble(pin, span, session))
    }
    fn assemble(
        &self,
        pin: ViewPin,
        span: Range<u64>,
        session: &mut Session,
    ) -> Result<PartialRead> {
        let (links, size) = self.links(pin)?;
        let action = Access::View(pin.recipe);
        let mut bytes = self.output(&span, pin.output.len)?;
        let expected = span.end - span.start;
        let mut read = Delivery::open(self, action)?.caching(session);
        read.stats.metadata_bytes += size as u64;
        read.links(&links, span, |data, _| {
            bytes.extend_from_slice(data);
            Ok(())
        })?;
        if bytes.len() as u64 != expected {
            return Err(Error::Integrity);
        }
        Ok(PartialRead {
            bytes,
            stats: read.stats,
        })
    }
}
