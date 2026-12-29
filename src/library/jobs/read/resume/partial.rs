//! An incomplete frame never carries an independent guarantee. Combine the
//! untrusted local prefix with the incoming suffix, then check the full digest.
use super::{JobDownload, hash_saved};
use crate::{Digest, Error, Result};
use sha2::{Digest as _, Sha256};
use std::io::{Read, Seek, SeekFrom};

/// Bounded source reads. Partial-frame reuse is disabled by default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JobDownloadOptions {
    pub(super) request: usize,
    minimum: usize,
    maximum: usize,
}

impl JobDownloadOptions {
    pub const fn new(max_request: usize) -> Self {
        Self {
            request: max_request,
            minimum: 0,
            maximum: 0,
        }
    }

    /// Consider the incomplete frame at the end of staging only if the saved
    /// prefix meets the minimum and the full stored frame fits the maximum.
    /// Zero for either byte count disables this option.
    pub const fn with_partial_frame(
        mut self,
        min_prefix_bytes: usize,
        max_frame_bytes: usize,
    ) -> Self {
        self.minimum = min_prefix_bytes;
        self.maximum = max_frame_bytes;
        self
    }

    pub(super) fn allows(&self, saved: u64, stored: u32) -> bool {
        self.minimum != 0
            && saved >= self.minimum as u64
            && saved < u64::from(stored)
            && stored as usize <= self.maximum
    }
}

/// Additional inspection of a single incomplete frame. A repaired prefix cost
/// one or more extra reads and saved no bytes in the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartialFrame {
    pub block: u32,
    pub prefix_bytes: u32,
    pub stored_bytes: u32,
    pub repaired: bool,
}

pub(super) struct Assembly {
    info: PartialFrame,
    hash: Sha256,
    remaining: usize,
    expected: Digest,
}

impl Assembly {
    pub(super) fn begin(
        src: &mut (impl Read + Seek),
        scratch: &mut [u8],
        block: u32,
        part: crate::library::manifest::Part,
        saved: u32,
        check: impl Fn() -> Result<()>,
    ) -> Result<Self> {
        src.seek(SeekFrom::Start(part.start))?;
        let hash = hash_saved(src, scratch, saved.into(), check)?;
        Ok(Self {
            info: PartialFrame {
                block,
                prefix_bytes: saved,
                stored_bytes: part.stored,
                repaired: false,
            },
            hash,
            remaining: (part.stored - saved) as usize,
            expected: part.hash,
        })
    }

    pub(super) fn accept(&mut self, chunk: &[u8]) {
        // The first response can also contain later frames.
        let n = chunk.len().min(self.remaining);
        if n > 0 {
            self.hash.update(&chunk[..n]);
            self.remaining -= n;
        }
    }
    pub(super) fn finish(mut self) -> Result<PartialFrame> {
        if self.remaining != 0 {
            return Err(Error::Integrity);
        }
        self.info.repaired = Digest::from(self.hash.finalize()) != self.expected;
        Ok(self.info)
    }
}

impl JobDownload {
    pub(super) fn record(
        &mut self,
        inspected: &mut Option<PartialFrame>,
        partial: Option<PartialFrame>,
    ) -> Result<()> {
        if let Some(info) = partial {
            if inspected.replace(info).is_some() {
                return Err(Error::Integrity);
            }
            self.inspected_bytes += u64::from(info.prefix_bytes);
            if !info.repaired {
                self.reused_bytes += u64::from(info.prefix_bytes);
            }
        }
        Ok(())
    }
}
