//! Bounded seekable access to one selected result of an already open pack.
use super::{Buffer, JobCacheStats, JobReader};
use crate::control::{io_error, position};
use crate::{Error, Result, library::ReadStats};
use std::io::{self, Read, Seek, SeekFrom};

/// One job entry, with live authorization on each operation. Reads verify
/// selected ranges. Restore the entire entry to validate its complete identity.
pub struct JobFile<'reader, 'job, R> {
    reader: &'reader mut JobReader<'job, R>,
    index: usize,
    step: usize,
    pos: u64,
    stats: ReadStats,
    cache: Buffer,
}

impl<'job, R: Read + Seek> JobReader<'job, R> {
    /// Create a file over exactly one approved offline entry. The maximum
    /// returned per read is the smaller of step and the engine's range cap.
    pub fn entry_file(&mut self, index: usize, step: usize) -> Result<JobFile<'_, 'job, R>> {
        self.entry(index)?;
        let step = step.min(self.engine.limits().max_range_bytes);
        if step == 0 {
            return Err(Error::Limit("job file step"));
        }
        Ok(JobFile {
            reader: self,
            index,
            step,
            pos: 0,
            stats: ReadStats::default(),
            cache: Buffer::new(256 << 10, 1),
        })
    }
}

impl<R: Read + Seek> JobFile<'_, '_, R> {
    /// Cost of successful reads since opening this handle. The job catalog
    /// was read when opening the pack, before this handle was created.
    pub fn stats(&self) -> ReadStats {
        self.stats
    }
    /// Retain at most one fully verified entry block across calls, up to
    /// this allocation size. The default is 256 KiB. Use zero to disable.
    pub fn with_buffer_limit(self, bytes: usize) -> Self {
        self.with_cache_limits(bytes, 1)
    }
    /// Retain verified blocks in first-in, first-out order on this handle.
    /// Zero for either limit disables retention. Changing limits clears the
    /// cache and its counters. No capacity is reserved up front.
    pub fn with_cache_limits(mut self, bytes: usize, blocks: usize) -> Self {
        self.cache = Buffer::new(bytes, blocks);
        self
    }
    pub fn cache_stats(&self) -> JobCacheStats {
        self.cache.stats
    }
    fn invalidate(&mut self, error: Error) -> io::Error {
        self.cache.clear();
        io_error(error)
    }
    fn length(&mut self) -> io::Result<u64> {
        Ok(self
            .reader
            .entry(self.index)
            .map_err(|e| self.invalidate(e))?
            .output
            .len)
    }
}

// Use the standard helpers on the same checked reads. A helper can fail
// after several successful reads, including on short input or invalid UTF-8.
struct Steps<'a, T>(&'a mut T);
impl<T: Read> Read for Steps<'_, T> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        self.0.read(dst)
    }
}

impl<R: Read + Seek> Read for JobFile<'_, '_, R> {
    fn read_exact(&mut self, dst: &mut [u8]) -> io::Result<()> {
        Steps(self)
            .read_exact(dst)
            .inspect_err(|_| self.cache.clear())
    }
    fn read_to_end(&mut self, dst: &mut Vec<u8>) -> io::Result<usize> {
        Steps(self)
            .read_to_end(dst)
            .inspect_err(|_| self.cache.clear())
    }
    fn read_to_string(&mut self, dst: &mut String) -> io::Result<usize> {
        Steps(self)
            .read_to_string(dst)
            .inspect_err(|_| self.cache.clear())
    }
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let len = self.length()?;
        let n = (dst.len().min(self.step) as u64).min(len.saturating_sub(self.pos));
        if n == 0 {
            return Ok(0);
        }
        let range = self.pos..self.pos + n;
        let part = self
            .reader
            .window(self.index, range, &mut self.cache)
            .map_err(|e| self.invalidate(e))?;
        self.cache.finish_read();
        dst[..n as usize].copy_from_slice(&part.bytes);
        self.stats.accumulate(part.stats);
        self.pos += n;
        Ok(n as usize)
    }
}

impl<R: Read + Seek> Seek for JobFile<'_, '_, R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let len = self.length()?;
        self.pos = position(from, self.pos, len).inspect_err(|_| self.cache.clear())?;
        Ok(self.pos)
    }
}
