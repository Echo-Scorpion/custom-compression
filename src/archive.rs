//! One-pass production and recovery of the CCS1 format. No seeking or backpatching.
use crate::{Digest, Engine, Error, Identity, Limits, Options, Result, buffer, digest};
use sha2::{Digest as _, Sha256};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;

const MAGIC: &[u8; 4] = b"CCS1";
const END: &[u8; 4] = b"CEND";
const ENTRY: usize = 40;
const FOOTER: usize = 80;
const EMPTY_SIZE: u64 = 8 + FOOTER as u64;

#[derive(Debug, Clone, Copy)]
pub struct StreamOptions {
    pub block_size: usize,
    pub encoding: Options,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            block_size: 256 * 1024,
            encoding: Options::default(),
        }
    }
}

/// Save the root alongside independently trusted metadata for later random access.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct ArchiveReceipt {
    pub original: Identity,
    pub root: Digest,
    pub blocks: u32,
    pub stored_len: u64,
}

struct Index {
    entries: Vec<[u8; ENTRY]>,
    original: Sha256,
    plain: u64,
    stored: u64,
}

impl Index {
    fn new(limits: Limits) -> Result<Self> {
        if EMPTY_SIZE > limits.max_stored_bytes {
            return Err(Error::Limit("archive"));
        }
        Ok(Self {
            entries: Vec::new(),
            original: Sha256::new(),
            plain: 0,
            stored: EMPTY_SIZE,
        })
    }

    fn preflight(&self, limits: Limits, stored: usize) -> Result<u64> {
        if self.entries.len() >= limits.max_chunks as usize {
            return Err(Error::Limit("chunks"));
        }
        if stored > limits.max_encoded_block || stored > u32::MAX as usize {
            return Err(Error::Limit("encoded block"));
        }
        self.stored
            .checked_add(stored as u64 + 4 + ENTRY as u64)
            .filter(|n| *n <= limits.max_stored_bytes)
            .ok_or(Error::Limit("stored bytes"))
    }

    fn record(&mut self, limits: Limits, plain: &[u8], encoded: &[u8]) -> Result<()> {
        if plain.is_empty() {
            return Err(Error::Invalid("empty stream block"));
        }
        self.stored = self.preflight(limits, encoded.len())?;
        self.plain = self
            .plain
            .checked_add(plain.len() as u64)
            .filter(|n| *n <= limits.max_total_bytes)
            .ok_or(Error::Limit("original bytes"))?;
        self.original.update(plain);
        let mut entry = [0; ENTRY];
        entry[..4].copy_from_slice(&(encoded.len() as u32).to_le_bytes());
        entry[4..8].copy_from_slice(&(plain.len() as u32).to_le_bytes());
        entry[8..].copy_from_slice(&digest(encoded));
        self.entries.try_reserve(1).map_err(|_| Error::Allocation)?;
        self.entries.push(entry);
        Ok(())
    }

    fn finish(self) -> (ArchiveReceipt, Vec<[u8; ENTRY]>, [u8; FOOTER]) {
        let original = Identity {
            len: self.plain,
            digest: self.original.finalize().into(),
        };
        let blocks = self.entries.len() as u32;
        let mut footer = [0; FOOTER];
        footer[..4].copy_from_slice(&blocks.to_le_bytes());
        footer[4..12].copy_from_slice(&original.len.to_le_bytes());
        footer[12..44].copy_from_slice(&original.digest);
        footer[76..].copy_from_slice(END);
        let root = index_root(self.entries.as_flattened(), &footer);
        footer[44..76].copy_from_slice(&root);
        (
            ArchiveReceipt {
                original,
                root,
                blocks,
                stored_len: self.stored,
            },
            self.entries,
            footer,
        )
    }
}

fn index_root(index: &[u8], footer: &[u8; FOOTER]) -> Digest {
    Sha256::new()
        .chain_update(MAGIC)
        .chain_update(index)
        .chain_update(&footer[..44])
        .chain_update(END)
        .finalize()
        .into()
}

pub(crate) fn fill(engine: &Engine, input: &mut impl Read, dst: &mut [u8]) -> Result<usize> {
    fill_checked(input, dst, || engine.checkpoint())
}

