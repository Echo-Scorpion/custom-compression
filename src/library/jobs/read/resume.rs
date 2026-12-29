//! Exact, restartable transfer of one pinned pack into private staging.
//! Resume operates on the physical bytes. Final verification checks every logical result.
mod partial;
use super::{JobReader, SealedCatalog};
use crate::library::{JobGate, JobReceipt};
use crate::{Digest, Engine, Error, Result, buffer, control::write_all};
use partial::Assembly;
pub use partial::{JobDownloadOptions, PartialFrame};
use sha2::{Digest as _, Sha256};
use std::io::{self, Read, Seek, SeekFrom, Write};

/// Byte counts on a successful download, including the physical CCP1 framing.
/// Seeks, transport headers and any host-side readahead are outside these totals.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JobDownload {
    pub receipt: JobReceipt,
    /// Header, index and footer read from the source and written to staging.
    pub catalog_bytes: u64,
    /// Frame bytes supplied by the source, including any prefix repair.
    pub fetched_bytes: u64,
    /// Stored bytes retained in place, including any verified partial prefix.
    pub reused_bytes: u64,
    /// Only frames that were already complete in staging.
    pub reused_blocks: u32,
    /// Existing frame bytes read in staging to find reusable frames.
    pub inspected_bytes: u64,
    /// Actual bytes written to staging, including the catalog.
    pub written_bytes: u64,
    /// Bytes read back from staging during full verification. References can repeat.
    pub verified_bytes: u64,
}

struct Meter<R> {
    src: R,
    bound: usize,
    bytes: u64,
}

impl<R: Read> Read for Meter<R> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let cap = dst.len().min(self.bound);
        let n = self.src.read(&mut dst[..cap])?;
        if n > cap {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.bytes = self
            .bytes
            .checked_add(n as u64)
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(n)
    }
}
impl<R: Seek> Seek for Meter<R> {
    fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
        self.src.seek(at)
    }
}

impl Engine {
    /// Resume into an exclusively held, private scratch file for this recipient and root.
    /// Recheck every saved frame against a newly authenticated catalog. The request
    /// cap limits each source read, including metadata. Never expose the scratch file
    /// after an error. On a transient interruption a host may retry while the same
    /// approval remains valid. Discard it on withdrawal or a change of authority.
    /// Flush and full readback cannot replace the host's final permission check,
    /// durable sync or atomic installation.
    pub fn resume_job_to_staging(
        &self,
        source: impl Read + Seek,
        root: Digest,
        gate: JobGate<'_>,
        stage: &mut (impl Read + Write + Seek),
        max_request: usize,
    ) -> Result<JobDownload> {
        self.resume_job_to_staging_with(
            source,
            root,
            gate,
            stage,
            JobDownloadOptions::new(max_request),
        )
        .map(|(totals, _)| totals)
    }

    /// As [`Engine::resume_job_to_staging`], with an optional bound on checking
    /// the partial frame. Returns the totals and details of that inspection, if any.
    /// Never expose unverified bytes from the scratch file.
    pub fn resume_job_to_staging_with(
        &self,
        source: impl Read + Seek,
        root: Digest,
        gate: JobGate<'_>,
        stage: &mut (impl Read + Write + Seek),
        options: JobDownloadOptions,
    ) -> Result<(JobDownload, Option<PartialFrame>)> {
        let max_request = options.request;
        let limits = self.limits();
        if max_request == 0 || max_request > limits.max_range_bytes.min(limits.max_working_bytes) {
            return Err(Error::Limit("job download window"));
        }
        let src = Meter {
            src: source,
            bound: max_request,
            bytes: 0,
        };
        let (reader, wire) = self.open_catalog(src, root, gate)?;
        let (mut report, partial) = reader.copy_pack(stage, wire, options)?;
        let mut local = Meter {
            src: stage,
            bound: usize::MAX,
            bytes: 0,
        };
        let receipt = self.open_job(&mut local, root, gate)?.verify()?;
        if receipt != report.receipt {
            return Err(Error::Integrity);
        }
        report.verified_bytes = local.bytes;
        Ok((report, partial))
    }
}

