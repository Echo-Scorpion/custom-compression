//! Sequential staging from a pinned, seekable WAVE source.
use super::{Pcm, WaveOptions, archive::Plan, header};
use crate::{Error, FormatLimits, Result};
use custom_compression::{ArchiveReceipt, Control, Engine, Identity, Options};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;

/// The inspected header is provisional. Hold a stable, authorized handle
/// and an independently supplied original identity. Only a successful
/// pack verifies all input bytes against that identity.
pub struct FileWave<R> {
    source: R,
    expected: Identity,
    limits: FormatLimits,
    header: header::Header,
}

fn fill(source: &mut impl Read, mut buf: &mut [u8], check: impl Fn() -> Result<()>) -> Result<()> {
    while !buf.is_empty() {
        check()?;
        match source.read(buf) {
            Ok(0) => return Err(Error::Integrity),
            Ok(n) => buf = buf.get_mut(n..).ok_or(Error::Invalid("read count"))?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    check()
}

fn position(source: &mut impl Seek, at: u64) -> Result<()> {
    if source.seek(SeekFrom::Start(at))? != at {
        return Err(Error::Integrity);
    }
    Ok(())
}

impl<R: Read + Seek> FileWave<R> {
    pub fn open(source: R, expected: Identity, limits: FormatLimits) -> Result<Self> {
        Self::open_with_control(source, expected, limits, &Control::default())
    }

    /// Read just the RIFF header, chunk headers, format and LIST type
    /// fields. The supplied control applies to this inspection. Staging
    /// observes the destination engine's control.
    pub fn open_with_control(
        mut source: R,
        expected: Identity,
        limits: FormatLimits,
        control: &Control,
    ) -> Result<Self> {
        control.check()?;
        if expected.len > limits.max_input_bytes as u64 {
            return Err(Error::Limit("format input"));
        }
        if source.seek(SeekFrom::End(0))? != expected.len {
            return Err(Error::Integrity);
        }
        let mut left = limits.max_decoded_bytes;
        let header = header::inspect(expected.len as usize, limits, |at, buf| {
            control.check()?;
            left = left
                .checked_sub(buf.len() as u64)
                .ok_or(Error::Limit("WAVE inspection"))?;
            position(&mut source, at as u64)?;
            fill(&mut source, buf, || control.check())
        })?;
        control.check()?;
        Ok(Self {
            source,
            expected,
            limits,
            header,
        })
    }

    pub fn format(&self) -> Pcm {
        self.header.format
    }
    pub fn frames(&self) -> u64 {
        self.header.frames()
    }

    /// Read the complete input in order with one staging buffer no larger
    /// than the engine block cap. Verify the expected identity before the
    /// archive footer. Never publish an incomplete or failed stage.
    pub fn pack_to_staging(
        &mut self,
        engine: &Engine,
        dest: impl Write,
        options: WaveOptions,
    ) -> Result<ArchiveReceipt> {
        let plan = Plan::new(
            self.expected.len as usize,
            &self.header,
            self.limits,
            engine,
            options,
        )?;
        if self.source.seek(SeekFrom::End(0))? != self.expected.len {
            return Err(Error::Integrity);
        }
        position(&mut self.source, 0)?;
        engine.checkpoint()?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(plan.capacity())
            .map_err(|_| Error::Allocation)?;
        buf.resize(plan.capacity(), 0);
        let mut writer = engine.segment_writer_bounded(dest, plan.cap)?;
        let mut chunks = plan.chunks();
        let mut stage = |(range, encoding): (Range<usize>, Options),
                         buffer: &mut [u8]|
         -> Result<Range<usize>> {
            let dst = &mut buffer[..range.len()];
            fill(&mut self.source, dst, || engine.checkpoint())?;
            writer.push(dst, encoding)?;
            Ok(range)
        };

        // Reparse the bytes actually handed to the writer. A file could
        // change between the provisional scan and this sequential pass.
        let info = header::inspect_blocks(
            self.expected.len as usize,
            self.limits,
            &mut buf,
            |at, buf| {
                for part in chunks.by_ref() {
                    let range = stage(part, buf)?;
                    if range.contains(&at) {
                        return Ok(range);
                    }
                }
                Err(Error::Integrity)
            },
        )?;
        if info != self.header {
            return Err(Error::Integrity);
        }
        for part in chunks {
            stage(part, &mut buf)?;
        }
        if self.source.seek(SeekFrom::End(0))? != self.expected.len {
            return Err(Error::Integrity);
        }
        writer.finish_verified(self.expected)
    }
}
