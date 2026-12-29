//! Immutable, independently recoverable revisions. Host code owns the backend and authority.
//! Recheck permission for each operation. Store the returned pins in a trusted application catalog.
#[cfg(feature = "file-store")]
mod files;
mod store;
#[cfg(feature = "file-store")]
pub use files::FileStore;
mod boundaries;
mod chunks;
mod compact;
pub use boundaries::{BoundaryCost, BoundaryPlan, BoundaryPlanner, WeightedRange};
pub use compact::{CompactBinding, CompactLayout, CompactLimits, CompactStore};
mod jobs;
mod maintenance;
mod manifest;
pub use chunks::Boundary;
pub use jobs::{
    Current, Job, JobCacheStats, JobDownload, JobDownloadOptions, JobEntry, JobFile, JobGate,
    JobItem, JobReader, JobReceipt, JobView, PartialFrame,
};
mod selection;
pub use maintenance::{
    Disposition, Maintenance, MaintenanceLimits, MaintenancePermit, Removal, RemovalReason,
    RetentionPlan, RetentionReview,
};
pub use selection::Selection;
mod plan;
mod range_reader;
mod read;
pub use range_reader::RangeReader;
mod recipe;
mod retain;
pub use plan::{ChunkPlan, RegionMap};
mod series;
pub use series::{RevisionSeries, SeriesOptions, SeriesStats};
mod session;
mod source;
pub use source::{SourceBinding, SourceLayout, SourceLimits, SourceStats, SourceStore};
pub mod transfer;
mod view;
mod view_file;
pub use session::Session;
pub use view_file::ViewFile;
mod delivery;
use crate::{Digest, Engine, Error, Identity, Result, wire::Input};
pub use delivery::ReadStats;
pub use read::{Reader, VerifiedOriginal};
pub use recipe::{Fidelity, Piece, ViewKind, ViewPin, ViewSpec};
pub use retain::{Chunk, Retained, Retention};
pub use store::{Key, ManagedStore, MemoryStore, Store};
pub use view::{Completion, LiteralPlan, PartialRead, Prepared, RangeOutput, Staged, VerifiedView};

/// A host-defined isolation boundary. IDs are data, never file paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scope(pub u128);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision {
    pub scope: Scope,
    pub item: u128,
    pub version: u64,
}
impl Revision {
    pub(crate) fn write(self, dst: &mut Vec<u8>) {
        dst.extend_from_slice(&self.scope.0.to_le_bytes());
        dst.extend_from_slice(&self.item.to_le_bytes());
        dst.extend_from_slice(&self.version.to_le_bytes());
    }
    pub(crate) fn parse(src: &mut Input<'_>) -> Result<Self> {
        Ok(Self {
            scope: Scope(src.u128()?),
            item: src.u128()?,
            version: src.u64()?,
        })
    }
}

/// Trusted binding supplied by the host on each read. It confers no rights.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pin {
    pub revision: Revision,
    pub original: Identity,
    pub manifest: Digest,
}

/// Check against the latest host policy. Deny unknown operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Access {
    Retain,
    Original,
    /// Privileged authorship of source-bound derivatives. Requires original access too.
    Prepare,
    /// One exact, independently approved recipe digest.
    View(Digest),
    /// Use an exact original in one named job pack.
    OfflineOriginal {
        job: u128,
    },
    /// Use only this approved view in one named job pack.
    OfflineView {
        job: u128,
        recipe: Digest,
    },
    Range {
        start: u64,
        end: u64,
    },
}
pub type Authorize<'a> = dyn Fn(Revision, Access) -> bool + 'a;

pub struct Library<S> {
    engine: Engine,
    store: S,
}
impl<S: Store> Library<S> {
    pub fn new(engine: Engine, store: S) -> Self {
        Self { engine, store }
    }
    pub fn into_store(self) -> S {
        self.store
    }
    pub fn reader<'a>(&'a self, pin: Pin, authorize: &'a Authorize<'a>) -> Reader<'a, S> {
        Reader {
            library: self,
            pin,
            authorize,
        }
    }
    fn check(&self, id: Revision, action: Access, authorize: &Authorize<'_>) -> Result<()> {
        self.engine.checkpoint()?;
        if !authorize(id, action) || (action == Access::Prepare && !authorize(id, Access::Original))
        {
            return Err(Error::Denied);
        }
        self.engine.checkpoint()
    }
}
