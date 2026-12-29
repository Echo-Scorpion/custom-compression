//! Canonical CCP1 catalog. Fixed records precede entry headers and their ordinals.
use super::{Job, JobEntry, JobReceipt, JobView, Revision, Scope, ViewSpec};
use crate::library::manifest;
use crate::{
    Digest, Error, Limits, Result,
    wire::{self, Input},
};
use sha2::{Digest as _, Sha256};

pub(super) const MAGIC: &[u8; 4] = b"CCP1";
pub(super) const FOOTER: usize = 112;
const END: &[u8; 4] = b"PEND";
const FIXED: usize = 192;

impl JobReceipt {
    pub(super) fn index_size(self, limits: Limits) -> Result<usize> {
        if self.job.expires <= self.job.issued || self.blocks > self.references || self.entries == 0
        {
            return Err(Error::Invalid("job dimensions"));
        }
        let n = u64::from(self.blocks) * manifest::ENTRY as u64
            + u64::from(self.entries) * FIXED as u64
            + u64::from(self.references) * 4;
        if self.entries > limits.max_chunks
            || self.references > limits.max_chunks
            || self.logical_bytes > limits.max_total_bytes
            || self.stored_len > limits.max_stored_bytes
            || n + FOOTER as u64 > limits.max_manifest_bytes as u64
            || n + FOOTER as u64 + 4 > limits.max_stored_bytes
        {
            return Err(Error::Limit("job size"));
        }
        Ok(n as usize)
    }
    pub(super) fn data_end(self, index_len: usize) -> Result<u64> {
        self.stored_len
            .checked_sub(index_len as u64 + FOOTER as u64)
            .filter(|&n| n >= 4)
            .ok_or(Error::Invalid("job size"))
    }
    pub(super) fn seal(&mut self, index: &[u8]) -> Vec<u8> {
        let mut footer = Vec::with_capacity(FOOTER);
        footer.extend_from_slice(&self.job.scope.0.to_le_bytes());
        footer.extend_from_slice(&self.job.id.to_le_bytes());
        footer.extend_from_slice(&self.job.issued.to_le_bytes());
        footer.extend_from_slice(&self.job.expires.to_le_bytes());
        footer.extend_from_slice(&self.job.generation.to_le_bytes());
        footer.extend_from_slice(&self.blocks.to_le_bytes());
        footer.extend_from_slice(&self.entries.to_le_bytes());
        footer.extend_from_slice(&self.references.to_le_bytes());
        footer.extend_from_slice(&self.logical_bytes.to_le_bytes());
        self.root = index_root(index, &footer);
        footer.extend_from_slice(&self.root);
        footer.extend_from_slice(END);
        footer
    }
    pub(super) fn parse(footer: &[u8; FOOTER], stored_len: u64) -> Result<Self> {
        let mut src = Input(footer);
        let job = Job {
            scope: Scope(src.u128()?),
            id: src.u128()?,
            issued: src.u64()?,
            expires: src.u64()?,
            generation: src.u64()?,
        };
        let result = Self {
            job,
            blocks: src.u32()?,
            entries: src.u32()?,
            references: src.u32()?,
            logical_bytes: src.u64()?,
            root: src.array()?,
            stored_len,
        };
        src.expect(END)?;
        src.finish()?;
        Ok(result)
    }
}

pub(super) fn index_root(index: &[u8], prefix: &[u8]) -> Digest {
    Sha256::new()
        .chain_update(MAGIC)
        .chain_update(index)
        .chain_update(prefix)
        .chain_update(END)
        .finalize()
        .into()
}

impl JobEntry {
    pub(super) fn write(self, out: &mut Vec<u8>, count: u32) {
        self.revision.write(out);
        if let Some(view) = self.view {
            out.extend_from_slice(&1u32.to_le_bytes());
            out.extend_from_slice(&view.recipe);
            view.spec.write(out);
        } else {
            out.extend_from_slice(&[0; 108]);
        }
        wire::identity(out, self.output);
        out.extend_from_slice(&count.to_le_bytes());
    }

    pub(super) fn parse(src: &mut Input<'_>) -> Result<(Self, u32)> {
        let revision = Revision::parse(src)?;
        let view = match src.u32()? {
            0 => {
                src.expect(&[0; 104])?;
                None
            }
            1 => Some(JobView {
                recipe: src.array()?,
                spec: ViewSpec::parse(src)?,
            }),
            _ => return Err(Error::Invalid("job entry type")),
        };
        let entry = JobEntry {
            revision,
            view,
            output: src.identity()?,
        };
        Ok((entry, src.u32()?))
    }
}
