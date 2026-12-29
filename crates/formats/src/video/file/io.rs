//! Bounded reads, seeks and staging writes. Count every attempt, including
//! interruptions. Check cancellation before and after each host call.
use super::{MovieLimits, MovieStats};
use crate::{Error, Result};
use custom_compression::Control;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};

pub(super) struct Io<'a> {
    pub limits: MovieLimits,
    pub control: &'a Control,
    pub stats: MovieStats,
}

impl Io<'_> {
    fn attempt<T>(&mut self, mut call: impl FnMut() -> io::Result<T>) -> Result<T> {
        loop {
            self.control.check()?;
            if self.stats.operations >= self.limits.max_operations {
                return Err(Error::Limit("MP4 I/O operations"));
            }
            self.stats.operations += 1;
            let result = call();
            self.control.check()?;
            match result {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                other => return Ok(other?),
            }
        }
    }

    pub fn at(&mut self, src: &mut impl Seek, offset: usize) -> Result<()> {
        let position = self.attempt(|| src.seek(SeekFrom::Start(offset as u64)))?;
        if position != offset as u64 {
            return Err(Error::Invalid("MP4 seek"));
        }
        Ok(())
    }

    pub fn length(&mut self, src: &mut impl Seek, len: u64) -> Result<()> {
        if self.attempt(|| src.seek(SeekFrom::End(0)))? != len {
            return Err(Error::Integrity);
        }
        Ok(())
    }

    pub fn read(&mut self, src: &mut impl Read, mut dst: &mut [u8]) -> Result<()> {
        if dst.len() as u64
            > self
                .limits
                .max_read_bytes
                .saturating_sub(self.stats.read_bytes)
        {
            return Err(Error::Limit("MP4 read bytes"));
        }
        while !dst.is_empty() {
            let step = dst.len().min(self.limits.step_bytes);
            let n = self.attempt(|| src.read(&mut dst[..step]))?;
            if n == 0 {
                return Err(io::Error::from(ErrorKind::UnexpectedEof).into());
            }
            if n > step {
                return Err(Error::Invalid("MP4 read count"));
            }
            self.stats.read_bytes += n as u64;
            dst = &mut dst[n..];
        }
        Ok(())
    }

    pub fn write(&mut self, out: &mut impl Write, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let step = data.len().min(self.limits.step_bytes);
            let n = self.attempt(|| out.write(&data[..step]))?;
            if n == 0 {
                return Err(io::Error::from(ErrorKind::WriteZero).into());
            }
            if n > step {
                return Err(Error::Invalid("MP4 write count"));
            }
            self.stats.output_bytes = self
                .stats
                .output_bytes
                .checked_add(n as u64)
                .ok_or(Error::Limit("MP4 write bytes"))?;
            data = &data[n..];
        }
        Ok(())
    }

    pub fn finish(&mut self, out: &mut impl Write) -> Result<()> {
        self.attempt(|| out.flush())
    }
}
