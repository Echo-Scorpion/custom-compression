//! Optional byte transformations applied before the entropy codec.
use crate::{Error, Result};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TransformId(pub u16);

impl TransformId {
    pub const SECTIONS: Self = Self(12);
    pub const EXACT64: Self = Self(10);
    pub const PRESENT64: Self = Self(11);
    pub const DECIMAL_TEXT: Self = Self(9);
    pub const NONE: Self = Self(0);
    pub const SHUFFLE16: Self = Self(1);
    pub const SHUFFLE32: Self = Self(2);
    pub const SHUFFLE64: Self = Self(3);
    pub const DELTA16: Self = Self(4);
    pub const DELTA32: Self = Self(5);
    pub const DELTA64: Self = Self(6);
    pub const PACK32: Self = Self(7);
    pub const PACK64: Self = Self(8);
}

/// A trusted, reversible byte rearrangement. No input-selected code is loaded.
/// Reject wrong input shapes, surplus bytes and invalid values on the inverse path.
pub trait Transform: Send + Sync {
    fn bound(&self, original: usize) -> usize {
        original
    }
    fn forward(&self, input: &[u8], output: &mut [u8]) -> Result<usize>;
    fn reverse(&self, input: &[u8], output: &mut [u8]) -> Result<usize>;
}

pub(crate) fn builtin(id: TransformId) -> Option<&'static dyn Transform> {
    match id {
        TransformId::SECTIONS => Some(&crate::sections::READER),
        TransformId::EXACT64 => Some(&Exact::<false>),
        TransformId::PRESENT64 => Some(&Exact::<true>),
        TransformId::DECIMAL_TEXT => Some(&Digits),
        TransformId::SHUFFLE16 => Some(&Shuffle::<2, false>),
        TransformId::SHUFFLE32 => Some(&Shuffle::<4, false>),
        TransformId::SHUFFLE64 => Some(&Shuffle::<8, false>),
        TransformId::DELTA16 => Some(&Shuffle::<2, true>),
        TransformId::DELTA32 => Some(&Shuffle::<4, true>),
        TransformId::DELTA64 => Some(&Shuffle::<8, true>),
        TransformId::PACK32 => Some(&Pack::<4>),
        TransformId::PACK64 => Some(&Pack::<8>),
        _ => None,
    }
}

fn word(bytes: &[u8]) -> u64 {
    let mut value = [0; 8];
    value[..bytes.len()].copy_from_slice(bytes);
    u64::from_le_bytes(value)
}
struct Shuffle<const W: usize, const DELTA: bool>;

impl<const W: usize, const DELTA: bool> Transform for Shuffle<W, DELTA> {
    fn forward(&self, input: &[u8], output: &mut [u8]) -> Result<usize> {
        let n = input.len() / W;
        if n * W != input.len() || output.len() < input.len() {
            return Err(Error::Invalid("scalar lanes"));
        }
        let mut last = 0;
        for (i, b) in input.chunks_exact(W).enumerate() {
            let value = word(b);
            let bytes = if DELTA {
                value.wrapping_sub(last)
            } else {
                value
            }
            .to_le_bytes();
            for j in 0..W {
                output[j * n + i] = bytes[j];
            }
            last = value;
        }
        Ok(input.len())
    }
    fn reverse(&self, input: &[u8], output: &mut [u8]) -> Result<usize> {
        let n = input.len() / W;
        if n * W != input.len() || output.len() != input.len() {
            return Err(Error::Invalid("scalar lanes"));
        }
        let mut last = 0u64;
        for (i, b) in output.chunks_exact_mut(W).enumerate() {
            for j in 0..W {
                b[j] = input[j * n + i];
            }
            if DELTA {
                last = last.wrapping_add(word(b));
                b.copy_from_slice(&last.to_le_bytes()[..W]);
            }
        }
        Ok(output.len())
    }
}

