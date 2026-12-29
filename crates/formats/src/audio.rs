//! Integer PCM in a strict RIFF/WAVE subset. All time indexes address whole sample frames.
use crate::{Error, FormatLimits, GeneratedView, Result, Shared, boundaries};
use custom_compression::library::{Fidelity, ViewKind, ViewSpec};
use std::{ops::Range, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pcm {
    pub channels: u16,
    pub bits: u16,
    pub rate: u32,
}
impl Pcm {
    fn check(self) -> Result<()> {
        if !(1..=8).contains(&self.channels)
            || !matches!(self.bits, 8 | 16 | 24 | 32)
            || !(1..=768_000).contains(&self.rate)
        {
            return Err(Error::Invalid("PCM format"));
        }
        Ok(())
    }
    pub fn frame_bytes(self) -> usize {
        usize::from(self.channels) * usize::from(self.bits / 8)
    }
}
fn short(bytes: &[u8], i: usize) -> u16 {
    u16::from_le_bytes(bytes[i..i + 2].try_into().unwrap())
}
fn word(bytes: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap())
}
fn format(data: &[u8]) -> Result<Pcm> {
    if !matches!(data.len(), 16 | 18 | 40) {
        return Err(Error::Invalid("WAVE format length"));
    }
    let f = Pcm {
        channels: short(data, 2),
        bits: short(data, 14),
        rate: word(data, 4),
    };
    f.check()?;
    if usize::from(short(data, 12)) != f.frame_bytes()
        || word(data, 8) != f.rate * f.frame_bytes() as u32
    {
        return Err(Error::Invalid("WAVE alignment"));
    }
    match (short(data, 0), data.len()) {
        (1, 16) => {}
        (1, 18) if short(data, 16) == 0 => {}
        (0xfffe, 40)
            if short(data, 16) == 22
                && short(data, 18) == f.bits
                && (word(data, 20) == 0
                    || word(data, 20).count_ones() == u32::from(f.channels))
                && data[24..] == [1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113] => {}
        _ => return Err(Error::Invalid("unsupported WAVE format")),
    }
    Ok(f)
}

pub struct Wave<'a> {
    source: &'a [u8],
    limits: FormatLimits,
    header: header::Header,
}

impl<'a> Wave<'a> {
    pub fn open(source: &'a [u8], limits: FormatLimits) -> Result<Self> {
        let info = header::inspect(source.len(), limits, |pos, dst| {
            dst.copy_from_slice(&source[pos..pos + dst.len()]);
            Ok(())
        })?;
        Ok(Self {
            source,
            limits,
            header: info,
        })
    }
    pub fn format(&self) -> Pcm {
        self.header.format
    }
    pub fn frames(&self) -> u64 {
        self.header.frames()
    }
    pub fn data_range(&self) -> Range<usize> {
        self.header.range.clone()
    }
    pub fn samples(&self) -> &'a [u8] {
        &self.source[self.header.range.clone()]
    }
    pub fn frame_at(&self, t: Duration) -> Result<u64> {
        let pos = t.as_nanos() * u128::from(self.header.format.rate) / 1_000_000_000;
        if pos >= u128::from(self.frames()) {
            return Err(Error::Invalid("sample time"));
        }
        Ok(pos as u64)
    }
    /// Keep each PCM chunk aligned. Retain all other RIFF bytes independently.
    pub fn boundaries(&self, frames: u32, block: usize) -> Result<Vec<u64>> {
        let size = self.header.aligned_block(frames, block)?;
        let positions = self
            .header
            .range
            .clone()
            .step_by(size)
            .chain([self.header.range.end]);
        boundaries(self.source.len(), positions, block, self.limits.max_parts)
    }
    /// Exact sample frames in a standalone WAVE clip. Omit original metadata and padding.
    pub fn clip(&self, frames: Range<u64>) -> Result<GeneratedView<'a>> {
        let source = self.header.span(frames.clone())?;
        let start = 28 + self.header.fmt.len();
        let n = source.len();
        let pad = n & 1;
        let total = start + n + pad;
        self.limits.check_output(total)?;
        if self.limits.max_parts < 2 + pad {
            return Err(Error::Limit("audio pieces"));
        }
        let mut target = Vec::new();
        target
            .try_reserve_exact(total)
            .map_err(|_| Error::Allocation)?;
        target.extend_from_slice(b"RIFF");
        target.extend_from_slice(&((total - 8) as u32).to_le_bytes());
        target.extend_from_slice(b"WAVEfmt ");
        target.extend_from_slice(&(self.header.fmt.len() as u32).to_le_bytes());
        target.extend_from_slice(&self.source[self.header.fmt.clone()]);
        target.extend_from_slice(b"data");
        target.extend_from_slice(&(n as u32).to_le_bytes());
        target.extend_from_slice(&self.source[source.clone()]);
        if pad != 0 {
            target.push(0);
        }
        let matches = vec![Shared {
            source: source.start,
            target: start,
            len: n,
        }];
        let key = [frames.start.to_le_bytes(), frames.end.to_le_bytes()].concat();
        let spec = ViewSpec::new(
            ViewKind::AUDIO,
            Fidelity::ExactSamples,
            &key,
            b"wave-pcm-v1",
        );
        Ok(GeneratedView {
            source: self.source,
            target,
            matches,
            spec,
            limits: self.limits,
        })
    }
}

