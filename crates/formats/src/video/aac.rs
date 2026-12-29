//! MPEG-4 descriptors for a restricted AAC-LC profile, independent of bitrate and track IDs.
use super::atoms::{short, word};
use crate::{Error, Result};

fn take<'a>(bytes: &mut &'a [u8], tag: u8) -> Result<&'a [u8]> {
    if bytes.first() != Some(&tag) {
        return Err(Error::Invalid("MPEG-4 descriptor"));
    }
    *bytes = &bytes[1..];
    let mut n = 0usize;
    for _ in 0..4 {
        let (&b, rest) = bytes
            .split_first()
            .ok_or(Error::Invalid("descriptor size"))?;
        n = (n << 7) | usize::from(b & 127);
        *bytes = rest;
        if b & 128 == 0 {
            let (value, more) = bytes
                .split_at_checked(n)
                .ok_or(Error::Invalid("descriptor payload"))?;
            *bytes = more;
            return Ok(value);
        }
    }
    Err(Error::Invalid("descriptor length"))
}

pub(super) fn config(entry: &[u8], esds: &[u8], scale: u32) -> Result<Vec<u8>> {
    if word(esds, 0)? != 0 || short(entry, 8)? != 0 || short(entry, 18)? != 16 {
        return Err(Error::Invalid("AAC entry"));
    }
    let mut bytes = &esds[4..];
    let mut es = take(&mut bytes, 3)?;
    if !bytes.is_empty() || es.get(2) != Some(&0) {
        return Err(Error::Invalid("AAC descriptor flags"));
    }
    es = &es[3..];
    let mut decoder = take(&mut es, 4)?;
    if decoder.len() < 13
        || !decoder.starts_with(&[0x40, 0x15])
        || take(&mut es, 6)? != [2]
        || !es.is_empty()
    {
        return Err(Error::Invalid("AAC stream type"));
    }
    decoder = &decoder[13..];
    let cfg = take(&mut decoder, 5)?;
    // Two bytes for plain AAC-LC. Permit the explicit absent-SBR extension used by FFmpeg.
    if !decoder.is_empty() || !(cfg.len() == 2 || cfg.len() == 5 && cfg[2..] == [0x56, 0xe5, 0]) {
        return Err(Error::Invalid("AAC extensions"));
    }
    let info = short(cfg, 0)?;
    let rates = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let channels = (info >> 3) & 15;
    let rate = rates
        .get(usize::from((info >> 7) & 15))
        .ok_or(Error::Invalid("AAC rate"))?;
    if info >> 11 != 2
        || info & 7 != 0
        || !matches!(channels, 1 | 2)
        || channels != short(entry, 16)?
        || *rate != scale
        || *rate > 65535
        || word(entry, 24)? != (*rate << 16)
    {
        return Err(Error::Invalid("AAC configuration"));
    }
    Ok(cfg.to_vec())
}
