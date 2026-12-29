use super::{
    Access, Reader, Session, Store,
    manifest::{Manifest, Part},
    read::Decoder,
    recipe::Link,
    session::{Hit, Projection},
};
use crate::{Digest, Error, Identity, Result};
use sha2::{Digest as _, Sha256};
use std::{borrow::Cow, ops::Range};

/// A cached fragment must satisfy the full frame declaration and role even
/// when multiple offsets, views or recipes ask for identical bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Reference {
    pub hash: Digest,
    pub stored: u32,
    pub len: u32,
    pub literal: bool,
}
impl Reference {
    pub(super) fn source(p: Part) -> Self {
        Self {
            hash: p.hash,
            stored: p.stored,
            len: p.len,
            literal: false,
        }
    }
    fn literal(p: Part) -> Self {
        Self {
            literal: true,
            ..Self::source(p)
        }
    }
}

/// Bytes the library read or reused for one operation. Excludes filesystem overhead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadStats {
    pub output_bytes: u64,
    pub reused_bytes: u64,
    pub metadata_bytes: u64,
    pub stored_bytes: u64,
    pub dependency_bytes: u64,
    pub decoded_bytes: u64,
    pub chunks: u64,
}

impl ReadStats {
    /// Saturating counters for a series of independent operations.
    pub fn accumulate(&mut self, r: Self) {
        self.output_bytes = self.output_bytes.saturating_add(r.output_bytes);
        self.reused_bytes = self.reused_bytes.saturating_add(r.reused_bytes);
        self.metadata_bytes = self.metadata_bytes.saturating_add(r.metadata_bytes);
        self.stored_bytes = self.stored_bytes.saturating_add(r.stored_bytes);
        self.dependency_bytes = self.dependency_bytes.saturating_add(r.dependency_bytes);
        self.decoded_bytes = self.decoded_bytes.saturating_add(r.decoded_bytes);
        self.chunks = self.chunks.saturating_add(r.chunks);
    }
    pub fn backing_bytes(self) -> u64 {
        self.metadata_bytes
            .saturating_add(self.stored_bytes)
            .saturating_add(self.dependency_bytes)
    }

    /// Output bytes not supplied by the session. No network protocol is assumed.
    pub fn new_bytes(self) -> u64 {
        self.output_bytes.saturating_sub(self.reused_bytes)
    }
}

struct Decoded {
    id: Reference,
    bytes: Vec<u8>,
    visible: bool,
}

/// Private to a single open view. Unlike a Session, this never leaves its handle.
#[derive(Default)]
pub(super) struct FileBuffer(Option<Decoded>);

impl FileBuffer {
    pub(super) fn capacity(&self) -> usize {
        self.0.as_ref().map_or(0, |frame| frame.bytes.capacity())
    }
}

pub(super) struct Delivery<'a, 'r, S> {
    session: Option<&'a mut Session>,
    reader: &'a Reader<'r, S>,
    action: Access,
    manifest: Cow<'a, Manifest>,
    decoder: Decoder<'r>,
    last: Option<Decoded>,
    budget: u64,
    pub stats: ReadStats,
}
impl<'a, 'r, S: Store> Delivery<'a, 'r, S> {
    pub fn open(reader: &'a Reader<'r, S>, action: Access) -> Result<Self> {
        let manifest = reader.open(action)?;
        let size = manifest.metadata_bytes();
        let mut read = Self::new(reader, action, Cow::Owned(manifest));
        read.stats.metadata_bytes = size as u64;
        Ok(read)
    }
    pub(super) fn new(
        reader: &'a Reader<'r, S>,
        action: Access,
        manifest: Cow<'a, Manifest>,
    ) -> Self {
        let decoder = Decoder::new(&reader.library.engine);
        Self {
            reader,
            action,
            manifest,
            decoder,
            last: None,
            budget: if action == Access::Original {
                reader.library.engine.limits().max_total_bytes
            } else {
                reader.library.engine.limits().max_read_work
            },
            stats: ReadStats::default(),
            session: None,
        }
    }

    pub fn resume(
        reader: &'a Reader<'r, S>,
        recipe: Digest,
        manifest: &'a Manifest,
        buffer: &mut FileBuffer,
    ) -> Self {
        let mut read = Self::new(reader, Access::View(recipe), Cow::Borrowed(manifest));
        read.last = buffer.0.take();
        read
    }

    pub fn finish(self, buffer: &mut FileBuffer, limit: usize) -> ReadStats {
        buffer.0 = self
            .last
            .filter(|b| b.visible && b.bytes.capacity() <= limit);
        self.stats
    }

    pub fn within(mut self, budget: u64) -> Self {
        self.budget = self.budget.min(budget);
        self
    }
    pub fn caching(mut self, session: &'a mut Session) -> Self {
        self.session = Some(session);
        self
    }

    /// A newly read literal can displace the last source block. Charge its
    /// full length during admission even if the same literal happens to repeat.
    pub fn reserve_work(&mut self, amount: u64) -> Result<()> {
        self.last = None;
        self.stats.decoded_bytes = self
            .stats
            .decoded_bytes
            .checked_add(amount)
            .filter(|&n| n <= self.budget)
            .ok_or(Error::Limit("read work"))?;
        Ok(())
    }
    fn load(&mut self, p: Reference, visible: bool) -> Result<()> {
        if let Some(b) = &mut self.last
            && b.id == p
        {
            b.visible |= visible;
            return Ok(());
        }
        self.reserve_work(u64::from(p.len))?;
        let bytes = self
            .reader
            .part(&self.manifest, &mut self.decoder, p, self.action)?;
        self.stats.chunks += 1;
        self.stats.stored_bytes = self
            .stats
            .stored_bytes
            .checked_add(u64::from(p.stored))
            .ok_or(Error::Limit("stored bytes"))?;
        self.stats.dependency_bytes = self.decoder.fetched;
        self.last = Some(Decoded {
            id: p,
            bytes,
            visible,
        });
        Ok(())
    }