// Blocks share a predictor but use independent bit widths for their residuals.
struct Pack<const W: usize>;
const GROUP: usize = 128;
impl<const W: usize> Transform for Pack<W> {
    fn bound(&self, n: usize) -> usize {
        n.saturating_add(n.div_ceil(W * GROUP))
    }
    fn forward(&self, input: &[u8], output: &mut [u8]) -> Result<usize> {
        if !input.len().is_multiple_of(W) || output.len() < self.bound(input.len()) {
            return Err(Error::Invalid("packed integer size"));
        }
        let mask = u64::MAX >> (64 - W * 8);
        let (mut last, mut step, mut pos) = (0, 0, 0);
        let mut codes = [0u64; GROUP];
        for group in input.chunks(GROUP * W) {
            let mut used = 0;
            let codes = &mut codes[..group.len() / W];
            for (bytes, code) in group.chunks_exact(W).zip(codes.iter_mut()) {
                let current = word(bytes);
                let diff = current.wrapping_sub(last);
                let residual = diff.wrapping_sub(step) & mask;
                let sign = 0u64.wrapping_sub(residual >> (W * 8 - 1));
                *code = ((residual << 1) ^ sign) & mask;
                used |= *code;
                step = diff;
                last = current;
            }
            let width = 64 - used.leading_zeros();
            output[pos] = width as u8;
            pos += 1;
            let (mut acc, mut bits) = (0u128, 0);
            for &code in codes.iter() {
                acc |= u128::from(code) << bits;
                bits += width;
                while bits >= 8 {
                    output[pos] = acc as u8;
                    pos += 1;
                    acc >>= 8;
                    bits -= 8;
                }
            }
            if bits != 0 {
                output[pos] = acc as u8;
                pos += 1;
            }
        }
        Ok(pos)
    }
    fn reverse(&self, input: &[u8], output: &mut [u8]) -> Result<usize> {
        if !output.len().is_multiple_of(W) {
            return Err(Error::Invalid("packed integer size"));
        }
        let (mut last, mut step) = (0u64, 0u64);
        let mut src = input.iter().copied();
        let bad = Error::Invalid("packed integer");
        for group in output.chunks_mut(GROUP * W) {
            let width = src.next().ok_or(Error::Invalid("packed width"))? as u32;
            if width > 8 * W as u32 {
                return Err(bad);
            }
            let mask = (1u128 << width) - 1;
            let (mut acc, mut bits, mut used) = (0u128, 0, 0);
            for bytes in group.chunks_exact_mut(W) {
                while bits < width {
                    let next = src.next().ok_or(Error::Invalid("short packed data"))?;
                    acc |= u128::from(next) << bits;
                    bits += 8;
                }
                let code = (acc & mask) as u64;
                used |= code;
                acc >>= width;
                bits -= width;
                let residual = (code >> 1) ^ 0u64.wrapping_sub(code & 1);
                step = step.wrapping_add(residual);
                last = last.wrapping_add(step);
                bytes.copy_from_slice(&last.to_le_bytes()[..W]);
            }
            if acc != 0 || width != 64 - used.leading_zeros() {
                return Err(bad);
            }
        }
        if src.next().is_some() {
            return Err(bad);
        }
        Ok(output.len())
    }
}

use std::io::Write;

