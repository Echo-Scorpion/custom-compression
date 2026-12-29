use super::{Key, Library, Pin, Revision, Store};
use crate::{
    Digest, Error, Identity, Limits, Result, digest,
    wire::{self, Input},
};

pub(super) const HEADER: usize = 92;
pub(super) const ENTRY: usize = 40;
pub(super) const DICTIONARY: usize = 36;
pub(super) type Dictionaries = std::collections::BTreeMap<Digest, u32>;

#[derive(Clone, Copy, Debug)]
pub(super) struct Part {
    pub start: u64,
    pub len: u32,
    pub stored: u32,
    pub hash: Digest,
}

impl Part {
    pub fn write(&self, dst: &mut Vec<u8>) {
        dst.extend_from_slice(&self.stored.to_le_bytes());
        dst.extend_from_slice(&self.len.to_le_bytes());
        dst.extend_from_slice(&self.hash);
    }
    pub fn parse(src: &mut Input<'_>, start: u64, limits: Limits) -> Result<Self> {
        let stored = src.u32()?;
        let len = src.u32()?;
        limits.check_record(stored, len)?;
        Ok(Self {
            start,
            len,
            stored,
            hash: src.array()?,
        })
    }
}

#[derive(Clone)]
pub(super) struct Manifest {
    pub parts: Vec<Part>,
    pub dictionaries: Vec<(Digest, u32)>,
    pub original: Identity,
}
fn table_size(parts: usize, dictionaries: usize) -> Result<usize> {
    parts
        .checked_mul(size_of::<Part>())
        .and_then(|n| n.checked_add(dictionaries.checked_mul(size_of::<(Digest, u32)>())?))
        .ok_or(Error::Limit("manifest tables"))
}

fn metadata_size(parts: usize, dictionaries: usize) -> usize {
    // Writer and parser have already checked the full encoded length.
    HEADER + parts * ENTRY + dictionaries * DICTIONARY
}

impl Manifest {
    pub fn first_part(&self, start: u64) -> usize {
        self.parts
            .partition_point(|p| p.start + u64::from(p.len) <= start)
    }
    pub fn table_capacity_bytes(&self) -> usize {
        // Both vectors were checked on construction and never grow.
        table_size(self.parts.capacity(), self.dictionaries.capacity()).unwrap_or(usize::MAX)
    }
    pub fn dictionary_size(&self, id: &Digest) -> Result<usize> {
        let index = self
            .dictionaries
            .binary_search_by(|(key, _)| key.cmp(id))
            .map_err(|_| Error::Integrity)?;
        Ok(self.dictionaries[index].1 as usize)
    }
    pub fn metadata_bytes(&self) -> usize {
        metadata_size(self.parts.len(), self.dictionaries.len())
    }
    pub fn encode(
        revision: Revision,
        original: Identity,
        parts: &[Part],
        dictionaries: &Dictionaries,
    ) -> Result<Vec<u8>> {
        let mut dst = Vec::new();
        dst.try_reserve_exact(metadata_size(parts.len(), dictionaries.len()))
            .map_err(|_| Error::Allocation)?;
        dst.extend_from_slice(b"CMR1");
        revision.write(&mut dst);
        wire::identity(&mut dst, original);
        dst.extend_from_slice(&(parts.len() as u32).to_le_bytes());
        dst.extend_from_slice(&(dictionaries.len() as u32).to_le_bytes());
        for (id, size) in dictionaries {
            dst.extend_from_slice(id);
            dst.extend_from_slice(&size.to_le_bytes());
        }
        for p in parts {
            p.write(&mut dst);
        }
        Ok(dst)
    }
    pub(super) fn parse(bytes: &[u8], pin: Pin, limits: Limits, table_cap: usize) -> Result<Self> {
        if bytes.len() > limits.max_manifest_bytes || digest(bytes) != pin.manifest {
            return Err(Error::Integrity);
        }
        let mut src = Input(bytes);
        src.expect(b"CMR1")?;
        let revision = Revision::parse(&mut src)?;
        let original = src.identity()?;
        if revision != pin.revision || original != pin.original {
            return Err(Error::Integrity);
        }
        let count = src.u32()?;
        if count > limits.max_chunks || original.len > limits.max_total_bytes {
            return Err(Error::Limit("manifest"));
        }
        let deps = src.u32()?;
        if deps > count
            || u64::from(deps) * DICTIONARY as u64 + u64::from(count) * ENTRY as u64
                != src.0.len() as u64
        {
            return Err(Error::Invalid("manifest size"));
        }
        // The immutable dictionary index is already sorted on disk. A flat
        // table keeps retained capacity explicit even for many small dictionaries.
        if table_size(count as usize, deps as usize)? > table_cap {
            return Err(Error::Limit("manifest tables"));
        }
        let mut parts = Vec::new();
        parts
            .try_reserve_exact(count as usize)
            .map_err(|_| Error::Allocation)?;
        let mut dictionaries = Vec::new();
        dictionaries
            .try_reserve_exact(deps as usize)
            .map_err(|_| Error::Allocation)?;
        if table_size(parts.capacity(), dictionaries.capacity())? > table_cap {
            return Err(Error::Limit("manifest tables"));
        }
        let mut dict_cost = 0u64;
        for _ in 0..deps {
            let id = src.array()?;
            let size = src.u32()?;
            if size == 0
                || size as usize > limits.max_dictionary
                || dictionaries.last().is_some_and(|(last, _)| last >= &id)
            {
                return Err(Error::Invalid("dictionary index"));
            }
            dict_cost = dict_cost
                .checked_add(size.into())
                .filter(|&n| n <= limits.max_dictionary_set as u64)
                .ok_or(Error::Limit("dictionary set"))?;
            dictionaries.push((id, size));
        }
        let (mut start, mut total) = (
            0u64,
            (bytes.len() as u64)
                .checked_add(dict_cost)
                .ok_or(Error::Limit("stored bytes"))?,
        );
        for _ in 0..count {
            let part = Part::parse(&mut src, start, limits)?;
            let Part { len, stored, .. } = part;
            parts.push(part);
            start = start
                .checked_add(len.into())
                .ok_or(Error::Invalid("manifest coverage"))?;
            total = total
                .checked_add(stored.into())
                .ok_or(Error::Limit("stored bytes"))?;
        }
        if total > limits.max_stored_bytes {
            return Err(Error::Limit("stored bytes"));
        }
        if start != original.len {
            return Err(Error::Invalid("manifest coverage"));
        }
        src.finish()?;
        Ok(Self {
            parts,
            original,
            dictionaries,
        })
    }
}

impl<S: Store> Library<S> {
    pub(super) fn manifest(&self, pin: Pin, table_cap: usize) -> Result<Manifest> {
        self.engine.checkpoint()?;
        let limits = self.engine.limits();
        let bytes = self
            .store
            .get(Key::Manifest(pin.revision), limits.metadata_cap())?;
        Manifest::parse(&bytes, pin, limits, table_cap)
    }
}
