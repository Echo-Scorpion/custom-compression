//! Explicit, scoped retirement with a complete trusted catalog and a dry run.
//! Require exclusive access across inventory, review and each removal. Host
//! policy owns holds, tombstones, backups, rights and the administrative log.

mod inventory;
mod reachability;
use super::{Key, Library, ManagedStore, Scope, Selection};
use crate::{Digest, Error, Identity, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    Keep,
    /// Retain under an explicit host hold, also recorded in the review.
    Hold,
    /// The host has cleared this exact revision or view for retirement.
    Retire,
}

#[derive(Debug, Clone, Copy)]
pub struct MaintenanceLimits {
    pub max_objects: usize,
    pub max_stored_bytes: u64,
    /// Bound cumulative verification including repeated references.
    pub max_review_bytes: u64,
}
impl Default for MaintenanceLimits {
    fn default() -> Self {
        Self {
            max_objects: 262144,
            max_stored_bytes: 80 << 30,
            max_review_bytes: 512 << 30,
        }
    }
}

#[derive(Clone, Copy)]
pub struct RetentionPlan<'a> {
    pub scope: Scope,
    /// Exactly one disposition per existing manifest and recipe.
    pub catalog: &'a [(Selection, Disposition)],
    /// Include objects that already had no references. Disabled by default.
    pub reclaim_orphans: bool,
    pub limits: MaintenanceLimits,
}
impl<'a> RetentionPlan<'a> {
    pub fn new(scope: Scope, catalog: &'a [(Selection, Disposition)]) -> Self {
        Self {
            scope,
            catalog,
            reclaim_orphans: false,
            limits: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Maintenance {
    /// Privileged read of all objects, including decoding all roots.
    Inspect,
    /// May be requested more than once for the same key.
    Remove { review: Digest, key: Key },
}
pub type MaintenancePermit<'a> = dyn Fn(Scope, Maintenance) -> bool + 'a;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalReason {
    RetiredRoot,
    UnusedDependency,
    Orphan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Removal {
    pub key: Key,
    pub expected: Identity,
    pub reason: RemovalReason,
}

/// Bind the exact inventory, scope and decisions, independent of catalog order.
/// Protect this private report and the host decision that approves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionReview {
    pub scope: Scope,
    pub fingerprint: Digest,
    pub objects: usize,
    pub held: usize,
    /// Bytes unreferenced before this review, whether reclaimed or not.
    pub orphan_bytes: u64,
    pub retained_bytes: u64,
    pub removed_bytes: u64,
    pub removals: Vec<Removal>,
}

impl<S: ManagedStore> Library<S> {
    fn maintenance_check(
        &self,
        scope: Scope,
        action: Maintenance,
        permit: &MaintenancePermit<'_>,
    ) -> Result<()> {
        self.engine.checkpoint()?;
        if !permit(scope, action) {
            return Err(Error::Denied);
        }
        self.engine.checkpoint()
    }

    /// Dry run. Verify every dependency, including roots being retired.
    pub fn review_retention(
        &self,
        plan: RetentionPlan<'_>,
        permit: &MaintenancePermit<'_>,
    ) -> Result<RetentionReview> {
        let check = || self.maintenance_check(plan.scope, Maintenance::Inspect, permit);
        check()?;
        let mut inventory = inventory::Inventory::load(self, plan, &check)?;
        inventory.trace(self, plan, &check)?;
        let review = inventory.report(plan)?;
        check()?;
        Ok(review)
    }

    /// Rebuild the review and compare the independently approved fingerprint.
    /// Retired recipes precede their manifests, then unreachable data. A failed
    /// removal may have committed. Reconcile against a new inventory on retry.
    pub fn apply_retention(
        &mut self,
        plan: RetentionPlan<'_>,
        approved: Digest,
        permit: &MaintenancePermit<'_>,
    ) -> Result<RetentionReview> {
        let review = self.review_retention(plan, permit)?;
        if review.fingerprint != approved {
            return Err(Error::Conflict);
        }
        let check = |lib: &Self, item: &Removal| {
            lib.maintenance_check(plan.scope, Maintenance::Inspect, permit)?;
            lib.maintenance_check(
                plan.scope,
                Maintenance::Remove {
                    review: approved,
                    key: item.key,
                },
                permit,
            )
        };
        for item in &review.removals {
            check(self, item)?;
        }
        for item in &review.removals {
            check(self, item)?;
            self.store.remove_matching(item.key, item.expected)?;
        }
        self.maintenance_check(plan.scope, Maintenance::Inspect, permit)?;
        Ok(review)
    }
}
