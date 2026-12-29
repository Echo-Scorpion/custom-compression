mod cache;
mod file;
mod resume;
use super::{
    JobEntry, JobGate, JobReceipt,
    catalog::Catalog,
    layout::{self, FOOTER, MAGIC},
    portable,
};
use crate::{
    Digest, Engine, Error, Identity, Result, TransformId, archive::read_exact, buffer,
    control::write_all, digest,
};
use crate::{
    RangeRead,
    archive::range_len,
    library::{PartialRead, ReadStats},
};
use cache::Buffer;
pub use cache::JobCacheStats;
pub use file::JobFile;
pub use resume::{JobDownload, JobDownloadOptions, PartialFrame};
use sha2::{Digest as _, Sha256};
use std::{
    io::{Read, Seek, SeekFrom, Write},
    ops::Range,
};

/// Selective reader for one independently pinned offline pack.
pub struct JobReader<'a, R> {
    engine: &'a Engine,
    gate: JobGate<'a>,
    src: R,
    catalog: Catalog,
    receipt: JobReceipt,
}

struct SealedCatalog {
    index: Vec<u8>,
    footer: [u8; FOOTER],
}

impl Engine {
    /// Authenticate the catalog and check every entry's current permission.
    /// Each selected block is verified on demand. Call verify for a full scan.
    pub fn open_job<'a, R: Read + Seek>(
        &'a self,
        src: R,
        root: Digest,
        gate: JobGate<'a>,
    ) -> Result<JobReader<'a, R>> {
        let (reader, _) = self.open_catalog(src, root, gate)?;
        Ok(reader)
    }

    fn open_catalog<'a, R: Read + Seek>(
        &'a self,
        mut src: R,
        root: Digest,
        gate: JobGate<'a>,
    ) -> Result<(JobReader<'a, R>, SealedCatalog)> {
        self.checkpoint()?;
        let size = src.seek(SeekFrom::End(0))?;
        if size < 4 + FOOTER as u64 || size > self.limits().max_stored_bytes {
            return Err(Error::Limit("job size"));
        }
        src.rewind()?;
        let mut magic = [0; 4];
        read_exact(self, &mut src, &mut magic)?;
        if &magic != MAGIC {
            return Err(Error::Invalid("job magic"));
        }
        src.seek(SeekFrom::Start(size - FOOTER as u64))?;
        let mut footer = [0; FOOTER];
        read_exact(self, &mut src, &mut footer)?;
        let receipt = JobReceipt::parse(&footer, size)?;
        if receipt.root != root {
            return Err(Error::Integrity);
        }
        let n = receipt.index_size(self.limits())?;
        src.seek(SeekFrom::Start(receipt.data_end(n)?))?;
        let mut index = buffer(n)?;
        read_exact(self, &mut src, &mut index)?;
        if layout::index_root(&index, &footer[..FOOTER - 36]) != root {
            return Err(Error::Integrity);
        }
        let catalog = Catalog::parse(&index, receipt, self)?;
        let reader = JobReader {
            engine: self,
            src,
            catalog,
            gate,
            receipt,
        };
        reader.entries()?;
        Ok((reader, SealedCatalog { index, footer }))
    }
}

