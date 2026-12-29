use super::{JobEntry, JobReceipt};
use crate::{Engine, Error, Result, library::manifest::Part, wire::Input};
use std::collections::HashSet;

pub(super) struct Link {
    pub entry: usize,
    pub start: u64,
    pub block: usize,
}
pub(super) struct Catalog {
    pub parts: Vec<Part>,
    pub entries: Vec<JobEntry>,
    pub links: Vec<Link>,
}

impl Catalog {
    pub fn parse(index: &[u8], receipt: JobReceipt, engine: &Engine) -> Result<Self> {
        let mut src = Input(index);
        let mut parts = Vec::new();
        let mut unique = HashSet::new();
        let limits = engine.limits();
        parts
            .try_reserve_exact(receipt.blocks as usize)
            .map_err(|_| Error::Allocation)?;
        unique
            .try_reserve(receipt.blocks as usize)
            .map_err(|_| Error::Allocation)?;
        let mut offset = 4u64;
        for _ in 0..receipt.blocks {
            engine.checkpoint()?;
            let part = Part::parse(&mut src, offset, limits)?;
            if !unique.insert(part.hash) {
                return Err(Error::Invalid("duplicate job block"));
            }
            offset = offset
                .checked_add(part.stored.into())
                .ok_or(Error::Invalid("job offsets"))?;
            parts.push(part);
        }
        if offset != receipt.data_end(index.len())? {
            return Err(Error::Invalid("job payload size"));
        }
        let mut entries = Vec::<JobEntry>::new();
        let mut links = Vec::new();
        entries
            .try_reserve_exact(receipt.entries as usize)
            .map_err(|_| Error::Allocation)?;
        links
            .try_reserve_exact(receipt.references as usize)
            .map_err(|_| Error::Allocation)?;
        let mut total = 0u64;
        let mut next = 0;
        for entry in 0..receipt.entries as usize {
            engine.checkpoint()?;
            let (item, count) = JobEntry::parse(&mut src)?;
            if item.revision.scope != receipt.job.scope
                || entries.last().is_some_and(|prev| prev.key() >= item.key())
            {
                return Err(Error::Invalid("job catalog order or scope"));
            }
            if count as usize > receipt.references as usize - links.len() {
                return Err(Error::Invalid("job reference count"));
            }
            let mut pos = 0u64;
            for _ in 0..count {
                engine.checkpoint()?;
                let block = src.u32()? as usize;
                let p = parts.get(block).ok_or(Error::Invalid("job reference"))?;
                if block > next {
                    return Err(Error::Invalid("job block order"));
                }
                if block == next {
                    next += 1;
                }
                links.push(Link {
                    entry,
                    start: pos,
                    block,
                });
                pos = pos
                    .checked_add(p.len.into())
                    .ok_or(Error::Invalid("job length"))?;
            }
            if pos != item.output.len {
                return Err(Error::Invalid("job entry length"));
            }
            total = total.checked_add(pos).ok_or(Error::Invalid("job total"))?;
            entries.push(item);
        }
        src.finish()?;
        if links.len() != receipt.references as usize
            || next != parts.len()
            || total != receipt.logical_bytes
        {
            return Err(Error::Invalid("incomplete job catalog"));
        }
        Ok(Self {
            parts,
            entries,
            links,
        })
    }
}
