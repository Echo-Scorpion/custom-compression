use super::{
    Access, PartialRead, ReadStats, Reader, Session, Store, ViewPin,
    delivery::{Delivery, FileBuffer},
    manifest::Manifest,
    recipe::Link,
};
use crate::{Error, Result};
use std::io::{self, Read, Seek, SeekFrom};

/// Source-bound adapter for PDF and media consumers. Each operation rechecks the recipe's
/// authorization. It provides verified ranges. Use Reader::view to verify the whole result.
pub struct ViewFile<'a, S> {
    reader: Reader<'a, S>,
    view: ViewPin,
    manifest: Manifest,
    links: Vec<Link>,
    ends: Vec<u64>,
    buffer: FileBuffer,
    limit: usize,
    session: Session,
    step: usize,
    pos: u64,
    stats: ReadStats,
}

impl<'a, S: Store> Reader<'a, S> {
    /// Authenticate the requested source and view before exposing its length.
    pub fn into_view_file(
        self,
        view: ViewPin,
        mut session: Session,
        step: usize,
    ) -> Result<ViewFile<'a, S>> {
        let step = step.min(self.library.engine.limits().max_range_bytes);
        if step == 0 {
            return Err(Error::Limit("view read size"));
        }
        let (links, size) = self.links(view)?;
        let mut ends = Vec::new();
        ends.try_reserve_exact(links.len())
            .map_err(|_| Error::Allocation)?;
        let mut offset = 0u64;
        for link in &links {
            offset = offset.checked_add(link.len()).ok_or(Error::Integrity)?;
            ends.push(offset);
        }
        let manifest = session.run(self.pin, |_| self.open(Access::View(view.recipe)))?;
        let stats = ReadStats {
            metadata_bytes: manifest.metadata_bytes() as u64 + size as u64,
            ..ReadStats::default()
        };
        Ok(ViewFile {
            reader: self,
            view,
            manifest,
            links,
            ends,
            buffer: FileBuffer::default(),
            limit: 256 * 1024,
            session,
            step,
            pos: 0,
            stats,
        })
    }
}

use crate::control::{io_error, position};

impl<S: Store> ViewFile<'_, S> {
    /// Keep at most one verified, entirely viewable block across calls, up to
    /// this allocated payload size (default 256 KiB). Zero disables buffering.
    /// The immutable validated indexes stay pinned for the life of the file.
    pub fn with_buffer_limit(mut self, bytes: usize) -> Self {
        self.limit = bytes;
        self.buffer = FileBuffer::default();
        self
    }

    fn clear(&mut self) {
        self.buffer = FileBuffer::default();
        self.session.clear();
    }

    fn check(&mut self) -> Result<()> {
        self.reader
            .check_view_access(self.view)
            .inspect_err(|_| self.clear())
    }

    /// Verify an exact interval using the already pinned metadata. Leaves
    /// the Read/Seek cursor unchanged. Each request is bounded by the step
    /// passed at open and the engine range limit. The returned counters
    /// cover this call only. File totals include opening the metadata.
    pub fn read_range(&mut self, span: std::ops::Range<u64>) -> Result<PartialRead> {
        self.check()?;
        let n = crate::archive::range_len(&span, self.view.output.len, self.step)
            .inspect_err(|_| self.clear())?;
        self.checked_window(span.start, n)
    }

    fn checked_window(&mut self, offset: u64, n: usize) -> Result<PartialRead> {
        let part = self.window(offset, n).inspect_err(|_| self.clear())?;
        self.check()?;
        self.stats.accumulate(part.stats);
        Ok(part)
    }

    fn window(&mut self, offset: u64, n: usize) -> Result<PartialRead> {
        self.session.run(self.reader.pin, |session| {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
            let i = self.ends.partition_point(|&end| end <= offset);
            let start = offset - if i == 0 { 0 } else { self.ends[i - 1] };
            let mut read = Delivery::resume(
                &self.reader,
                self.view.recipe,
                &self.manifest,
                &mut self.buffer,
            )
            .caching(session);
            read.links(&self.links[i..], start..start + n as u64, |data, _| {
                bytes.extend_from_slice(data);
                Ok(())
            })?;
            if bytes.len() != n {
                return Err(Error::Integrity);
            }
            let stats = read.finish(&mut self.buffer, self.limit);
            Ok(PartialRead { bytes, stats })
        })
    }

    /// Heap capacity for source parts, dictionary entries, links and end offsets.
    /// Excludes session storage and transient decode work.
    pub fn table_capacity_bytes(&self) -> usize {
        self.manifest
            .table_capacity_bytes()
            .saturating_add(self.links.capacity().saturating_mul(size_of::<Link>()))
            .saturating_add(self.ends.capacity().saturating_mul(size_of::<u64>()))
    }

    /// Capacity of the decoded frame currently held by this file alone.
    pub fn frame_capacity_bytes(&self) -> usize {
        self.buffer.capacity()
    }

    pub fn stats(&self) -> ReadStats {
        self.stats
    }
    pub fn into_session(self) -> Session {
        self.session
    }
}

impl<S: Store> Read for ViewFile<'_, S> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        self.check().map_err(io_error)?;
        let n =
            (dst.len().min(self.step) as u64).min(self.view.output.len.saturating_sub(self.pos));
        if n == 0 {
            return Ok(0);
        }
        let part = self
            .checked_window(self.pos, n as usize)
            .map_err(io_error)?;
        dst[..n as usize].copy_from_slice(&part.bytes);
        self.pos += n;
        Ok(n as usize)
    }
}
impl<S: Store> Seek for ViewFile<'_, S> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.check().map_err(io_error)?;
        self.pos = position(from, self.pos, self.view.output.len).inspect_err(|_| self.clear())?;
        Ok(self.pos)
    }
}
