use super::{SourceBinding, SourceLimits};
use crate::{Digest, Engine, Error, Result, block, library::manifest::Manifest, wire::Input};

const HEADER: usize = 40;
const ENTRY: usize = 40;

/// One entry per verbatim occurrence. Its key and offsets come exclusively
/// from the authenticated manifest, never from the supplied storage cursor.
#[derive(Clone, Copy)]
pub(super) struct Span {
    pub hash: Digest,
    pub start: u64,
    pub len: u32,
    pub plain: Digest,
    pub crc: [u8; block::CHECK],
}

pub(super) struct Builder {
    bytes: Vec<u8>,
    count: u32,
}

impl Builder {
    pub fn new(hash: Digest, parts: usize, cap: usize) -> Result<Self> {
        if cap < HEADER {
            return Err(Error::Limit("source index"));
        }
        let max = HEADER + parts.min((cap - HEADER) / ENTRY) * ENTRY;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(max)
            .map_err(|_| Error::Allocation)?;
        if bytes.capacity() > cap {
            return Err(Error::Limit("source index"));
        }
        bytes.extend_from_slice(b"CMI1");
        bytes.extend_from_slice(&hash);
        bytes.extend_from_slice(&0u32.to_le_bytes());
        Ok(Self { bytes, count: 0 })
    }

    /// Called only for a verified, untransformed Store frame.
    pub fn add(&mut self, ordinal: u32, frame: &[u8]) -> Result<()> {
        if self.bytes.capacity() - self.bytes.len() < ENTRY {
            return Err(Error::Limit("source index"));
        }
        self.bytes.extend_from_slice(&ordinal.to_le_bytes());
        self.bytes.extend_from_slice(&frame[24..block::HEADER]);
        self.bytes
            .extend_from_slice(&frame[frame.len() - block::CHECK..]);
        self.count += 1;
        Ok(())
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.bytes[36..HEADER].copy_from_slice(&self.count.to_le_bytes());
        self.bytes
    }
}

pub(super) fn table(
    engine: &Engine,
    manifest: &Manifest,
    binding: SourceBinding,
    bytes: &[u8],
    remaining: usize,
) -> Result<Vec<Span>> {
    let mut src = Input(bytes);
    src.expect(b"CMI1")?;
    if src.array::<32>()? != binding.pin.manifest {
        return Err(Error::Integrity);
    }
    let count = src.u32()? as usize;
    if count > manifest.parts.len() || count.checked_mul(ENTRY) != Some(src.0.len()) {
        return Err(Error::Invalid("source entry count"));
    }
    let mut rows = Vec::new();
    let max = remaining / size_of::<Span>();
    if count > max {
        return Err(Error::Limit("source tables"));
    }
    rows.try_reserve_exact(count)
        .map_err(|_| Error::Allocation)?;
    if rows.capacity() > max {
        return Err(Error::Limit("source tables"));
    }
    let mut last = None;
    for _ in 0..count {
        engine.checkpoint()?;
        let ordinal = src.u32()? as usize;
        let p = manifest
            .parts
            .get(ordinal)
            .ok_or(Error::Invalid("source ordinal"))?;
        if last.is_some_and(|i| ordinal <= i)
            || p.stored as usize - block::HEADER - block::CHECK != p.len as usize
        {
            return Err(Error::Invalid("source entry"));
        }
        last = Some(ordinal);
        rows.push(Span {
            hash: p.hash,
            start: p.start,
            len: p.len,
            plain: src.array()?,
            crc: src.array()?,
        });
    }
    src.finish()?;
    rows.sort_unstable_by_key(|p| (p.hash, p.start));
    for pair in rows.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if a.hash == b.hash && (a.len, a.plain, a.crc) != (b.len, b.plain, b.crc) {
            return Err(Error::Integrity);
        }
    }
    rows.dedup_by_key(|p| p.hash);
    Ok(rows)
}

impl SourceLimits {
    pub(crate) fn index_cap(self, engine: &Engine) -> usize {
        self.max_index_bytes.min(engine.limits().metadata_cap())
    }
    pub(super) fn table_cap(self, engine: &Engine, raw: usize) -> Result<usize> {
        self.max_table_bytes
            .min(engine.limits().max_working_bytes)
            .checked_sub(raw)
            .ok_or(Error::Limit("source tables"))
    }
}