impl<R: Read + Seek> JobReader<'_, Meter<R>> {
    fn copy_pack(
        mut self,
        stage: &mut (impl Read + Write + Seek),
        wire: SealedCatalog,
        options: JobDownloadOptions,
    ) -> Result<(JobDownload, Option<PartialFrame>)> {
        let receipt = self.receipt;
        let initial = stage.seek(SeekFrom::End(0))?;
        if initial > receipt.stored_len {
            return Err(Error::Invalid("trailing staging bytes"));
        }
        let catalog_bytes = self.src.bytes;
        let mut report = JobDownload {
            receipt,
            catalog_bytes,
            fetched_bytes: 0,
            reused_bytes: 0,
            reused_blocks: 0,
            inspected_bytes: 0,
            written_bytes: catalog_bytes,
            verified_bytes: 0,
        };
        let job = receipt.job;
        let live = || self.gate.live(self.engine, job);
        stage.rewind()?;
        write_all(stage, super::MAGIC, live)?;
        let mut scratch = buffer(receipt.stored_len.min(options.request as u64) as usize)?;
        // Catalog validation ensures first uses are consecutive physical ordinals.
        // Use that entry's exact authority for the whole frame. Check all entries
        // again when writing the catalog and recovering every logical reference.
        let mut pending: Option<Missing> = None;
        let mut partial = None;
        let mut next = 0;
        let mut fetch = |span: Missing, dst: &mut _, buf: &mut [u8]| {
            let owner = self.catalog.entries[span.entry];
            let check = || self.gate.check(self.engine, job, owner);
            span.fetch(&mut self.src, dst, buf, check)
        };
        for link in &self.catalog.links {
            live()?;
            if link.block != next {
                continue;
            }
            next += 1;
            let part = self.catalog.parts[link.block];
            let check = || {
                self.gate
                    .check(self.engine, job, self.catalog.entries[link.entry])
            };
            check()?;
            let len = u64::from(part.stored);
            if part.start + len <= initial {
                report.inspected_bytes += len;
                stage.seek(SeekFrom::Start(part.start))?;
                if Digest::from(hash_saved(stage, &mut scratch, len, check)?.finalize())
                    == part.hash
                {
                    report.reused_bytes += len;
                    report.reused_blocks += 1;
                    continue;
                }
            }
            let saved = initial.saturating_sub(part.start);
            let inspect = options.allows(saved, part.stored);
            if !inspect
                && let Some(span) = &mut pending
                && span.entry == link.entry
                && span.end == part.start
            {
                span.end += len;
            } else {
                let assembly = if inspect {
                    Some(Assembly::begin(
                        stage,
                        &mut scratch,
                        link.block as u32,
                        part,
                        saved as u32,
                        check,
                    )?)
                } else {
                    None
                };
                let new = Missing {
                    entry: link.entry,
                    start: if assembly.is_some() {
                        initial
                    } else {
                        part.start
                    },
                    assembly,
                    end: part.start + len,
                };
                if let Some(span) = pending.replace(new) {
                    report.record(&mut partial, fetch(span, stage, &mut scratch)?)?;
                }
            }
        }
        if let Some(span) = pending {
            report.record(&mut partial, fetch(span, stage, &mut scratch)?)?;
        }
        self.entries()?;
        report.fetched_bytes = self.src.bytes - catalog_bytes;
        report.written_bytes += report.fetched_bytes;
        if next != self.catalog.parts.len()
            || report.written_bytes + report.reused_bytes != receipt.stored_len
        {
            return Err(Error::Integrity);
        }
        stage.seek(SeekFrom::Start(receipt.data_end(wire.index.len())?))?;
        write_all(stage, &wire.index, live)?;
        write_all(stage, &wire.footer, live)?;
        stage.flush()?;
        self.entries()?;
        Ok((report, partial))
    }
}

// Contiguous physical bytes with the same first authorized entry.
struct Missing {
    assembly: Option<Assembly>,
    entry: usize,
    start: u64,
    end: u64,
}

impl Missing {
    fn fetch(
        mut self,
        src: &mut (impl Read + Seek),
        stage: &mut (impl Write + Seek),
        scratch: &mut [u8],
        check: impl Fn() -> Result<()>,
    ) -> Result<Option<PartialFrame>> {
        copy_range(
            src,
            stage,
            self.start,
            self.end - self.start,
            scratch,
            &check,
            self.assembly.as_mut(),
        )?;
        let Some(assembly) = self.assembly else {
            return Ok(None);
        };
        let info = assembly.finish()?;
        if info.repaired {
            let len = u64::from(info.prefix_bytes);
            copy_range(src, stage, self.start - len, len, scratch, check, None)?;
        }
        Ok(Some(info))
    }
}

fn hash_saved(
    src: &mut impl Read,
    scratch: &mut [u8],
    len: u64,
    check: impl Fn() -> Result<()>,
) -> Result<Sha256> {
    let mut hash = Sha256::new();
    visit_bytes(src, scratch, len, check, |chunk| {
        hash.update(chunk);
        Ok(())
    })?;
    Ok(hash)
}

fn copy_range(
    src: &mut (impl Read + Seek),
    stage: &mut (impl Write + Seek),
    start: u64,
    len: u64,
    scratch: &mut [u8],
    check: impl Fn() -> Result<()>,
    mut partial: Option<&mut Assembly>,
) -> Result<()> {
    check()?;
    src.seek(SeekFrom::Start(start))?;
    stage.seek(SeekFrom::Start(start))?;
    visit_bytes(src, scratch, len, &check, |chunk| {
        if let Some(state) = &mut partial {
            state.accept(chunk)
        }
        write_all(stage, chunk, &check)
    })
}

// Keep every authorized short read before requesting more. An error on the
// next read must not lose complete frames inside a coalesced request.
fn visit_bytes(
    src: &mut impl Read,
    scratch: &mut [u8],
    mut remaining: u64,
    check: impl Fn() -> Result<()>,
    mut consume: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    while remaining > 0 {
        check()?;
        let n = remaining.min(scratch.len() as u64) as usize;
        let window = &mut scratch[..n];
        match src.read(window) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Ok(k) => {
                let bytes = window.get(..k).ok_or(Error::Invalid("read count"))?;
                check()?;
                consume(bytes)?;
                remaining -= k as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    check()
}
