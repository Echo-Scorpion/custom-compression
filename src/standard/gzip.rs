use crate::{Error, Result, buffer};
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use std::io::{self, Read, Write};

/// Exact output ceiling including the header and trailer.
struct Sink {
    cap: usize,
    bytes: Vec<u8>,
}
impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.cap - self.bytes.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let needed = self.bytes.len() + data.len();
        if needed > self.bytes.capacity() {
            let room = self
                .bytes
                .capacity()
                .saturating_mul(2)
                .max(needed)
                .max(128)
                .min(self.cap);
            self.bytes
                .try_reserve_exact(room - self.bytes.len())
                .map_err(|_| io::ErrorKind::OutOfMemory)?;
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn failure(err: io::Error) -> Error {
    match err.kind() {
        io::ErrorKind::FileTooLarge => Error::Limit("gzip body"),
        io::ErrorKind::OutOfMemory => Error::Allocation,
        _ => Error::Codec("gzip body encode"),
    }
}

pub(super) fn encode(input: &[u8], level: i32, cap: usize) -> Result<Vec<u8>> {
    if !(0..=9).contains(&level) {
        return Err(Error::Invalid("gzip level"));
    }
    let mut encoder = GzEncoder::new(
        Sink {
            cap,
            bytes: Vec::new(),
        },
        Compression::new(level as u32),
    );
    encoder.write_all(input).map_err(failure)?;
    let mut out = encoder.finish().map_err(failure)?.bytes;
    out.shrink_to_fit();
    Ok(out)
}

pub(super) fn decode(input: &[u8], expected: usize) -> Result<Vec<u8>> {
    // A BufRead decoder preserves any bytes after this one member. The
    // final read must encounter a verified trailer, including for empty data.
    // Confine optional fields to a bounded prefix while the constructor
    // parses them. Only release the remaining bytes after that succeeds.
    let mut reader = GzDecoder::new(input.take(65536));
    if reader.header().is_none() {
        if reader.get_ref().limit() == 0 {
            return Err(Error::Limit("gzip header"));
        }
        return Err(Error::Invalid("gzip header"));
    }
    reader.get_mut().set_limit(input.len() as u64);
    let mut out = buffer(expected)?;
    reader
        .read_exact(&mut out)
        .map_err(|_| Error::Invalid("gzip member"))?;
    if reader
        .read(&mut [0])
        .map_err(|_| Error::Invalid("gzip trailer"))?
        != 0
        || !reader.into_inner().into_inner().is_empty()
    {
        return Err(Error::Invalid("gzip coverage"));
    }
    Ok(out)
}