fn signed(bytes: &[u8]) -> i32 {
    match bytes {
        [b] => i32::from(*b) - 128,
        [a, b] => i32::from(i16::from_le_bytes([*a, *b])),
        [a, b, c] => i32::from_le_bytes([0, *a, *b, *c]) >> 8,
        [a, b, c, d] => i32::from_le_bytes([*a, *b, *c, *d]),
        _ => unreachable!("validated PCM sample width"),
    }
}
impl<'a> Wave<'a> {
    /// Channel-specific signed min/max, in time-major order. Every frame contributes to one bin.
    pub fn waveform(&self, frames: Range<u64>, bins: u32) -> Result<GeneratedView<'a>> {
        let selected = self.header.span(frames.clone())?;
        let n = frames.end - frames.start;
        if bins == 0
            || u64::from(bins) > n
            || bins as usize > self.limits.max_parts
            || selected.len() as u64 > self.limits.max_decoded_bytes
        {
            return Err(Error::Limit("waveform work"));
        }
        let f = self.header.format;
        let total = (bins as usize)
            .checked_mul(8 * usize::from(f.channels))
            .and_then(|v| v.checked_add(36))
            .ok_or(Error::Limit("waveform size"))?;
        self.limits.check_output(total)?;
        let mut target = Vec::new();
        target
            .try_reserve_exact(total)
            .map_err(|_| Error::Allocation)?;
        target.extend_from_slice(b"PEK1");
        target.extend_from_slice(&f.channels.to_le_bytes());
        target.extend_from_slice(&f.bits.to_le_bytes());
        target.extend_from_slice(&f.rate.to_le_bytes());
        target.extend_from_slice(&frames.start.to_le_bytes());
        target.extend_from_slice(&n.to_le_bytes());
        target.extend_from_slice(&bins.to_le_bytes());
        target.extend_from_slice(&[0; 4]);
        let spec = ViewSpec::new(
            ViewKind::WAVEFORM,
            Fidelity::Derived,
            &target,
            b"pcm-peaks-v1",
        );
        let width = usize::from(f.bits / 8);
        let bytes = &self.source[selected];
        let offset = |i: u32| (u64::from(i) * n / u64::from(bins)) as usize * f.frame_bytes();
        for i in 0..bins {
            let mut peaks = [(i32::MAX, i32::MIN); 8];
            for frame in bytes[offset(i)..offset(i + 1)].chunks_exact(f.frame_bytes()) {
                for (slot, raw) in peaks.iter_mut().zip(frame.chunks_exact(width)) {
                    let sample = signed(raw);
                    slot.0 = slot.0.min(sample);
                    slot.1 = slot.1.max(sample);
                }
            }
            for &(lo, hi) in &peaks[..usize::from(f.channels)] {
                target.extend_from_slice(&lo.to_le_bytes());
                target.extend_from_slice(&hi.to_le_bytes());
            }
        }
        Ok(GeneratedView {
            source: self.source,
            target,
            matches: Vec::new(),
            spec,
            limits: self.limits,
        })
    }
}

mod file;
pub use file::FileWave;
mod header;
mod reader;
pub use reader::{WaveArchive, WaveInspection};

mod archive;
pub use archive::WaveOptions;

mod predict;
pub use predict::{PCM_DELTA, PcmDelta};

#[cfg(feature = "flac")]
mod flac;
#[cfg(feature = "flac")]
pub use flac::{FLAC, Flac};