struct Digits;
impl Transform for Digits {
    fn bound(&self, n: usize) -> usize {
        n.saturating_mul(2)
    }
    fn forward(&self, input: &[u8], mut output: &mut [u8]) -> Result<usize> {
        let len = output.len();
        let mut bytes = input.iter().copied().peekable();
        while let Some(b) = bytes.next() {
            if b.is_ascii_digit()
                && let Some(second) = bytes.next_if(u8::is_ascii_digit)
            {
                output.write_all(&[128 + 10 * (b - b'0') + (second - b'0')])?;
            } else if b >= 128 {
                output.write_all(&[255, b])?;
            } else {
                output.write_all(&[b])?
            }
        }
        Ok(len - output.len())
    }
    fn reverse(&self, input: &[u8], mut output: &mut [u8]) -> Result<usize> {
        let len = output.len();
        let mut bytes = input.iter().copied();
        while let Some(b) = bytes.next() {
            match b {
                0..=127 => output.write_all(&[b])?,
                128..=227 => output.write_all(&[b'0' + (b - 128) / 10, b'0' + (b - 128) % 10])?,
                255 => {
                    let escaped = bytes
                        .next()
                        .filter(|&v| v >= 128)
                        .ok_or(Error::Invalid("digit escape"))?;
                    output.write_all(&[escaped])?;
                }
                _ => return Err(Error::Invalid("digit pair")),
            }
        }
        Ok(len - output.len())
    }
}

fn take<const N: usize>(input: &mut &[u8]) -> Result<[u8; N]> {
    let (a, b) = input
        .split_first_chunk()
        .ok_or(Error::Invalid("short numeric field"))?;
    *input = b;
    Ok(*a)
}

/// The tag is a storage decision only. An integer or scaled integer is accepted
/// exclusively when the inverse division reproduces all sixty-four input bits.
fn quantity(bytes: [u8; 8], dst: &mut &mut [u8]) -> Result<()> {
    let value = f64::from_le_bytes(bytes);
    let integer = value as i32;
    if f64::from(integer).to_le_bytes() == bytes {
        if (0..248).contains(&integer) {
            dst.write_all(&[integer as u8 + 2])?
        } else if let Ok(small) = i16::try_from(integer) {
            dst.write_all(&[250])?;
            dst.write_all(&small.to_le_bytes())?
        } else {
            dst.write_all(&[251])?;
            dst.write_all(&integer.to_le_bytes())?
        }
        return Ok(());
    }
    for (tag, scale) in [(252, 1000.0), (253, 1_000_000.0)] {
        let n = (value * scale).round() as i32;
        if (f64::from(n) / scale).to_le_bytes() == bytes {
            dst.write_all(&[tag])?;
            dst.write_all(&n.to_le_bytes())?;
            return Ok(());
        }
    }
    dst.write_all(&[254])?;
    dst.write_all(&bytes)?;
    Ok(())
}

struct Exact<const PRESENT: bool>;
impl<const PRESENT: bool> Transform for Exact<PRESENT> {
    fn bound(&self, n: usize) -> usize {
        if PRESENT { n } else { n.saturating_add(n / 8) }
    }
    fn forward(&self, mut src: &[u8], mut dst: &mut [u8]) -> Result<usize> {
        let n = dst.len();
        while !src.is_empty() {
            if PRESENT {
                let [tag] = take(&mut src)?;
                match tag {
                    0 | 1 => {
                        dst.write_all(&[tag])?;
                        continue;
                    }
                    2 => {}
                    _ => return Err(Error::Invalid("presence tag")),
                }
            }
            quantity(take(&mut src)?, &mut dst)?;
        }
        Ok(n - dst.len())
    }
    fn reverse(&self, mut src: &[u8], mut dst: &mut [u8]) -> Result<usize> {
        let n = dst.len();
        while !src.is_empty() {
            let [tag] = take(&mut src)?;
            if PRESENT {
                dst.write_all(&[tag.min(2)])?;
                if tag < 2 {
                    continue;
                }
            }
            let bytes = match tag {
                2..=249 => f64::from(tag - 2).to_le_bytes(),
                250 => f64::from(i16::from_le_bytes(take(&mut src)?)).to_le_bytes(),
                251..=253 => {
                    let scale = [1., 1000., 1_000_000.][usize::from(tag - 251)];
                    (f64::from(i32::from_le_bytes(take(&mut src)?)) / scale).to_le_bytes()
                }
                254 => take(&mut src)?,
                _ => return Err(Error::Invalid("numeric tag")),
            };
            dst.write_all(&bytes)?;
        }
        Ok(n - dst.len())
    }
}
