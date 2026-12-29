//! Exact sample blocks using a strict native FLAC subset. Trusted, resource-limited workers only.
use super::{Pcm, signed};
use crate::{Error, FormatLimits, Result};
use custom_compression::{Codec, CodecId};
use flacenc::{bitsink::ByteSink, component::BitRepr, error::Verify, source::MemSource};
use std::io::Cursor;

pub const FLAC: CodecId = CodecId(0x8103);
#[derive(Clone, Copy, Debug)]
pub struct Flac {
    limits: FormatLimits,
    write: Option<Pcm>,
}

fn supported(f: Pcm) -> Result<()> {
    f.check()?;
    if f.bits > 24 || f.rate > 655_350 {
        return Err(Error::Invalid("FLAC profile"));
    }
    Ok(())
}

impl Flac {
    pub fn new(f: Pcm, limits: FormatLimits) -> Result<Self> {
        supported(f)?;
        Ok(Self {
            write: Some(f),
            limits,
        })
    }
    pub fn reader(limits: FormatLimits) -> Self {
        Self {
            write: None,
            limits,
        }
    }
    fn check(&self, f: Pcm, n: usize) -> Result<usize> {
        let count = n / f.frame_bytes();
        if count < 16
            || count * f.frame_bytes() != n
            || n > self.limits.max_input_bytes
            || (n / (usize::from(f.bits) / 8)) as u64 > self.limits.max_decoded_bytes / 4
            || count.div_ceil(4096) > self.limits.max_parts
        {
            return Err(Error::Limit("FLAC samples"));
        }
        Ok(count)
    }

    fn compress(&self, input: &[u8], out: &mut [u8]) -> Result<usize> {
        let f = self.write.ok_or(Error::Invalid("FLAC encoder format"))?;
        self.check(f, input.len())?;
        let width = usize::from(f.bits) / 8;
        let mut samples = Vec::new();
        samples
            .try_reserve_exact(input.len() / width)
            .map_err(|_| Error::Allocation)?;
        samples.extend(input.chunks_exact(width).map(signed));
        let encode = |predict: bool| {
            let mut options = flacenc::config::Encoder::default();
            options.block_size = 4096;
            options.subframe_coding.use_fixed = predict;
            options.subframe_coding.use_lpc = predict && f.bits < 24;
            if f.bits == 24 {
                options.subframe_coding.fixed.order_sel = flacenc::config::OrderSel::BitCount;
            }
            let config = options
                .into_verified()
                .map_err(|_| Error::Codec("FLAC settings"))?;
            let src = MemSource::from_samples(
                &samples,
                f.channels.into(),
                f.bits.into(),
                f.rate as usize,
            );
            flacenc::encode_with_fixed_block_size(&config, src, config.block_size)
                .map_err(|_| Error::Codec("FLAC encoding"))
        };
        // Unary residuals may be very long at discontinuities. Check the actual
        // bit count before creating any bitstream buffer, then retry without prediction.
        let mut stream = encode(true)?;
        let cap = out.len().min(self.limits.max_output_bytes);
        let predicted = stream.count_bits().div_ceil(8);
        if predicted > input.len() || predicted > cap {
            let simple = encode(false)?;
            if simple.count_bits() < stream.count_bits() {
                stream = simple;
            }
        }
        if stream.count_bits().div_ceil(8) > cap {
            return Err(Error::Limit("FLAC encoded size"));
        }
        let mut sink = ByteSink::new();
        stream
            .write(&mut sink)
            .map_err(|_| Error::Codec("FLAC writing"))?;
        let payload = sink.as_slice();
        self.limits.check_output(payload.len())?;
        if input.len() > payload.len().saturating_mul(self.limits.max_expansion) {
            return Err(Error::Limit("FLAC expansion"));
        }
        let dest = out
            .get_mut(..payload.len())
            .ok_or(Error::Limit("FLAC output"))?;
        dest.copy_from_slice(payload);
        Ok(payload.len())
    }
    fn restore(&self, input: &[u8], out: &mut [u8]) -> Result<usize> {
        self.limits.check_output(input.len())?;
        let (meta, data) = input
            .split_at_checked(42)
            .ok_or(Error::Invalid("FLAC header"))?;
        if &meta[..8] != b"fLaC\x80\0\0\x22"
            || data.is_empty()
            || out.len() > input.len().saturating_mul(self.limits.max_expansion)
        {
            return Err(Error::Invalid("FLAC envelope"));
        }
        let n = u64::from_be_bytes(meta[18..26].try_into().unwrap());
        let f = Pcm {
            rate: (n >> 44) as u32,
            channels: ((n >> 41) & 7) as u16 + 1,
            bits: ((n >> 36) & 31) as u16 + 1,
        };
        supported(f)?;
        let samples = self.check(f, out.len())?;
        let max = u16::from_be_bytes(meta[10..12].try_into().unwrap());
        if n & ((1u64 << 36) - 1) != samples as u64 || !(16..=4096).contains(&max) {
            return Err(Error::Invalid("FLAC length"));
        }
        // Avoid buffered read-ahead. The decoder can treat a lone byte at the end as EOF.
        let mut blocks = claxon::frame::FrameReader::new(Cursor::new(data));
        let mut scratch = Vec::new();
        let (mut offset, mut count) = (0usize, 0usize);
        let w = usize::from(f.bits) / 8;
        let low = i32::MIN >> (32 - f.bits);
        let high = i32::MAX >> (32 - f.bits);
        while offset < out.len() {
            if count >= self.limits.max_parts {
                return Err(Error::Limit("FLAC frames"));
            }
            count += 1;
            let frame = blocks
                .read_next_or_eof(scratch)
                .map_err(|_| Error::Codec("FLAC frame"))?
                .ok_or(Error::Invalid("short FLAC"))?;
            if frame.channels() != u32::from(f.channels)
                || frame.duration() == 0
                || frame.duration() > u32::from(max)
                || frame.duration() as usize > (out.len() - offset) / f.frame_bytes()
            {
                return Err(Error::Invalid("FLAC block shape"));
            }
            for i in 0..frame.duration() {
                for c in 0..frame.channels() {
                    let v = frame.sample(c, i);
                    if v < low || v > high {
                        return Err(Error::Invalid("FLAC sample amplitude"));
                    }
                    if w == 1 {
                        out[offset] = (v + 128) as u8;
                    } else {
                        out[offset..offset + w].copy_from_slice(&v.to_le_bytes()[..w]);
                    }
                    offset += w;
                }
            }
            scratch = frame.into_buffer();
        }
        if blocks.into_inner().position() != data.len() as u64 {
            return Err(Error::Invalid("FLAC trailer"));
        }
        Ok(offset)
    }
}

impl Codec for Flac {
    fn encoded_bound(&self, n: usize) -> usize {
        self.limits.codec_cap(n)
    }
    fn encode_into(&self, input: &[u8], _: i32, out: &mut [u8]) -> Result<usize> {
        self.compress(input, out)
    }
    fn decode_into(&self, input: &[u8], out: &mut [u8]) -> Result<usize> {
        self.restore(input, out)
    }
}
