//! Optional site codec for trusted storage workers. Keep the versioned reader available.
use super::{area, invalid};
use crate::{Error, FormatLimits, Result};
use custom_compression::{Codec, CodecId};
use image::{ImageDecoder, codecs::jpeg::JpegDecoder};
use lepton_jpeg::{EnabledFeatures, SingleThreadPool, decode_lepton, encode_lepton_verify};
use std::io::Cursor;

pub const JPEG: CodecId = CodecId(0x8102);
const HEADER: usize = 16;

#[derive(Debug, Clone, Copy)]
pub struct ExactJpeg {
    limits: FormatLimits,
}
impl ExactJpeg {
    pub fn new(limits: FormatLimits) -> Self {
        Self { limits }
    }
    fn config(&self, (w, h): (u32, u32), original: usize) -> Result<EnabledFeatures> {
        let mut config = EnabledFeatures::compat_lepton_vector_write();
        area((w, h), self.limits)?;
        if original == 0
            || original > self.limits.max_input_bytes
            || original > config.max_jpeg_file_size as usize
            || w > config.max_jpeg_width
            || h > config.max_jpeg_height
        {
            return Err(Error::Limit("JPEG size"));
        }
        config.max_processor_threads = 1;
        config.max_partitions = 1;
        config.max_jpeg_file_size = original as u32;
        config.max_jpeg_width = w;
        config.max_jpeg_height = h;
        Ok(config)
    }
    fn dimensions(&self, data: &[u8]) -> Result<(u32, u32)> {
        self.limits.check_input(data)?;
        if !data.starts_with(&[0xff, 0xd8]) || !data.ends_with(&[0xff, 0xd9]) {
            return Err(Error::Invalid("JPEG envelope"));
        }
        Ok(JpegDecoder::new(Cursor::new(data))
            .map_err(invalid)?
            .dimensions())
    }
}

impl Codec for ExactJpeg {
    fn encoded_bound(&self, n: usize) -> usize {
        self.limits.codec_cap(n)
    }
    fn encode_into(&self, data: &[u8], _: i32, out: &mut [u8]) -> Result<usize> {
        let size = self.dimensions(data)?;
        let cfg = self.config(size, data.len())?;
        let (packed, _) = encode_lepton_verify(data, &cfg, &SingleThreadPool::default())
            .map_err(|_| Error::Codec("unsupported JPEG"))?;
        let n = packed
            .len()
            .checked_add(HEADER)
            .filter(|&x| x <= out.len() && x <= u32::MAX as usize)
            .ok_or(Error::Limit("JPEG encoded size"))?;
        self.limits.check_output(n)?;
        out[..4].copy_from_slice(b"JLR1");
        out[4..8].copy_from_slice(&size.0.to_le_bytes());
        out[8..12].copy_from_slice(&size.1.to_le_bytes());
        out[12..16].copy_from_slice(&(packed.len() as u32).to_le_bytes());
        out[HEADER..n].copy_from_slice(&packed);
        Ok(n)
    }
    fn decode_into(&self, data: &[u8], out: &mut [u8]) -> Result<usize> {
        self.limits.check_output(data.len())?;
        let (head, payload) = data
            .split_at_checked(HEADER)
            .ok_or(Error::Invalid("JPEG header"))?;
        let word = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap());
        if &head[..4] != b"JLR1" || word(12) as usize != payload.len() || payload.is_empty() {
            return Err(Error::Invalid("JPEG record"));
        }
        let size = (word(4), word(8));
        let cfg = self.config(size, out.len())?;
        let mut dst = Cursor::new(&mut *out);
        decode_lepton(
            &mut Cursor::new(payload),
            &mut dst,
            &cfg,
            &SingleThreadPool::default(),
        )
        .map_err(|_| Error::Codec("JPEG recovery"))?;
        if dst.position() != out.len() as u64 || self.dimensions(out)? != size {
            return Err(Error::Integrity);
        }
        Ok(out.len())
    }
}
