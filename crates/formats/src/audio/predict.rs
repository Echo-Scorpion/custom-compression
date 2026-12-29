mod kernels;
use super::Pcm;
use crate::{Error, Result};
use custom_compression::{Transform, TransformId};

pub const PCM_DELTA: TransformId = TransformId(0x8202);
const HEADER: usize = 16;
/// Per-channel integer prediction, signed residual folding and byte separation.
#[derive(Clone, Copy, Debug)]
pub struct PcmDelta(Option<Pcm>);
impl PcmDelta {
    pub fn new(pcm: Pcm) -> Result<Self> {
        pcm.check()?;
        Ok(Self(Some(pcm)))
    }
    /// The decoder does not need an application schema or prior signal format.
    pub fn reader() -> Self {
        Self(None)
    }
}
impl Transform for PcmDelta {
    fn bound(&self, len: usize) -> usize {
        len.saturating_add(HEADER)
    }
    fn forward(&self, input: &[u8], out: &mut [u8]) -> Result<usize> {
        let f = self.0.ok_or(Error::Invalid("PCM encoder format"))?;
        let size = f.frame_bytes();
        let n = input.len() / size;
        if n == 0 || n * size != input.len() || out.len() < self.bound(input.len()) {
            return Err(Error::Invalid("PCM input"));
        }
        let (head, body) = out.split_at_mut(HEADER);
        head.fill(0);
        head[..4].copy_from_slice(b"APD1");
        head[4] = f.channels as u8;
        head[5] = f.bits as u8;
        let orders = &mut head[8..8 + usize::from(f.channels)];
        let body = &mut body[..input.len()];
        match f.bits {
            8 => kernels::forward::<1>(input, orders, body),
            16 => kernels::forward::<2>(input, orders, body),
            24 => kernels::forward::<3>(input, orders, body),
            32 => kernels::forward::<4>(input, orders, body),
            _ => unreachable!("checked PCM width"),
        }
        Ok(HEADER + input.len())
    }
    fn reverse(&self, input: &[u8], out: &mut [u8]) -> Result<usize> {
        let (head, body) = input
            .split_at_checked(HEADER)
            .ok_or(Error::Invalid("PCM header"))?;
        let f = Pcm {
            bits: u16::from(head[5]),
            channels: u16::from(head[4]),
            rate: 1,
        };
        f.check()?;
        let size = f.frame_bytes();
        let n = body.len() / size;
        let end = 8 + usize::from(f.channels);
        if &head[..4] != b"APD1"
            || head[6..8] != [0, 0]
            || head[8..end].iter().any(|&o| o > 2)
            || head[end..].iter().any(|&x| x != 0)
            || n == 0
            || n * size != body.len()
            || body.len() != out.len()
        {
            return Err(Error::Invalid("PCM lanes"));
        }
        let orders = &head[8..end];
        match f.bits {
            8 => kernels::reverse::<1>(body, orders, out),
            16 => kernels::reverse::<2>(body, orders, out),
            24 => kernels::reverse::<3>(body, orders, out),
            32 => kernels::reverse::<4>(body, orders, out),
            _ => unreachable!("checked PCM width"),
        }
        Ok(body.len())
    }
}
