//! Validate length-prefixed AVC units without retaining whole packets.
//! Input covers the media payload in order, including interleaved audio.
use super::{Sample, word};
use crate::{Error, Result};

/// This avc1 profile keeps one SPS and one PPS out of band. Inspect the
/// framing and headers only. Decoder validation still belongs in a worker.
pub(super) fn configuration(bytes: &[u8]) -> Result<()> {
    fn parameter(src: &[u8], kind: u8) -> Result<(&[u8], &[u8])> {
        let n = super::atoms::short(src, 0)? as usize;
        let (unit, rest) = src[2..]
            .split_at_checked(n)
            .ok_or(Error::Invalid("AVC parameter length"))?;
        if n < 2 || unit[0] & 0x9f != kind || unit[0] & 0x60 == 0 {
            return Err(Error::Invalid("AVC parameter type"));
        }
        Ok((unit, rest))
    }

    let [1, profile @ (66 | 77 | 100), _, _, 0xff, 0xe1, sets @ ..] = bytes else {
        return Err(Error::Invalid("AVC configuration"));
    };
    let (sequence, rest) = parameter(sets, 7)?;
    if sequence.len() < 5 || sequence[1..4] != bytes[1..4] || rest.first() != Some(&1) {
        return Err(Error::Invalid("AVC sequence parameters"));
    }
    let (_, tail) = parameter(&rest[1..], 8)?;
    // Accept the common High profile extension for 8-bit 4:2:0 and no
    // extra sequences. Some older muxers omit these bytes.
    if !(tail.is_empty() || *profile == 100 && tail == [0xfd, 0xf8, 0xf8, 0]) {
        return Err(Error::Invalid("AVC extension"));
    }
    Ok(())
}

#[derive(Default)]
struct Packet {
    prefix: [u8; 5],
    filled: usize,
    skip: usize,
    picture: Option<bool>,
}

impl Packet {
    fn push(&mut self, mut data: &[u8], units: &mut usize, limit: usize) -> Result<()> {
        while !data.is_empty() {
            if self.skip != 0 {
                let take = self.skip.min(data.len());
                self.skip -= take;
                data = &data[take..];
                continue;
            }
            let n = (self.prefix.len() - self.filled).min(data.len());
            self.prefix[self.filled..self.filled + n].copy_from_slice(&data[..n]);
            self.filled += n;
            data = &data[n..];
            if self.filled == self.prefix.len() {
                if *units >= limit {
                    return Err(Error::Limit("AVC units"));
                }
                *units += 1;
                let len = word(&self.prefix, 0)? as usize;
                let kind = self.prefix[4];
                if len < 2 || kind & 128 != 0 {
                    return Err(Error::Invalid("AVC packet"));
                }
                let reference = kind & 0x60 != 0;
                match kind & 31 {
                    picture @ (1 | 5) => {
                        let idr = picture == 5;
                        if idr && !reference || self.picture.is_some_and(|prior| prior != idr) {
                            return Err(Error::Invalid("AVC slice type"));
                        }
                        self.picture = Some(idr);
                    }
                    // Supplemental information, delimiter and filler only.
                    6 | 9 | 12 if !reference => {}
                    _ => return Err(Error::Invalid("unsupported AVC unit")),
                }
                self.skip = len - 1;
                self.filled = 0;
            }
        }
        Ok(())
    }
}

pub(super) struct Packets<'a> {
    rest: &'a [Sample],
    packet: Packet,
    next: usize,
    units: usize,
    limit: usize,
}
impl<'a> Packets<'a> {
    pub fn new(video: &'a [Sample], start: usize, limit: usize) -> Self {
        Self {
            rest: video,
            packet: Packet::default(),
            next: start,
            units: 0,
            limit,
        }
    }

    pub fn push(&mut self, data: &[u8]) -> Result<()> {
        let start = self.next;
        self.next = start
            .checked_add(data.len())
            .ok_or(Error::Limit("MP4 media"))?;
        while let Some((sample, rest)) = self.rest.split_first() {
            if sample.range.start >= self.next {
                break;
            }
            let from = sample.range.start.saturating_sub(start);
            let to = sample.range.end.min(self.next) - start;
            self.packet
                .push(&data[from..to], &mut self.units, self.limit)?;
            if sample.range.end > self.next {
                break;
            }
            if self.packet.filled != 0
                || self.packet.skip != 0
                || self.packet.picture != Some(sample.sync)
            {
                return Err(Error::Invalid("AVC packet or sync mismatch"));
            }
            self.rest = rest;
            self.packet = Packet::default();
        }
        Ok(())
    }

    pub fn finish(self) -> Result<usize> {
        if !self.rest.is_empty() {
            return Err(Error::Invalid("incomplete AVC media"));
        }
        Ok(self.units)
    }
}
