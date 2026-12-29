use crate::{Codec, Error, Result};

/// Resolve once before allocating. Only trusted, registered implementations are callable.
pub(crate) enum Resolved<'a> {
    Stored,
    #[cfg(feature = "zstd")]
    Zstd(crate::zstd_reuse::Setup<'a>),
    #[cfg(feature = "lz4")]
    Lz4,
    Registered(&'a dyn Codec),
}

impl Resolved<'_> {
    pub fn encoded_bound(&self, len: usize) -> usize {
        match self {
            Self::Stored => len,
            #[cfg(feature = "zstd")]
            Self::Zstd(_) => zstd::zstd_safe::compress_bound(len),
            #[cfg(feature = "lz4")]
            Self::Lz4 => lz4_flex::block::get_maximum_output_size(len),
            Self::Registered(codec) => codec.encoded_bound(len),
        }
    }

    pub fn encode(&self, input: &[u8], level: i32, out: &mut [u8]) -> Result<usize> {
        let n = match self {
            Self::Stored => {
                out.get_mut(..input.len())
                    .ok_or(Error::Limit("stored block"))?
                    .copy_from_slice(input);
                input.len()
            }
            #[cfg(feature = "zstd")]
            Self::Zstd(setup) => setup.encode(input, setup.level(level)?, out)?,
            #[cfg(feature = "lz4")]
            Self::Lz4 => lz4_flex::block::compress_into(input, out)
                .map_err(|_| Error::Codec("LZ4 encode"))?,
            Self::Registered(codec) => codec.encode_into(input, level, out)?,
        };
        if n > out.len() {
            return Err(Error::Invalid("codec output length"));
        }
        Ok(n)
    }

    pub fn decode(&self, body: &[u8], out: &mut [u8]) -> Result<()> {
        let n = match self {
            Self::Stored => {
                if body.len() != out.len() {
                    return Err(Error::Invalid("raw length"));
                }
                out.copy_from_slice(body);
                out.len()
            }
            #[cfg(feature = "zstd")]
            Self::Zstd(setup) => {
                if !body.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
                    || zstd::zstd_safe::find_frame_compressed_size(body) != Ok(body.len())
                {
                    return Err(Error::Invalid("Zstd frame"));
                }
                setup.decode(body, out)?
            }
            #[cfg(feature = "lz4")]
            Self::Lz4 => lz4_flex::block::decompress_into(body, out)
                .map_err(|_| Error::Codec("LZ4 decode"))?,
            Self::Registered(codec) => codec.decode_into(body, out)?,
        };
        if n != out.len() {
            return Err(Error::Invalid("decoded size"));
        }
        Ok(())
    }
}
