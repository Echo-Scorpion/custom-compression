//! Reuse one verified original manifest. A session carries only bytes
//! released by successful, individually approved operations.
use super::{
    Access, PartialRead, RangeOutput, ReadStats, Reader, Session, Store, delivery::Delivery,
    manifest::Manifest,
};
use crate::{Error, Result, archive::range_len};
use std::{borrow::Cow, ops::Range};

/// Server-side reader for a single immutable pin and principal. Construct
/// with [Reader::into_range_reader]. Keep the handle and its statistics
/// private. Discard it on logout or a change of policy or source.
pub struct RangeReader<'a, S> {
    reader: Reader<'a, S>,
    session: Session,
    manifest: Option<Manifest>,
    max_table_bytes: usize,
    stats: ReadStats,
}

impl<'a, S: Store> Reader<'a, S> {
    /// Keep verified chunk and dictionary indexes for subsequent ranges.
    /// This does no I/O. The first range pays for the manifest. The table
    /// limit covers the retained vectors, separately from block work, the
    /// incoming serialized manifest, output, session and allocator overhead.
    pub fn into_range_reader(
        self,
        mut session: Session,
        max_table_bytes: usize,
    ) -> RangeReader<'a, S> {
        session.bind(self.pin);
        RangeReader {
            reader: self,
            session,
            manifest: None,
            max_table_bytes,
            stats: ReadStats::default(),
        }
    }

    /// Read one original range, opening its manifest anew even on a session hit.
    pub fn read_range_in(&self, span: Range<u64>, session: &mut Session) -> Result<PartialRead> {
        self.exact_range(span, session, &mut None, usize::MAX, collect)
    }

    fn exact_range<T>(
        &self,
        span: Range<u64>,
        session: &mut Session,
        index: &mut Option<Manifest>,
        cap: usize,
        emit: impl FnOnce(&mut Delivery<'_, '_, S>, Range<u64>, usize) -> Result<T>,
    ) -> Result<RangeOutput<T>> {
        session.run(self.pin, |session| {
            let action = Access::Range {
                start: span.start,
                end: span.end,
            };
            let mut fetched = 0;
            let manifest = match index {
                Some(cached) => {
                    self.check(action)?;
                    cached
                }
                None => {
                    let opened = self.open_with_table_limit(action, cap)?;
                    fetched = opened.metadata_bytes() as u64;
                    index.insert(opened)
                }
            };
            let n = range_len(
                &span,
                manifest.original.len,
                self.library.engine.limits().max_range_bytes,
            )?;
            let mut read = Delivery::new(self, action, Cow::Borrowed(manifest)).caching(session);
            read.stats.metadata_bytes = fetched;
            let bytes = emit(&mut read, span, n)?;
            if read.stats.output_bytes != n as u64 {
                return Err(Error::Integrity);
            }
            self.check(action)?;
            Ok(RangeOutput {
                bytes,
                stats: read.stats,
            })
        })
    }
}

fn collect<S: Store>(
    read: &mut Delivery<'_, '_, S>,
    span: Range<u64>,
    n: usize,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
    read.source(span, &mut |data| {
        if data.len() > n - bytes.len() {
            return Err(Error::Integrity);
        }
        bytes.extend_from_slice(data);
        Ok(())
    })?;
    if bytes.len() != n {
        return Err(Error::Integrity);
    }
    Ok(bytes)
}

// Protect caller storage until the operation, including the last access
// check, succeeds. Never clear unrelated bytes or charge work for a huge
// destination beyond the requested interval.
struct Pending<'a> {
    buffer: &'a mut [u8],
    written: usize,
}

impl Pending<'_> {
    fn copy<S: Store>(
        &mut self,
        read: &mut Delivery<'_, '_, S>,
        span: Range<u64>,
        n: usize,
    ) -> Result<()> {
        let output = self
            .buffer
            .get_mut(..n)
            .ok_or(Error::Limit("destination"))?;
        read.source(span, &mut |data| {
            let end = self
                .written
                .checked_add(data.len())
                .ok_or(Error::Integrity)?;
            output
                .get_mut(self.written..end)
                .ok_or(Error::Integrity)?
                .copy_from_slice(data);
            self.written = end;
            Ok(())
        })?;
        if self.written != n {
            return Err(Error::Integrity);
        }
        Ok(())
    }

    fn commit(mut self) -> usize {
        std::mem::take(&mut self.written)
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.buffer[..self.written].fill(0);
    }
}

enum Selected {
    Hit(super::session::Projection),
    Copy(Vec<u8>),
    Empty,
}

impl<S: Store> RangeReader<'_, S> {
    /// Check live authority for the exact interval every time, including
    /// cache hits. Any failure drops both the index and cached fragments.
    /// Per-operation counters include metadata only when it was fetched.
    pub fn read_range(&mut self, span: Range<u64>) -> Result<PartialRead> {
        self.read_with(span, collect)
    }

    /// Borrow only a complete hit in one fragment, or an empty slice.
    /// All other reads return an owned vector. A session miss may cache
    /// fragments for later operations. A borrow keeps this handle busy
    /// until its last use. Recheck permission at actual release.
    pub fn read_range_cow(&mut self, span: Range<u64>) -> Result<RangeOutput<Cow<'_, [u8]>>> {
        let part = self.read_with(span, |read, span, n| {
            if n == 0 {
                return Ok(Selected::Empty);
            }
            if let Some(hit) = read.projection(&span)? {
                return Ok(Selected::Hit(hit));
            }
            collect(read, span, n).map(Selected::Copy)
        })?;
        let bytes = match part.bytes {
            Selected::Hit(hit) => Cow::Borrowed(self.session.project(hit)),
            Selected::Copy(bytes) => Cow::Owned(bytes),
            Selected::Empty => Cow::Borrowed(&[][..]),
        };
        Ok(RangeOutput {
            bytes,
            stats: part.stats,
        })
    }

    /// Write only the approved bytes to the start of caller-owned scratch.
    /// Return the filled slice. A failed request wipes anything written by
    /// this call. An unwritten prefix or tail can contain older data. Never
    /// release scratch itself. Check authority again at actual release.
    pub fn read_range_into<'out>(
        &mut self,
        span: Range<u64>,
        scratch: &'out mut [u8],
    ) -> Result<RangeOutput<&'out [u8]>> {
        let mut pending = Pending {
            buffer: scratch,
            written: 0,
        };
        let read = self.read_with(span, |read, span, n| pending.copy(read, span, n))?;
        let n = pending.commit();
        Ok(RangeOutput {
            bytes: &scratch[..n],
            stats: read.stats,
        })
    }

    fn read_with<T>(
        &mut self,
        span: Range<u64>,
        emit: impl FnOnce(&mut Delivery<'_, '_, S>, Range<u64>, usize) -> Result<T>,
    ) -> Result<RangeOutput<T>> {
        let part = self
            .reader
            .exact_range(
                span,
                &mut self.session,
                &mut self.manifest,
                self.max_table_bytes,
                emit,
            )
            .inspect_err(|_| self.manifest = None)?;
        self.stats.accumulate(part.stats);
        Ok(part)
    }

    /// Saturating totals for successful operations, including initial metadata.
    pub fn stats(&self) -> ReadStats {
        self.stats
    }

    /// Current heap capacity in bytes of chunk and dictionary tables.
    pub fn table_capacity_bytes(&self) -> usize {
        self.manifest
            .as_ref()
            .map_or(0, Manifest::table_capacity_bytes)
    }

    /// Drop the manifest. The session can be passed to other operations on this pin.
    pub fn into_session(self) -> Session {
        self.session
    }
}
