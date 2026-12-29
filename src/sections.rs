//! One envelope and one codec for adjacent columns. Sections cannot contain sections.
use crate::{Error, Result, Transform, TransformId, transform::builtin};

/// Caller-supplied length and built-in processing hint for one adjacent byte interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub len: usize,
    pub transform: TransformId,
}
impl Section {
    pub fn new(len: usize, transform: TransformId) -> Self {
        Self { len, transform }
    }
    fn method(self) -> Result<Option<&'static dyn Transform>> {
        match self.transform {
            TransformId::NONE => Ok(None),
            TransformId::SECTIONS => Err(Error::Invalid("nested section")),
            id => builtin(id).map(Some).ok_or(Error::UnknownTransform(id)),
        }
    }
}
pub(crate) const MAX_SECTIONS: usize = 4096;
const ENTRY: usize = 10;
pub(crate) struct Mixed<'a> {
    plan: &'a [Section],
    capacity: usize,
}

pub(crate) static READER: Mixed<'static> = Mixed {
    plan: &[],
    capacity: 0,
};
impl<'a> Mixed<'a> {
    pub fn new(plan: &'a [Section], len: usize) -> Result<Self> {
        if plan.is_empty() || plan.len() > MAX_SECTIONS {
            return Err(Error::Limit("section count"));
        }
        let mut remaining = len;
        let mut capacity = 2 + plan.len() * ENTRY;
        for &s in plan {
            if s.len == 0 || s.len > remaining {
                return Err(Error::Invalid("section length"));
            }
            let size = s.method()?.map_or(s.len, |filter| filter.bound(s.len));
            capacity = capacity
                .checked_add(size)
                .ok_or(Error::Limit("section size"))?;
            remaining -= s.len;
        }
        if remaining != 0 {
            return Err(Error::Invalid("section coverage"));
        }
        Ok(Self { plan, capacity })
    }
}
impl Transform for Mixed<'_> {
    fn bound(&self, _: usize) -> usize {
        self.capacity
    }
    fn forward(&self, mut src: &[u8], dst: &mut [u8]) -> Result<usize> {
        if self.plan.is_empty() || dst.len() < self.capacity {
            return Err(Error::Invalid("section plan"));
        }
        dst[..2].copy_from_slice(&(self.plan.len() as u16).to_le_bytes());
        let (table, data) = dst[2..].split_at_mut(self.plan.len() * ENTRY);
        let mut pos = 0;
        for (&s, row) in self.plan.iter().zip(table.chunks_exact_mut(ENTRY)) {
            let (bytes, rest) = src.split_at(s.len);
            src = rest;
            let n = if let Some(method) = s.method()? {
                method.forward(bytes, &mut data[pos..pos + method.bound(s.len)])?
            } else {
                data[pos..pos + s.len].copy_from_slice(bytes);
                s.len
            };
            row[..2].copy_from_slice(&s.transform.0.to_le_bytes());
            row[2..6].copy_from_slice(&(s.len as u32).to_le_bytes());
            row[6..].copy_from_slice(&(n as u32).to_le_bytes());
            pos += n;
        }
        Ok(2 + table.len() + pos)
    }
    fn reverse(&self, src: &[u8], mut dst: &mut [u8]) -> Result<usize> {
        let len = dst.len();
        let (count, src) = src
            .split_first_chunk()
            .ok_or(Error::Invalid("section count"))?;
        let count = usize::from(u16::from_le_bytes(*count));
        if count == 0 || count > MAX_SECTIONS {
            return Err(Error::Limit("section count"));
        }
        let (table, mut data) = src
            .split_at_checked(count * ENTRY)
            .ok_or(Error::Invalid("section table"))?;
        for row in table.chunks_exact(ENTRY) {
            let id = TransformId(u16::from_le_bytes(row[..2].try_into().unwrap()));
            let plain = u32::from_le_bytes(row[2..6].try_into().unwrap()) as usize;
            let encoded = u32::from_le_bytes(row[6..].try_into().unwrap()) as usize;
            if plain == 0 || encoded == 0 {
                return Err(Error::Invalid("section length"));
            }
            let (bytes, remaining) = data
                .split_at_checked(encoded)
                .ok_or(Error::Invalid("section source"))?;
            let (out, rest) = dst
                .split_at_mut_checked(plain)
                .ok_or(Error::Invalid("section destination"))?;
            match Section::new(plain, id).method()? {
                Some(filter) => {
                    if filter.reverse(bytes, out)? != plain {
                        return Err(Error::Invalid("section size"));
                    }
                }
                None if encoded == plain => out.copy_from_slice(bytes),
                None => return Err(Error::Invalid("raw section length")),
            }
            data = remaining;
            dst = rest;
        }
        if !dst.is_empty() || !data.is_empty() {
            return Err(Error::Invalid("section coverage"));
        }
        Ok(len)
    }
}
