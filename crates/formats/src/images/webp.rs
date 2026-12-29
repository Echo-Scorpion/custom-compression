//! Check both the extended canvas and the actual encoded frame before invoking a codec.
use super::{Error, FormatLimits, Result, area};

fn u24(data: &[u8]) -> u32 {
    u32::from_le_bytes([data[0], data[1], data[2], 0])
}
fn extent(kind: &[u8], data: &[u8]) -> Result<(u32, u32)> {
    match kind {
        b"VP8 " if data.len() >= 10 && data[0] & 1 == 0 && data[3..6] == [0x9d, 1, 0x2a] => {
            let field =
                |at: usize| u32::from(u16::from_le_bytes([data[at], data[at + 1]]) & 0x3fff);
            Ok((field(6), field(8)))
        }
        b"VP8L" if data.len() >= 5 && data[0] == 0x2f && data[4] & 0xe0 == 0 => {
            let packed = u32::from_le_bytes(data[1..5].try_into().unwrap());
            Ok(((packed & 0x3fff) + 1, ((packed >> 14) & 0x3fff) + 1))
        }
        _ => Err(Error::Invalid("WebP bitstream header")),
    }
}

pub(super) fn preflight(mut input: &[u8], limits: FormatLimits) -> Result<(u32, u32)> {
    let (mut canvas, mut frame, mut count) = (None, None, 0);
    while !input.is_empty() {
        if count >= limits.max_parts {
            return Err(Error::Limit("WebP chunks"));
        }
        let (head, rest) = input
            .split_at_checked(8)
            .ok_or(Error::Invalid("WebP chunk"))?;
        let len = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
        let (data, after) = rest
            .split_at_checked(len)
            .ok_or(Error::Invalid("WebP length"))?;
        input = if len & 1 == 0 {
            after
        } else {
            after
                .strip_prefix(&[0])
                .ok_or(Error::Invalid("WebP padding"))?
        };
        match &head[..4] {
            b"VP8X" if count == 0 && len == 10 && data[0] & !0x1c == 0 && data[1..4] == [0; 3] => {
                let size = (u24(&data[4..]) + 1, u24(&data[7..]) + 1);
                area(size, limits)?;
                canvas = Some(size);
            }
            kind @ (b"VP8 " | b"VP8L") if frame.is_none() => {
                let size = extent(kind, data)?;
                area(size, limits)?;
                if canvas.is_some_and(|n| n != size) {
                    return Err(Error::Invalid("WebP canvas mismatch"));
                }
                frame = Some(size);
            }
            b"ALPH" if canvas.is_some() && frame.is_none() => {}
            b"EXIF" | b"XMP " if canvas.is_some() && frame.is_some() => {}
            _ => return Err(Error::Invalid("unsupported WebP chunks")),
        }
        count += 1;
    }
    frame.ok_or(Error::Invalid("missing WebP frame"))
}
