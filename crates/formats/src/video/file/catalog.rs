use super::super::{Budget, Header, Layout, word};
use super::io::Io;
use crate::{Error, Result};
use std::io::{Read, Seek};

/// Keep only top-level positions and the movie box. All fields used here
/// must agree with bytes read again in the sequential identity check.
pub(super) struct Catalog {
    pub headers: Vec<Header>,
    pub layout: Layout,
    pub movie: Vec<u8>,
    pub original_movie: custom_compression::Digest,
}

pub(super) fn header(
    io: &mut Io<'_>,
    src: &mut impl Read,
    raw: &mut [u8; 16],
    start: usize,
    len: usize,
) -> Result<Header> {
    if len.saturating_sub(start) < 8 {
        return Err(Error::Invalid("short MP4 header"));
    }
    io.read(src, &mut raw[..8])?;
    if word(raw, 0)? == 1 {
        if len - start < 16 {
            return Err(Error::Invalid("short extended MP4 header"));
        }
        io.read(src, &mut raw[8..])?;
    }
    Header::parse(raw, start, len)
}

pub(super) fn buffer(size: usize, budget: &mut Budget) -> Result<Vec<u8>> {
    budget.charge(size)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size)
        .map_err(|_| Error::Allocation)?;
    bytes.resize(size, 0);
    Ok(bytes)
}

pub(super) fn locate(
    io: &mut Io<'_>,
    src: &mut (impl Read + Seek),
    len: usize,
    budget: &mut Budget,
) -> Result<Catalog> {
    let mut headers = Vec::new();
    let mut start = 0;
    let mut raw = [0; 16];
    while start < len {
        budget.atoms = budget
            .atoms
            .checked_sub(1)
            .ok_or(Error::Limit("MP4 boxes"))?;
        budget.charge(size_of::<Header>())?;
        io.at(src, start)?;
        let item = header(io, src, &mut raw, start, len)?;
        headers.try_reserve(1).map_err(|_| Error::Allocation)?;
        headers.push(item);
        start = item.end;
    }
    let layout = Layout::read(headers.iter().copied(), len)?;
    let info = layout.moov;
    if info.size() > io.limits.max_movie_bytes {
        return Err(Error::Limit("MP4 movie box"));
    }
    let mut movie = buffer(info.size(), budget)?;
    io.at(src, info.start)?;
    io.read(src, &mut movie)?;
    if Header::parse(&movie, info.start, len)? != info {
        return Err(Error::Integrity);
    }
    let original_movie = custom_compression::digest(&movie);
    Ok(Catalog {
        headers,
        layout,
        movie,
        original_movie,
    })
}