    fn part(
        &mut self,
        p: Reference,
        mut range: Range<usize>,
        visible: bool,
        emit: &mut impl FnMut(&[u8], Option<u64>) -> Result<()>,
    ) -> Result<()> {
        self.stats.output_bytes = self
            .stats
            .output_bytes
            .checked_add(range.len() as u64)
            .ok_or(Error::Limit("output size"))?;
        while !range.is_empty() {
            self.reader.check(self.action)?;
            let hit = self
                .session
                .as_ref()
                .map_or(Hit::Gap(range.end), |s| s.lookup(p, range.clone()));
            match hit {
                Hit::Cached(bytes, back) => {
                    emit(bytes, back)?;
                    self.stats.reused_bytes += bytes.len() as u64;
                    range.start += bytes.len();
                }
                Hit::Gap(end) => {
                    self.load(p, visible)?;
                    let bytes = self
                        .last
                        .as_ref()
                        .unwrap()
                        .bytes
                        .get(range.start..end)
                        .ok_or(Error::Integrity)?;
                    emit(bytes, None)?;
                    if let Some(session) = self.session.as_mut() {
                        session.remember(p, range.start, bytes, self.action != Access::Original)?
                    }
                    range.start = end;
                }
            }
        }
        Ok(())
    }

    // Borrowing is possible only for an exact interval within a single
    // previously delivered fragment. Do not combine unrelated cache entries.
    pub(super) fn projection(&mut self, span: &Range<u64>) -> Result<Option<Projection>> {
        let index = self.manifest.first_part(span.start);
        let Some(part) = self.manifest.parts.get(index) else {
            return Ok(None);
        };
        if span.end > part.start + u64::from(part.len) {
            return Ok(None);
        }
        let local = (span.start - part.start) as usize..(span.end - part.start) as usize;
        let Some(projection) = self
            .session
            .as_ref()
            .and_then(|cache| cache.projection(Reference::source(*part), local))
        else {
            return Ok(None);
        };
        self.reader.check(self.action)?;
        self.stats.reused_bytes = span.end - span.start;
        self.stats.output_bytes = self.stats.reused_bytes;
        Ok(Some(projection))
    }

    pub fn source(
        &mut self,
        span: Range<u64>,
        emit: &mut impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        self.source_window(span.clone(), span, &mut |bytes, _| emit(bytes))
    }

    fn source_window(
        &mut self,
        span: Range<u64>,
        approved: Range<u64>,
        emit: &mut impl FnMut(&[u8], Option<u64>) -> Result<()>,
    ) -> Result<()> {
        if span.start > span.end || span.end > self.manifest.original.len {
            return Err(Error::Invalid("source span"));
        }
        if span.is_empty() {
            return Ok(());
        }
        let first = self.manifest.first_part(span.start);
        for index in first..self.manifest.parts.len() {
            let p = self.manifest.parts[index];
            if p.start >= span.end {
                break;
            }
            let lo = span.start.saturating_sub(p.start) as usize;
            let hi = (span.end - p.start).min(u64::from(p.len)) as usize;
            // Retain a whole source block across calls only if one approved
            // link covers it entirely. Otherwise discard it after this read.
            let visible = p.start >= approved.start && p.start + u64::from(p.len) <= approved.end;
            self.part(Reference::source(p), lo..hi, visible, emit)?;
        }
        Ok(())
    }

    /// Perform complete output verification on a fresh delivery, with or
    /// without a session. Staging must never accept an unverified recipe.
    pub fn verify_links(
        &mut self,
        links: &[Link],
        expected: Identity,
        mut emit: impl FnMut(&[u8], Option<u64>) -> Result<()>,
    ) -> Result<()> {
        let mut hash = Sha256::new();
        self.links(links, 0..expected.len, |data, back| {
            hash.update(data);
            emit(data, back)
        })?;
        if self.stats.output_bytes != expected.len
            || Digest::from(hash.finalize()) != expected.digest
        {
            return Err(Error::Integrity);
        }
        self.reader.check(self.action)
    }

    pub fn links(
        &mut self,
        links: &[Link],
        span: Range<u64>,
        mut emit: impl FnMut(&[u8], Option<u64>) -> Result<()>,
    ) -> Result<()> {
        let mut pos = 0;
        for &link in links {
            if pos >= span.end {
                break;
            }
            let next = pos + link.len();
            if next > span.start {
                let lo = span.start.saturating_sub(pos);
                let hi = next.min(span.end) - pos;
                match link {
                    Link::Source { start, len } => {
                        self.source_window(start + lo..start + hi, start..start + len, &mut emit)?
                    }
                    Link::Literal(p) => self.part(
                        Reference::literal(p),
                        lo as usize..hi as usize,
                        true,
                        &mut emit,
                    )?,
                }
            }
            pos = next;
        }
        self.reader.check(self.action)
    }
}
