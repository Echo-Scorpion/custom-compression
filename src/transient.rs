//! Shared restrictions for stand-alone blocks carried inside temporary messages.
//! Never consult a private dictionary, transform, or site-specific method here.
use crate::{CodecId, Engine, Error, Identity, Method, Options, Result, TransformId};

pub(crate) fn check_options(engine: &Engine, len: usize, options: Options) -> Result<CodecId> {
    let codec = engine.preferred_codec(len, options);
    if options.dictionary.is_some()
        || options.transform != TransformId::NONE
        || !matches!(codec, CodecId::STORE | CodecId::ZSTD | CodecId::LZ4)
    {
        return Err(Error::Invalid("message encoding"));
    }
    Ok(codec)
}

pub(crate) fn compress(
    engine: &Engine,
    body: &[u8],
    options: Options,
    output: u64,
    counted_header: usize,
) -> Result<Option<Vec<u8>>> {
    let codec = check_options(engine, body.len(), options)?;
    if codec == CodecId::STORE {
        return Ok(None);
    }
    let block = engine.encode(body, options)?;
    let allowed = block
        .len()
        .saturating_add(counted_header)
        .saturating_mul(engine.limits().max_expansion);
    if matches!(options.method, Method::Require(_))
        || (block.len() < body.len() && output <= allowed as u64)
    {
        Ok(Some(block))
    } else {
        Ok(None)
    }
}

pub(crate) fn decode(
    engine: &Engine,
    b: &[u8],
    cap: usize,
    expected: Option<Identity>,
) -> Result<Vec<u8>> {
    engine.decode_where(b, expected, |info| {
        if !matches!(info.codec, CodecId::ZSTD | CodecId::LZ4)
            || info.dictionary.is_some()
            || info.transform != TransformId::NONE
        {
            return Err(Error::Invalid("message block"));
        }
        if info.original.len > cap as u64 {
            return Err(Error::Limit("message body"));
        }
        Ok(())
    })
}
