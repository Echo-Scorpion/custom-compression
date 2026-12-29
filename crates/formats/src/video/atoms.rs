//! Checked box headers with absolute offsets into the complete source.
use crate::{Error, Result};

pub(super) fn get<const N: usize>(data: &[u8], at: usize) -> Result<[u8; N]> {
    data.get(at..)
        .and_then(|s| s.get(..N))
        .ok_or(Error::Invalid("truncated MP4 field"))
        .map(|s| s.try_into().unwrap())
}
pub(super) fn short(data: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_be_bytes(get(data, at)?))
}
pub(super) fn word(data: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(get(data, at)?))
}
pub(super) fn long(data: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_be_bytes(get(data, at)?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Header {
    pub kind: [u8; 4],
    pub start: usize,
    pub payload: usize,
    pub end: usize,
}
impl Header {
    pub(super) fn parse(data: &[u8], start: usize, end: usize) -> Result<Self> {
        let kind = get(data, 4)?;
        let (size, width) = match word(data, 0)? {
            0 => return Err(Error::Invalid("open-ended MP4 box")),
            1 => (
                usize::try_from(long(data, 8)?).map_err(|_| Error::Limit("MP4 box"))?,
                16,
            ),
            n => (n as usize, 8),
        };
        if size < width || size > end.saturating_sub(start) {
            return Err(Error::Invalid("MP4 box length"));
        }
        Ok(Self {
            kind,
            start,
            payload: start + width,
            end: start + size,
        })
    }
    pub fn width(self) -> usize {
        self.payload - self.start
    }
    pub fn size(self) -> usize {
        self.end - self.start
    }

    pub(super) fn bind(self, bytes: &[u8]) -> Result<Atom<'_>> {
        let data = bytes
            .get(self.width()..self.size())
            .ok_or(Error::Invalid("MP4 box length"))?;
        Ok(Atom { header: self, data })
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Atom<'a> {
    pub header: Header,
    pub data: &'a [u8],
}

pub(super) struct Budget {
    pub atoms: usize,
    pub samples: usize,
    pub aux: u64,
}
impl Budget {
    pub fn charge(&mut self, n: usize) -> Result<()> {
        self.aux = self
            .aux
            .checked_sub(n as u64)
            .ok_or(Error::Limit("MP4 work"))?;
        Ok(())
    }
}

pub(super) fn list<'a>(
    mut data: &'a [u8],
    mut start: usize,
    budget: &mut Budget,
) -> Result<Vec<Atom<'a>>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        budget.atoms = budget
            .atoms
            .checked_sub(1)
            .ok_or(Error::Limit("MP4 boxes"))?;
        budget.charge(std::mem::size_of::<Atom>())?;
        let end = start
            .checked_add(data.len())
            .ok_or(Error::Limit("MP4 offset"))?;
        let header = Header::parse(data, start, end)?;
        out.try_reserve(1).map_err(|_| Error::Allocation)?;
        out.push(header.bind(data)?);
        data = &data[header.size()..];
        start = header.end;
    }
    Ok(out)
}
impl<'a> Atom<'a> {
    pub fn children(self, budget: &mut Budget, allowed: &[&[u8; 4]]) -> Result<Vec<Self>> {
        let children = list(self.data, self.header.payload, budget)?;
        if children.iter().any(|b| !allowed.contains(&&b.header.kind)) {
            return Err(Error::Invalid("unsupported MP4 feature"));
        }
        Ok(children)
    }
    /// Check version zero, no flags, count and exact table size.
    pub fn rows(self, width: usize) -> Result<&'a [u8]> {
        if word(self.data, 0)? != 0 {
            return Err(Error::Invalid("MP4 table version"));
        }
        self.versioned_rows(width)
    }
    pub fn versioned_rows(self, width: usize) -> Result<&'a [u8]> {
        let n = word(self.data, 4)? as usize;
        if n == 0 || n.checked_mul(width) != Some(self.data.len() - 8) {
            return Err(Error::Invalid("MP4 table size"));
        }
        Ok(&self.data[8..])
    }
}
pub(super) fn optional<'a>(boxes: &[Atom<'a>], kind: &[u8; 4]) -> Result<Option<Atom<'a>>> {
    let mut found = boxes.iter().filter(|b| &b.header.kind == kind);
    let item = found.next().copied();
    if found.next().is_some() {
        return Err(Error::Invalid("duplicate MP4 box"));
    }
    Ok(item)
}
pub(super) fn one<'a>(boxes: &[Atom<'a>], kind: &[u8; 4]) -> Result<Atom<'a>> {
    optional(boxes, kind)?.ok_or(Error::Invalid("missing MP4 box"))
}