fn fill_checked(
    input: &mut impl Read,
    mut dst: &mut [u8],
    check: impl Fn() -> Result<()>,
) -> Result<usize> {
    let len = dst.len();
    while !dst.is_empty() {
        check()?;
        match input.read(dst) {
            Ok(0) => break,
            Ok(n) => dst = dst.get_mut(n..).ok_or(Error::Invalid("read count"))?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(len - dst.len())
}

pub(crate) fn read_exact(engine: &Engine, src: &mut impl Read, buf: &mut [u8]) -> Result<()> {
    read_exact_checked(src, buf, || engine.checkpoint())
}

pub(crate) fn read_exact_checked(
    src: &mut impl Read,
    buf: &mut [u8],
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    if fill_checked(src, buf, &check)? != buf.len() {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    check()
}

fn word(engine: &Engine, src: &mut impl Read) -> Result<u32> {
    let mut b = [0; 4];
    read_exact(engine, src, &mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn expect(engine: &Engine, src: &mut impl Read, expected: &[u8]) -> Result<()> {
    let mut scratch = [0; 8192];
    for part in expected.chunks(scratch.len()) {
        read_exact(engine, src, &mut scratch[..part.len()])?;
        if part != &scratch[..part.len()] {
            return Err(Error::Integrity);
        }
    }
    Ok(())
}

/// A stream composed of caller-defined nonempty segments. A failed push poisons
/// the writer. Publish only a completed archive with its returned receipt.
pub struct SegmentWriter<'e, W> {
    engine: &'e Engine,
    dest: W,
    index: Index,
    max_stored_bytes: u64,
    failed: bool,
}
impl<W: Write> SegmentWriter<'_, W> {
    pub fn push(&mut self, bytes: &[u8], options: Options) -> Result<()> {
        self.push_with(bytes, || self.engine.encode(bytes, options))
    }
    pub fn push_sections(
        &mut self,
        bytes: &[u8],
        sections: &[crate::Section],
        options: Options,
    ) -> Result<()> {
        self.push_with(bytes, || {
            self.engine.encode_sections(bytes, sections, options)
        })
    }
    fn push_with(&mut self, bytes: &[u8], encode: impl FnOnce() -> Result<Vec<u8>>) -> Result<()> {
        if self.failed {
            return Err(Error::Invalid("failed writer"));
        }
        self.failed = true;
        self.engine.checkpoint()?;
        let mut limits = self.engine.limits();
        limits.max_stored_bytes = self.max_stored_bytes;
        if bytes.is_empty() {
            return Err(Error::Invalid("empty segment"));
        }
        if bytes.len() as u64 > limits.max_total_bytes - self.index.plain {
            return Err(Error::Limit("original bytes"));
        }
        self.index.preflight(limits, 0)?;
        let frame = encode()?;
        self.index.record(limits, bytes, &frame)?;
        crate::control::write_all(&mut self.dest, &(frame.len() as u32).to_le_bytes(), || {
            self.engine.checkpoint()
        })?;
        crate::control::write_all(&mut self.dest, &frame, || self.engine.checkpoint())?;
        self.engine.checkpoint()?;
        self.failed = false;
        Ok(())
    }
    pub fn finish(self) -> Result<ArchiveReceipt> {
        self.complete(None)
    }

    /// Compare the complete input to an independent pin before writing the
    /// terminator, index or footer. A mismatch leaves an incomplete stage.
    /// Discard the stage on any error, including cancellation or a failed flush.
    pub fn finish_verified(self, expected: Identity) -> Result<ArchiveReceipt> {
        self.complete(Some(expected))
    }

    fn complete(mut self, expected: Option<Identity>) -> Result<ArchiveReceipt> {
        if self.failed {
            return Err(Error::Invalid("failed writer"));
        }
        self.engine.checkpoint()?;
        let (receipt, index, footer) = self.index.finish();
        if expected.is_some_and(|pin| pin != receipt.original) {
            return Err(Error::Integrity);
        }
        crate::control::write_all(&mut self.dest, &[0; 4], || self.engine.checkpoint())?;
        crate::control::write_all(&mut self.dest, index.as_flattened(), || {
            self.engine.checkpoint()
        })?;
        crate::control::write_all(&mut self.dest, &footer, || self.engine.checkpoint())?;
        self.dest.flush()?;
        self.engine.checkpoint()?;
        Ok(receipt)
    }
}

impl Engine {
    pub fn segment_writer<W: Write>(&self, dest: W) -> Result<SegmentWriter<'_, W>> {
        self.segment_writer_bounded(dest, self.limits().max_stored_bytes)
    }

    /// Impose a lower byte ceiling for this operation, including the full
    /// index and footer. The engine's own limits also apply. As with
    /// segment_writer, discard the entire staging object after any error.
    pub fn segment_writer_bounded<W: Write>(
        &self,
        mut dest: W,
        max_stored_bytes: u64,
    ) -> Result<SegmentWriter<'_, W>> {
        self.checkpoint()?;
        let mut limits = self.limits();
        limits.max_stored_bytes = limits.max_stored_bytes.min(max_stored_bytes);
        let index = Index::new(limits)?;
        crate::control::write_all(&mut dest, MAGIC, || self.checkpoint())?;
        Ok(SegmentWriter {
            engine: self,
            dest,
            index,
            max_stored_bytes: limits.max_stored_bytes,
            failed: false,
        })
    }

    /// Write a standalone archive from a reader, buffering one block and an index.
    /// Discard incomplete output on any error. Retain any caller-supplied dictionary separately.
    pub fn pack(
        &self,
        mut src: impl Read,
        dest: impl Write,
        options: StreamOptions,
    ) -> Result<ArchiveReceipt> {
        self.checkpoint()?;
        let limits = self.limits();
        if options.block_size == 0
            || options.block_size > limits.max_block
            || options.block_size > u32::MAX as usize
        {
            return Err(Error::Limit("stream block size"));
        }
        let capacity =
            (options.block_size as u64).min(limits.max_total_bytes.saturating_add(1)) as usize;
        let mut buf = buffer(capacity)?;
        let mut writer = self.segment_writer(dest)?;
        loop {
            self.checkpoint()?;
            let remaining = limits.max_total_bytes - writer.index.plain;
            let read_len = (capacity as u64).min(remaining.saturating_add(1)) as usize;
            let n = fill(self, &mut src, &mut buf[..read_len])?;
            if n == 0 {
                break;
            }
            writer.push(&buf[..n], options.encoding)?;
        }
        writer.finish()
    }

    /// Recover to a private staging sink, checking all blocks, the directory, footer and EOF.
    /// The sink can already contain data on error. Publish only after success and independent
    /// verification. Without an expected identity the checks establish internal consistency only.
    pub fn unpack_to_staging(
        &self,
        mut src: impl Read,
        mut dest: impl Write,
        expected: Option<Identity>,
    ) -> Result<ArchiveReceipt> {
        self.checkpoint()?;
        let limits = self.limits();
        let mut index = Index::new(limits)?;
        expect(self, &mut src, MAGIC)?;
        let ceiling = expected.map_or(limits.max_total_bytes, |id| {
            id.len.min(limits.max_total_bytes)
        });
        loop {
            self.checkpoint()?;
            let len = word(self, &mut src)? as usize;
            if len == 0 {
                break;
            }
            index.preflight(limits, len)?;
            let mut block = buffer(len)?;
            read_exact(self, &mut src, &mut block)?;
            if self.inspect(&block)?.original.len > ceiling - index.plain {
                return Err(Error::Limit("original bytes"));
            }
            let bytes = self.decode_cow(&block)?;
            index.record(limits, &bytes, &block)?;
            crate::control::write_all(&mut dest, &bytes, || self.checkpoint())?;
        }
        let (receipt, index, footer) = index.finish();
        expect(self, &mut src, index.as_flattened())?;
        expect(self, &mut src, &footer)?;
        if fill(self, &mut src, &mut [0])? != 0 {
            return Err(Error::Invalid("archive trailer"));
        }
        if expected.is_some_and(|id| id != receipt.original) {
            return Err(Error::Integrity);
        }
        dest.flush()?;
        self.checkpoint()?;
        Ok(receipt)
    }
}

/// A checked partial read. The byte count excludes the index fetched when opening the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeRead {
    pub bytes: Vec<u8>,
    pub chunks: usize,
    pub stored_bytes: u64,
    /// Dictionary bytes fetched by this operation.
    pub dependency_bytes: u64,
}

