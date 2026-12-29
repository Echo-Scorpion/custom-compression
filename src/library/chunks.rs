use crate::{Engine, Error, Limits, Result, archive::fill, buffer};
use std::io::Read;

#[derive(Clone, Copy, Debug)]
pub enum Boundary<'a> {
    /// One block, up to the configured maximum original block size.
    Whole,
    Fixed(usize),
    /// Strictly increasing end offsets from zero, ending at the exact file length.
    Ends(&'a [u64]),
    /// FastCDC 2020. Use even byte sizes and min <= average <= max.
    #[cfg(feature = "cdc")]
    ContentDefined {
        min: usize,
        average: usize,
        max: usize,
    },
}

impl Boundary<'_> {
    pub(super) fn capacity(self, limits: Limits) -> Result<usize> {
        let size = match self {
            Self::Whole => limits.max_block,
            Self::Fixed(n) => n,
            Self::Ends(ends) => {
                if ends.len() > limits.max_chunks as usize {
                    return Err(Error::Limit("chunks"));
                }
                let mut last = 0;
                let mut cap = 1;
                for &end in ends {
                    if end <= last
                        || end > limits.max_total_bytes
                        || end - last > limits.max_block as u64
                    {
                        return Err(Error::Invalid("part boundary"));
                    }
                    cap = cap.max((end - last) as usize);
                    last = end;
                }
                cap
            }
            #[cfg(feature = "cdc")]
            Self::ContentDefined { min, average, max } => {
                use fastcdc::v2020 as c;
                if !(c::MINIMUM_MIN..=c::MINIMUM_MAX).contains(&min)
                    || !(c::AVERAGE_MIN..=c::AVERAGE_MAX).contains(&average)
                    || !(c::MAXIMUM_MIN..=c::MAXIMUM_MAX).contains(&max)
                    || min > average
                    || average > max
                    || (min | average | max) & 1 != 0
                {
                    return Err(Error::Invalid("content-defined sizes"));
                }
                max
            }
        };
        if size == 0 || size > limits.max_block || size > u32::MAX as usize {
            return Err(Error::Limit("retention block"));
        }
        Ok(size)
    }
}

pub(super) struct Chunks<'a> {
    mode: Boundary<'a>,
    bytes: Vec<u8>,
    used: usize,
    filled: usize,
    eof: bool,
    ceiling: u64,
}
impl<'a> Chunks<'a> {
    pub fn new(mode: Boundary<'a>, limits: Limits, ceiling: u64) -> Result<Self> {
        let size = (mode.capacity(limits)? as u64).min(ceiling.saturating_add(1)) as usize;
        Ok(Self {
            mode,
            bytes: buffer(size)?,
            used: 0,
            filled: 0,
            eof: false,
            ceiling,
        })
    }

    /// Keep the unconsumed part of a content-defined lookahead buffer. A short
    /// underlying read cannot influence the cut point.
    pub fn next(
        &mut self,
        engine: &Engine,
        input: &mut impl Read,
        pos: u64,
        index: usize,
    ) -> Result<&[u8]> {
        let requested = match self.mode {
            Boundary::Ends(ends) => ends.get(index).map_or(0, |&end| (end - pos) as usize),
            Boundary::Whole if index > 0 => 0,
            _ => self.bytes.len(),
        };
        let remaining = self.ceiling - pos;
        let ask = (requested.max(1) as u64).min(remaining.saturating_add(1)) as usize;
        if self.used < self.filled {
            self.bytes.copy_within(self.used..self.filled, 0)
        }
        self.filled -= self.used;
        if !self.eof {
            self.filled += fill(engine, input, &mut self.bytes[self.filled..ask])?;
            self.eof = self.filled < ask;
        }
        if self.filled as u64 > remaining {
            return Err(Error::Limit("original bytes"));
        }
        if matches!(self.mode, Boundary::Whole) && self.filled > requested {
            return Err(Error::Limit("whole object"));
        }
        if matches!(self.mode, Boundary::Ends(_)) && self.filled != requested {
            return Err(Error::Invalid("part coverage"));
        }
        self.used = match self.mode {
            #[cfg(feature = "cdc")]
            Boundary::ContentDefined { min, average, max } if self.filled > 0 => {
                fastcdc::v2020::FastCDC::new(&self.bytes[..self.filled], min, average, max)
                    .next()
                    .filter(|x| x.length > 0 && x.length <= self.filled)
                    .ok_or(Error::Invalid("content-defined boundary"))?
                    .length
            }
            _ => self.filled,
        };
        Ok(&self.bytes[..self.used])
    }
}
