use crate::{Engine, Error, Result, buffer, zstd_reuse::Setup};
use zstd::zstd_safe as frame;

const LOG: u32 = 23;
const WINDOW: u64 = 1 << LOG;

/// Single, ordinary frame without a dictionary identifier. Bound the declared
/// window explicitly since one-shot decoding can use the output as its window.
fn check(data: &[u8], expected: usize) -> Result<()> {
    if data.len() < 6 || !data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) || data[4] & 8 != 0 {
        return Err(Error::Invalid("Zstandard header"));
    }
    let single = data[4] & 32 != 0;
    // The exponent and mantissa are monotone. Log 23, mantissa zero,
    // represents exactly 8 MiB. The native header parser may reject huge
    // descriptors as invalid before exposing the window or content size.
    if !single && u32::from(data[5]) > ((LOG - 10) << 3) {
        return Err(Error::Limit("Zstandard window"));
    }
    let size =
        frame::get_frame_content_size(data).map_err(|_| Error::Invalid("Zstandard header"))?;
    if single && size.ok_or(Error::Invalid("Zstandard single segment"))? > WINDOW {
        return Err(Error::Limit("Zstandard window"));
    }
    if frame::get_dict_id_from_frame(data).is_some() {
        return Err(Error::Invalid("Zstandard dictionary"));
    }
    if size.is_some_and(|n| n != expected as u64) {
        return Err(Error::Integrity);
    }
    if frame::find_frame_compressed_size(data) != Ok(data.len()) {
        return Err(Error::Invalid("Zstandard frame"));
    }
    Ok(())
}

pub(super) fn encode(engine: &Engine, bytes: &[u8], level: i32, cap: usize) -> Result<Vec<u8>> {
    let setup = Setup::standard(engine, LOG);
    let level = setup.level(level)?;
    let mut out = buffer(frame::compress_bound(bytes.len()).min(cap))?;
    let written = setup.encode(bytes, level, &mut out)?;
    out.truncate(written);
    check(&out, bytes.len())?;
    out.shrink_to_fit();
    Ok(out)
}

pub(super) fn decode(engine: &Engine, bytes: &[u8], expected: usize) -> Result<Vec<u8>> {
    check(bytes, expected)?;
    let mut out = buffer(expected)?;
    Setup::standard(engine, LOG).decode(bytes, &mut out)?;
    Ok(out)
}