pub(crate) fn range_len(range: &Range<u64>, size: u64, limit: usize) -> Result<usize> {
    if range.end > size || range.start > range.end {
        return Err(Error::Invalid("range"));
    }
    let n = range.end - range.start;
    if n > limit as u64 {
        return Err(Error::Limit("range bytes"));
    }
    Ok(n as usize)
}

#[derive(Clone, Copy)]
struct Entry {
    offset: u64,
    start: u64,
    stored: u32,
    plain: u32,
    digest: Digest,
}

pub struct ArchiveReader<'e, R> {
    engine: &'e Engine,
    source: R,
    entries: Vec<Entry>,
    receipt: ArchiveReceipt,
}

impl Engine {
    /// Open with an independently saved index root. Reads only metadata on open.
    pub fn open_archive<R: Read + Seek>(
        &self,
        mut source: R,
        expected: Digest,
    ) -> Result<ArchiveReader<'_, R>> {
        self.checkpoint()?;
        let limits = self.limits();
        let size = source.seek(SeekFrom::End(0))?;
        if size < EMPTY_SIZE {
            return Err(Error::Invalid("truncated archive"));
        }
        if size > limits.max_stored_bytes {
            return Err(Error::Limit("stored bytes"));
        }
        source.seek(SeekFrom::Start(0))?;
        expect(self, &mut source, MAGIC)?;
        let mut footer = [0; FOOTER];
        source.seek(SeekFrom::Start(size - FOOTER as u64))?;
        read_exact(self, &mut source, &mut footer)?;
        if &footer[76..] != END || footer[44..76] != expected {
            return Err(Error::Integrity);
        }
        let count = u32::from_le_bytes(footer[..4].try_into().unwrap());
        let len = u64::from_le_bytes(footer[4..12].try_into().unwrap());
        if count > limits.max_chunks || len > limits.max_total_bytes {
            return Err(Error::Limit("archive index"));
        }
        let index_bytes = (count as usize)
            .checked_mul(ENTRY)
            .ok_or(Error::Limit("index"))?;
        let records_end = size
            .checked_sub(FOOTER as u64 + 4 + index_bytes as u64)
            .filter(|end| *end >= 4)
            .ok_or(Error::Invalid("index size"))?;
        source.seek(SeekFrom::Start(records_end))?;
        expect(self, &mut source, &[0; 4])?;
        let mut table = buffer(index_bytes)?;
        read_exact(self, &mut source, &mut table)?;
        if index_root(&table, &footer) != expected {
            return Err(Error::Integrity);
        }
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count as usize)
            .map_err(|_| Error::Allocation)?;
        let (mut offset, mut start) = (4u64, 0u64);
        for row in table.chunks_exact(ENTRY) {
            let stored = u32::from_le_bytes(row[..4].try_into().unwrap());
            let plain = u32::from_le_bytes(row[4..8].try_into().unwrap());
            limits.check_record(stored, plain)?;
            entries.push(Entry {
                offset,
                start,
                stored,
                plain,
                digest: row[8..].try_into().unwrap(),
            });
            offset = offset
                .checked_add(4 + u64::from(stored))
                .ok_or(Error::Invalid("stored offset"))?;
            start = start
                .checked_add(u64::from(plain))
                .ok_or(Error::Invalid("original offset"))?;
        }
        if start != len || offset != records_end {
            return Err(Error::Invalid("index coverage"));
        }
        let receipt = ArchiveReceipt {
            root: expected,
            original: Identity {
                len,
                digest: footer[12..44].try_into().unwrap(),
            },
            stored_len: size,
            blocks: count,
        };
        self.checkpoint()?;
        Ok(ArchiveReader {
            engine: self,
            source,
            entries,
            receipt,
        })
    }
}

