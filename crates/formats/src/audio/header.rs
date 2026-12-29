//! Inspect only RIFF headers, the format record and the type field of
//! LIST chunks. A file reader need not fetch a single sample.
use super::{Pcm, format, word};
use crate::{Error, FormatLimits, Result};
use std::ops::Range;

#[derive(PartialEq, Eq)]
pub(super) struct Header {
    pub(super) fmt: Range<usize>,
    pub(super) format: Pcm,
    pub(super) range: Range<usize>,
}

pub(super) fn inspect(
    size: usize,
    limits: FormatLimits,
    mut copy: impl FnMut(usize, &mut [u8]) -> Result<()>,
) -> Result<Header> {
    if size > limits.max_input_bytes {
        return Err(Error::Limit("format input"));
    }
    if size < 12 {
        return Err(Error::Invalid("WAVE header"));
    }
    let mut header = [0; 12];
    copy(0, &mut header)?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" || word(&header, 4) as usize != size - 8 {
        return Err(Error::Invalid("WAVE header"));
    }
    let (mut fmt, mut range) = (None, None);
    let (mut pos, mut chunks) = (12, 0);
    while pos < size {
        if chunks >= limits.max_parts {
            return Err(Error::Limit("WAVE chunks"));
        }
        chunks += 1;
        if size - pos < 8 {
            return Err(Error::Invalid("RIFF chunk"));
        }
        copy(pos, &mut header[..8])?;
        let len = word(&header, 4) as usize;
        pos += 8;
        if len > size - pos {
            return Err(Error::Invalid("RIFF size"));
        }
        let end = pos + len;
        match &header[..4] {
            b"fmt " if fmt.is_none() => {
                let mut buf = [0u8; 40];
                let data = buf
                    .get_mut(..len)
                    .ok_or(Error::Invalid("WAVE format length"))?;
                copy(pos, data)?;
                fmt = Some((format(data)?, pos..end));
            }
            b"data" if range.is_none() && fmt.is_some() => range = Some(pos..end),
            b"data" | b"fmt " | b"ds64" | b"RIFF" | b"slnt" => {
                return Err(Error::Invalid("ambiguous WAVE"));
            }
            b"LIST" if len >= 4 => {
                let mut kind = [0; 4];
                copy(pos, &mut kind)?;
                if &kind == b"wavl" {
                    return Err(Error::Invalid("WAVE playlist"));
                }
            }
            _ => {}
        }
        pos = end
            .checked_add(len & 1)
            .ok_or(Error::Invalid("RIFF padding"))?;
    }
    let (format, fmt) = fmt.ok_or(Error::Invalid("missing WAVE format"))?;
    let range = range.ok_or(Error::Invalid("missing WAVE data"))?;
    if pos != size || range.is_empty() || !range.len().is_multiple_of(format.frame_bytes()) {
        return Err(Error::Invalid("WAVE frames or padding"));
    }
    Ok(Header { fmt, format, range })
}

impl Header {
    pub(super) fn frames(&self) -> u64 {
        (self.range.len() / self.format.frame_bytes()) as u64
    }

    pub(super) fn aligned_block(&self, frames: u32, block: usize) -> Result<usize> {
        let width = self.format.frame_bytes();
        let size = (frames as usize).min(block / width) * width;
        if size == 0 {
            return Err(Error::Invalid("sample block"));
        }
        Ok(size)
    }

    pub(super) fn span(&self, frames: Range<u64>) -> Result<Range<usize>> {
        if frames.is_empty() || frames.end > self.frames() {
            return Err(Error::Invalid("sample range"));
        }
        let at = |frame: u64| self.range.start + frame as usize * self.format.frame_bytes();
        Ok(at(frames.start)..at(frames.end))
    }
}

/// Copy inspected fields from whole, verified or privately staged blocks.
/// The parser advances monotonically and never asks for an earlier block.
pub(super) fn inspect_blocks(
    len: usize,
    limits: FormatLimits,
    buffer: &mut Vec<u8>,
    mut load: impl FnMut(usize, &mut Vec<u8>) -> Result<Range<usize>>,
) -> Result<Header> {
    let mut span = 0..0;
    inspect(len, limits, |mut pos, mut dst| {
        while !dst.is_empty() {
            if !span.contains(&pos) {
                span = load(pos, buffer)?;
                if !span.contains(&pos) || span.end > len || span.len() > buffer.len() {
                    return Err(Error::Integrity);
                }
            }
            let n = dst.len().min(span.end - pos);
            let start = pos - span.start;
            dst[..n].copy_from_slice(&buffer[start..start + n]);
            dst = &mut dst[n..];
            pos += n;
        }
        Ok(())
    })
}
