use super::{
    Disposition, Maintenance, MaintenanceLimits, MaintenancePermit, Removal, RemovalReason,
    RetentionPlan, RetentionReview,
};
use crate::{
    Digest, Error, Identity, Result,
    library::{Key, Library, ManagedStore, Scope, Selection},
};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;

impl Selection {
    pub(super) fn object(self) -> Key {
        match self {
            Self::Original(pin) => Key::Manifest(pin.revision),
            Self::View(pin) => Key::Recipe(pin.source.revision.scope, pin.recipe),
        }
    }
}

type Listing = BTreeMap<Key, u64>;

impl<S: ManagedStore> Library<S> {
    fn listing(
        &self,
        scope: Scope,
        limits: MaintenanceLimits,
        check: &impl Fn() -> Result<()>,
    ) -> Result<Listing> {
        let mut listing = Listing::new();
        let mut total = 0u64;
        self.store.scan(scope, &mut |key, n| {
            check()?;
            if key.scope() != scope || listing.contains_key(&key) {
                return Err(Error::Conflict);
            }
            let bound = self.engine.limits();
            let cap = match key {
                Key::Block(..) => bound.max_encoded_block,
                Key::Dictionary(..) => bound.max_dictionary,
                Key::Manifest(_) | Key::Recipe(..) => bound.metadata_cap(),
            };
            if listing.len() >= limits.max_objects || n == 0 || n > cap as u64 {
                return Err(Error::Limit("inventory"));
            }
            total = total
                .checked_add(n)
                .filter(|&t| t <= limits.max_stored_bytes)
                .ok_or(Error::Limit("inventory size"))?;
            listing.insert(key, n);
            Ok(())
        })?;
        check()?;
        Ok(listing)
    }

    /// List existing metadata keys after interrupted work. Reconcile these with
    /// trusted pins. A key alone is insufficient to authorize a new review.
    pub fn retention_roots(
        &self,
        scope: Scope,
        limits: MaintenanceLimits,
        permit: &MaintenancePermit<'_>,
    ) -> Result<Vec<Key>> {
        let check = || self.maintenance_check(scope, Maintenance::Inspect, permit);
        check()?;
        let roots = self
            .listing(scope, limits, &check)?
            .into_keys()
            .filter(|key| matches!(key, Key::Manifest(_) | Key::Recipe(..)))
            .collect();
        check()?;
        Ok(roots)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Orphan,
    Released,
    Protected,
    Root(Disposition),
}
pub(super) struct Object {
    pub expected: Identity,
    pub role: Role,
}

pub(super) struct Inventory<'a> {
    pub objects: BTreeMap<Key, Object>,
    pub roots: BTreeMap<Key, &'a (Selection, Disposition)>,
    pub remaining: u64,
}

impl<'a> Inventory<'a> {
    pub fn load<S: ManagedStore>(
        lib: &Library<S>,
        plan: RetentionPlan<'a>,
        check: &impl Fn() -> Result<()>,
    ) -> Result<Self> {
        if plan.catalog.len() > plan.limits.max_objects {
            return Err(Error::Limit("catalog"));
        }
        let mut roots = BTreeMap::new();
        for item in plan.catalog {
            check()?;
            let key = item.0.object();
            if key.scope() != plan.scope || roots.insert(key, item).is_some() {
                return Err(Error::Conflict);
            }
        }
        let listing = lib.listing(plan.scope, plan.limits, check)?;
        if roots.keys().any(|key| !listing.contains_key(key)) {
            return Err(Error::Missing);
        }
        let mut objects = BTreeMap::new();
        for (key, len) in listing {
            check()?;
            let (digest, role) = match key {
                Key::Manifest(_) | Key::Recipe(..) => {
                    let &(selection, disposition) = *roots.get(&key).ok_or(Error::Conflict)?;
                    let digest = match selection {
                        Selection::Original(pin) => pin.manifest,
                        Selection::View(pin) => pin.recipe,
                    };
                    (digest, Role::Root(disposition))
                }
                Key::Block(_, id) | Key::Dictionary(_, id) => (id, Role::Orphan),
            };
            let expected = Identity { len, digest };
            let bytes = lib.store.get(key, len as usize)?;
            expected.verify(&bytes)?;
            if let Key::Block(..) = key {
                lib.engine.inspect(&bytes)?;
            }
            objects.insert(key, Object { expected, role });
        }
        Ok(Self {
            objects,
            roots,
            remaining: plan.limits.max_review_bytes,
        })
    }

    pub fn report(self, plan: RetentionPlan<'_>) -> Result<RetentionReview> {
        let mut hash = Sha256::new();
        hash.update(b"retention review v1");
        hash.update(plan.scope.0.to_le_bytes());
        hash.update([u8::from(plan.reclaim_orphans)]);
        let mut report = RetentionReview {
            scope: plan.scope,
            fingerprint: Digest::default(),
            objects: self.objects.len(),
            held: 0,
            orphan_bytes: 0,
            retained_bytes: 0,
            removed_bytes: 0,
            removals: Vec::new(),
        };
        for (key, Object { expected, role }) in self.objects {
            // Every key already has the review's scope. Bind type, item and
            // version for manifests, and content identity for every object.
            match key {
                Key::Block(..) => hash.update([0]),
                Key::Dictionary(..) => hash.update([1]),
                Key::Recipe(..) => hash.update([2]),
                Key::Manifest(r) => {
                    hash.update([3]);
                    hash.update(r.item.to_le_bytes());
                    hash.update(r.version.to_le_bytes());
                }
            }
            hash.update(expected.len.to_le_bytes());
            hash.update(expected.digest);
            let (tag, reason) = match role {
                Role::Orphan => {
                    report.orphan_bytes += expected.len;
                    (0, plan.reclaim_orphans.then_some(RemovalReason::Orphan))
                }
                Role::Released => (1, Some(RemovalReason::UnusedDependency)),
                Role::Protected => (2, None),
                Role::Root(Disposition::Retire) => (3, Some(RemovalReason::RetiredRoot)),
                Role::Root(Disposition::Hold) => {
                    report.held += 1;
                    (4, None)
                }
                Role::Root(Disposition::Keep) => (5, None),
            };
            hash.update([tag]);
            if let Some(reason) = reason {
                report
                    .removals
                    .try_reserve(1)
                    .map_err(|_| Error::Allocation)?;
                report.removals.push(Removal {
                    key,
                    expected,
                    reason,
                });
                report.removed_bytes += expected.len;
            } else {
                report.retained_bytes += expected.len;
            }
        }
        report.removals.sort_unstable_by_key(|item| {
            (
                match item.key {
                    Key::Recipe(..) => 0,
                    Key::Manifest(_) => 1,
                    Key::Block(..) => 2,
                    Key::Dictionary(..) => 3,
                },
                item.key,
            )
        });
        report.fingerprint = hash.finalize().into();
        Ok(report)
    }
}