impl<R: Read + Seek> ArchiveReader<'_, R> {
    /// Effective limits, including the work budget for a caller that
    /// assembles one logical read from several independent blocks.
    pub fn limits(&self) -> Limits {
        self.engine.limits()
    }

    pub fn receipt(&self) -> ArchiveReceipt {
        self.receipt
    }

    /// Original byte offsets for one complete segment.
    pub fn segment_span(&self, index: u32) -> Result<Range<u64>> {
        let e = self
            .entries
            .get(index as usize)
            .ok_or(Error::Invalid("segment index"))?;
        Ok(e.start..e.start + u64::from(e.plain))
    }
    /// Validate the segment identity before invoking the caller's schema reader.
    /// Use only for independently meaningful segments with appropriate host authorization.
    pub fn read_segment<T>(
        &mut self,
        index: u32,
        validate: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        let span = self.segment_span(index)?;
        range_len(
            &span,
            self.receipt.original.len,
            self.engine.limits().max_range_bytes,
        )?;
        let data = self.read_block(self.entries[index as usize])?;
        let value = validate(&data)?;
        self.engine.checkpoint()?;
        Ok(value)
    }

    fn read_block(&mut self, entry: Entry) -> Result<Vec<u8>> {
        if u64::from(entry.plain) > self.engine.limits().max_read_work {
            return Err(Error::Limit("read work"));
        }
        self.engine.checkpoint()?;
        self.source.seek(SeekFrom::Start(entry.offset))?;
        if word(self.engine, &mut self.source)? != entry.stored {
            return Err(Error::Integrity);
        }
        let mut frame = buffer(entry.stored as usize)?;
        read_exact(self.engine, &mut self.source, &mut frame)?;
        if digest(&frame) != entry.digest
            || self.engine.inspect(&frame)?.original.len != entry.plain as u64
        {
            return Err(Error::Integrity);
        }
        self.engine.decode(&frame)
    }

    /// Original bytes in all complete blocks a read would decode. This uses
    /// only the verified index, even if the read would exceed its work or
    /// result limit. Empty ranges return themselves, including at EOF.
    pub fn decoded_span(&self, range: Range<u64>) -> Result<Range<u64>> {
        self.engine.checkpoint()?;
        if range.end > self.receipt.original.len || range.start > range.end {
            return Err(Error::Invalid("range"));
        }
        if range.is_empty() {
            return Ok(range);
        }
        Ok(self.covering(&range).1)
    }

    // The index covers every byte exactly once. A valid nonempty range
    // therefore has a first and last block, with no gaps in between.
    fn covering(&self, range: &Range<u64>) -> (Range<usize>, Range<u64>) {
        let first = self
            .entries
            .partition_point(|e| e.start + u64::from(e.plain) <= range.start);
        let end = self.entries.partition_point(|e| e.start < range.end);
        let last = self.entries[end - 1];
        let decoded = self.entries[first].start..last.start + u64::from(last.plain);
        (first..end, decoded)
    }

    /// Verify just the intersecting blocks for an exact half-open range of original bytes.
    pub fn read_range(&mut self, range: Range<u64>) -> Result<RangeRead> {
        self.engine.checkpoint()?;
        let size = range_len(
            &range,
            self.receipt.original.len,
            self.engine.limits().max_range_bytes,
        )?;
        let mut result = RangeRead {
            bytes: Vec::new(),
            chunks: 0,
            stored_bytes: 0,
            dependency_bytes: 0,
        };
        if size == 0 {
            return Ok(result);
        }
        let (blocks, decoded) = self.covering(&range);
        if decoded.end - decoded.start > self.engine.limits().max_read_work {
            return Err(Error::Limit("read work"));
        }
        result
            .bytes
            .try_reserve_exact(size)
            .map_err(|_| Error::Allocation)?;
        for i in blocks {
            let entry = self.entries[i];
            let block = self.read_block(entry)?;
            let begin = range.start.saturating_sub(entry.start) as usize;
            let end = (range.end - entry.start).min(u64::from(entry.plain)) as usize;
            result.bytes.extend_from_slice(&block[begin..end]);
            result.chunks += 1;
            result.stored_bytes += 4 + u64::from(entry.stored);
        }
        if result.bytes.len() != size {
            return Err(Error::Integrity);
        }
        self.engine.checkpoint()?;
        Ok(result)
    }
}