impl<R: Read + Seek> JobReader<'_, R> {
    pub fn receipt(&self) -> Result<JobReceipt> {
        self.entries()?;
        Ok(self.receipt)
    }
    pub fn entries(&self) -> Result<&[JobEntry]> {
        for &entry in &self.catalog.entries {
            self.gate.check(self.engine, self.receipt.job, entry)?;
        }
        Ok(&self.catalog.entries)
    }
    pub fn entry(&self, index: usize) -> Result<JobEntry> {
        let entry = *self
            .catalog
            .entries
            .get(index)
            .ok_or(Error::Invalid("job entry"))?;
        self.gate.check(self.engine, self.receipt.job, entry)?;
        Ok(entry)
    }

    /// Check all entry identities, including their order and repeated references.
    pub fn verify(&mut self) -> Result<JobReceipt> {
        self.entries()?;
        for i in 0..self.catalog.entries.len() {
            self.restore_to_staging(i, std::io::sink())?;
        }
        self.receipt()
    }

    /// Check only the blocks needed by this range. The caller needs permission
    /// for the complete entry. An untouched block might still be damaged.
    pub fn read_range(&mut self, index: usize, range: Range<u64>) -> Result<RangeRead> {
        let PartialRead { bytes, stats } = self.window(index, range, &mut Buffer::new(0, 0))?;
        Ok(RangeRead {
            bytes,
            chunks: stats.chunks as usize,
            stored_bytes: stats.stored_bytes,
            dependency_bytes: 0,
        })
    }
    fn window(
        &mut self,
        index: usize,
        range: Range<u64>,
        cache: &mut Buffer,
    ) -> Result<PartialRead> {
        let entry = self.entry(index)?;
        let limits = self.engine.limits();
        let n = range_len(&range, entry.output.len, limits.max_range_bytes)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
        let stats = self.deliver(index, range, limits.max_read_work, cache, |part, _| {
            bytes.extend_from_slice(part);
            Ok(())
        })?;
        self.entry(index)?;
        Ok(PartialRead { bytes, stats })
    }

    /// Recover to a private sink and discard the sink on any failure, including
    /// expiry or withdrawal while writing. No path is read from the pack.
    pub fn restore_to_staging(&mut self, index: usize, mut out: impl Write) -> Result<JobEntry> {
        let entry = self.entry(index)?;
        let (engine, gate, job) = (self.engine, self.gate, self.receipt.job);
        let check = || gate.check(engine, job, entry);
        let mut hash = Some(Sha256::new());
        self.deliver(
            index,
            0..entry.output.len,
            entry.output.len,
            &mut Buffer::new(0, 0),
            |data, whole| {
                if let Some(identity) = whole {
                    if identity != entry.output {
                        return Err(Error::Integrity);
                    }
                    hash = None;
                } else {
                    hash.as_mut().ok_or(Error::Integrity)?.update(data);
                }
                write_all(&mut out, data, check)
            },
        )?;
        if hash.is_some_and(|h| Digest::from(h.finalize()) != entry.output.digest) {
            return Err(Error::Integrity);
        }
        check()?;
        out.flush()?;
        check()?;
        Ok(entry)
    }
    fn deliver(
        &mut self,
        index: usize,
        span: Range<u64>,
        budget: u64,
        cache: &mut Buffer,
        mut emit: impl FnMut(&[u8], Option<Identity>) -> Result<()>,
    ) -> Result<ReadStats> {
        let entry = self.entry(index)?;
        let mut stats = ReadStats::default();
        if span.is_empty() {
            return Ok(stats);
        }
        let links = &self.catalog.links;
        let start = links.partition_point(|link| {
            link.entry < index
                || (link.entry == index
                    && link.start + u64::from(self.catalog.parts[link.block].len) <= span.start)
        });
        for link in &links[start..] {
            if link.entry != index || link.start >= span.end {
                break;
            }
            self.gate.check(self.engine, self.receipt.job, entry)?;
            let p = self.catalog.parts[link.block];
            let mut decoded = None;
            let block = cache.visit(link.block, || {
                stats.decoded_bytes = stats
                    .decoded_bytes
                    .checked_add(p.len.into())
                    .filter(|&n| n <= budget)
                    .ok_or(Error::Limit("job read work"))?;
                self.src.seek(SeekFrom::Start(p.start))?;
                let mut frame = buffer(p.stored as usize)?;
                crate::archive::read_exact_checked(&mut self.src, &mut frame, || {
                    self.gate.check(self.engine, self.receipt.job, entry)
                })?;
                if digest(&frame) != p.hash {
                    return Err(Error::Integrity);
                }
                let bytes = self.engine.decode_where(&frame, None, |info| {
                    if !portable(info.codec)
                        || info.transform != TransformId::NONE
                        || info.dictionary.is_some()
                        || info.original.len != u64::from(p.len)
                    {
                        return Err(Error::Invalid("job block"));
                    }
                    decoded = Some(info.original);
                    Ok(())
                })?;
                stats.stored_bytes = stats
                    .stored_bytes
                    .checked_add(p.stored.into())
                    .ok_or(Error::Limit("job backing bytes"))?;
                stats.chunks += 1;
                Ok(bytes)
            })?;
            let lo = span.start.saturating_sub(link.start) as usize;
            let hi = (span.end - link.start).min(p.len.into()) as usize;
            let slice = &block[lo..hi];
            self.gate.check(self.engine, self.receipt.job, entry)?;
            // A successful decode verifies this exact identity. Only pass it
            // through when the slice is the entire logical entry. Cache hits,
            // repeated references and smaller spans supply no such evidence.
            let whole = decoded
                .filter(|id| id.len == entry.output.len && slice.len() as u64 == entry.output.len);
            emit(slice, whole)?;
            stats.output_bytes += slice.len() as u64;
        }
        if stats.output_bytes != span.end - span.start {
            return Err(Error::Integrity);
        }
        Ok(stats)
    }
}
