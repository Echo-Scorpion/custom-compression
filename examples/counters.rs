//! A complete little-endian counter series parser, independent of any serializer dependency.
use custom_compression::{Engine, Error, Options, Result, Section, TransformId};
use std::io::Cursor;

fn checked(bytes: &[u8]) -> Result<Vec<u64>> {
    let (header, items) = bytes
        .split_first_chunk::<8>()
        .ok_or(Error::Invalid("counters"))?;
    let n = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
    if &header[..4] != b"CTR1" || n == 0 || n.checked_mul(8) != Some(items.len()) {
        return Err(Error::Invalid("counters"));
    }
    Ok(items
        .chunks_exact(8)
        .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
        .collect())
}

fn main() -> Result<()> {
    let mut bytes = Vec::new();
    let engine = Engine::default();
    let mut archive = engine.segment_writer(&mut bytes)?;
    for day in 0..3u64 {
        let mut data = b"CTR1".to_vec();
        data.extend(500u32.to_le_bytes());
        data.extend((day * 500..day * 500 + 500).flat_map(u64::to_le_bytes));
        checked(&data)?;
        let hints = [
            Section::new(8, TransformId::NONE),
            Section::new(4000, TransformId::PACK64),
        ];
        archive.push_sections(&data, &hints, Options::default())?;
    }
    let trusted = archive.finish()?;
    let mut reader = engine.open_archive(Cursor::new(&bytes), trusted.root)?;
    let second = reader.read_segment(1, checked)?;
    assert_eq!(second, (500..1000u64).collect::<Vec<_>>());
    println!(
        "Read {} counters from {} archived bytes",
        second.len(),
        trusted.stored_len
    );
    Ok(())
}