/// Read-only access for file consumers. One decoded block is cached privately.
/// Each read verifies a block on first use. A successful read makes no assertion
/// about the rest of the original. Use full recovery to check the whole identity.
pub struct ArchiveFile<'e, R> {
    archive: ArchiveReader<'e, R>,
    pos: u64,
    cached: Option<(usize, Vec<u8>)>,
}

impl<'e, R: Read + Seek> ArchiveReader<'e, R> {
    pub fn into_file(self) -> ArchiveFile<'e, R> {
        ArchiveFile {
            archive: self,
            pos: 0,
            cached: None,
        }
    }
}

impl<R: Read + Seek> Read for ArchiveFile<'_, R> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let archive = &mut self.archive;
        archive.engine.checkpoint().map_err(io::Error::other)?;
        if dst.is_empty() || self.pos >= archive.receipt.original.len {
            return Ok(0);
        }
        let index = archive
            .entries
            .partition_point(|r| r.start + u64::from(r.plain) <= self.pos);
        let entry = archive.entries[index];
        if self.cached.as_ref().is_none_or(|(idx, _)| *idx != index) {
            self.cached = None;
            let block = archive.read_block(entry).map_err(io::Error::other)?;
            self.cached = Some((index, block));
        }
        let start = (self.pos - entry.start) as usize;
        let available = &self.cached.as_ref().unwrap().1[start..];
        let n = dst.len().min(available.len());
        dst[..n].copy_from_slice(&available[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}
impl<R: Read + Seek> Seek for ArchiveFile<'_, R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.archive.engine.checkpoint().map_err(io::Error::other)?;
        self.pos = crate::control::position(from, self.pos, self.archive.receipt.original.len)?;
        Ok(self.pos)
    }
}
