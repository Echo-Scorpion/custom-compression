//! Offline work. Only the exact outputs approved for a job enter its pack.
//! The host supplies a trusted clock, generation, authority and protected root.
mod catalog;
mod export;
mod layout;
mod plan;
pub use plan::JobItem;
mod read;
use super::{Access, Authorize, Revision, Scope, Selection, ViewSpec};
use crate::{CodecId, Digest, Engine, Error, Identity, Result};
pub use read::{JobCacheStats, JobDownload, JobDownloadOptions, JobFile, JobReader, PartialFrame};

/// Times are UTC seconds since the Unix epoch. The host advances the generation
/// when a job, its approvals or its accessible revision set changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Job {
    pub scope: Scope,
    pub id: u128,
    pub issued: u64,
    pub expires: u64,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Current {
    pub now: u64,
    pub generation: u64,
}

impl Job {
    /// Verify the half-open lease against the host's current status. Check the
    /// job identity and entry permissions separately.
    pub fn is_current(self, state: Current) -> bool {
        self.generation == state.generation && (self.issued..self.expires).contains(&state.now)
    }
}

/// A live decision for the exact job. Return None for a withdrawn or unknown job.
/// Export also checks ordinary read rights as it visits the source.
#[derive(Clone, Copy)]
pub struct JobGate<'a> {
    pub current: &'a dyn Fn(Job) -> Option<Current>,
    pub authorize: &'a Authorize<'a>,
}

impl JobGate<'_> {
    fn live(&self, engine: &Engine, job: Job) -> Result<()> {
        engine.checkpoint()?;
        let Some(current) = (self.current)(job) else {
            return Err(Error::Denied);
        };
        if !job.is_current(current) {
            return Err(Error::Denied);
        }
        engine.checkpoint()
    }
    fn check(&self, engine: &Engine, job: Job, entry: JobEntry) -> Result<()> {
        self.live(engine, job)?;
        if entry.revision.scope != job.scope
            || !(self.authorize)(entry.revision, entry.right(job.id))
        {
            return Err(Error::Denied);
        }
        self.live(engine, job)
    }
}

impl Selection {
    pub(super) fn entry(self) -> JobEntry {
        JobEntry {
            revision: self.source().revision,
            output: self.output(),
            view: self.view().map(|view| JobView {
                recipe: view.recipe,
                spec: view.spec,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobView {
    pub recipe: Digest,
    pub spec: ViewSpec,
}

/// An original or a specific view. An exported view does not need or expose a
/// source manifest, original identity or independent recovery dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobEntry {
    pub revision: Revision,
    pub output: Identity,
    pub view: Option<JobView>,
}
impl JobEntry {
    fn key(self) -> (Revision, Option<Digest>) {
        (self.revision, self.view.map(|v| v.recipe))
    }
    fn right(self, job: u128) -> Access {
        match self.view {
            None => Access::OfflineOriginal { job },
            Some(view) => Access::OfflineView {
                job,
                recipe: view.recipe,
            },
        }
    }
    pub(super) fn online(self) -> Access {
        self.view
            .map_or(Access::Original, |view| Access::View(view.recipe))
    }
}

/// Keep the root outside the pack in authenticated storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobReceipt {
    pub job: Job,
    pub root: Digest,
    pub entries: u32,
    pub blocks: u32,
    pub references: u32,
    pub logical_bytes: u64,
    pub stored_len: u64,
}

fn portable(codec: CodecId) -> bool {
    matches!(codec, CodecId::STORE | CodecId::ZSTD | CodecId::LZ4)
}
