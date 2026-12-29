use custom_compression::library::*;
use custom_compression::{CodecId, Engine, Options};

const S: Scope = Scope(9);
const FIRST: Revision = Revision {
    scope: S,
    item: 21,
    version: 1,
};
const LATER: Revision = Revision {
    version: 2,
    ..FIRST
};
fn allow(_: Revision, _: Access) -> bool {
    true
}
fn admin(scope: Scope, _: Maintenance) -> bool {
    scope == S
}
fn fixed() -> Retention<'static> {
    Retention {
        boundary: Boundary::Fixed(4),
        encoding: Options::require(CodecId::STORE),
        expected: None,
    }
}
fn create<T: Store>(storage: T) -> (Library<T>, Pin, Pin) {
    let mut lib = Library::new(Engine::default(), storage);
    let first = lib
        .retain(FIRST, &b"abcdold!1234"[..], fixed(), &allow)
        .unwrap()
        .pin;
    let later = lib
        .retain(LATER, &b"abcdnew!1234"[..], fixed(), &allow)
        .unwrap()
        .pin;
    (lib, first, later)
}

#[test]
fn review_then_retire_one_manifest_and_only_its_unique_data() {
    let (mut lib, first, later) = create(MemoryStore::default());
    let catalog = [
        (Selection::Original(first), Disposition::Retire),
        (Selection::Original(later), Disposition::Hold),
    ];
    let plan = RetentionPlan::new(S, &catalog);
    let review = lib.review_retention(plan, &admin).unwrap();
    assert_eq!(review.held, 1);
    assert_eq!(review.objects, 6);
    assert_eq!(review.removals.len(), 2);
    assert_eq!(review.removals[0].key, Key::Manifest(FIRST));
    assert_eq!(review.removed_bytes, 212 + 64);
    assert_eq!(review.retained_bytes, 212 + 3 * 64);
    assert_eq!(
        lib.reader(first, &allow).restore().unwrap().as_ref(),
        b"abcdold!1234"
    );
    assert_eq!(
        lib.apply_retention(plan, review.fingerprint, &admin)
            .unwrap(),
        review
    );
    assert!(lib.reader(first, &allow).restore().is_err());
    assert_eq!(
        lib.reader(later, &allow).restore().unwrap().as_ref(),
        b"abcdnew!1234"
    );
}

use custom_compression::{Error, Identity};

fn preview<S: Store>(lib: &mut Library<S>, pin: Pin) -> ViewPin {
    let spec = ViewSpec::new(ViewKind::PAGE, Fidelity::Preview, b"first", b"encoder");
    lib.prepare_view(
        pin,
        spec,
        Identity::of(b"viewabcd"),
        &[Piece::Literal(b"view"), Piece::Source(0..4)],
        &allow,
    )
    .unwrap()
    .pin
}

#[test]
fn a_listed_view_keeps_its_source_and_shared_literal_reachable() {
    let (mut lib, first, later) = create(MemoryStore::default());
    let a = preview(&mut lib, first);
    let b = preview(&mut lib, later);
    let mut catalog = [
        (Selection::Original(first), Disposition::Retire),
        (Selection::Original(later), Disposition::Keep),
        (Selection::View(a), Disposition::Hold),
        (Selection::View(b), Disposition::Keep),
    ];
    assert!(matches!(
        lib.review_retention(RetentionPlan::new(S, &catalog), &admin),
        Err(Error::Conflict)
    ));
    catalog[2].1 = Disposition::Retire;
    let plan = RetentionPlan::new(S, &catalog);
    let review = lib.review_retention(plan, &admin).unwrap();
    assert_eq!(review.removals.len(), 3);
    assert_eq!(review.removals[0].key, Key::Recipe(S, a.recipe));
    assert_eq!(review.removals[1].key, Key::Manifest(FIRST));
    assert_eq!(review.removals[2].reason, RemovalReason::UnusedDependency);
    lib.apply_retention(plan, review.fingerprint, &admin)
        .unwrap();
    assert_eq!(
        lib.reader(later, &allow).view(b).unwrap().as_ref(),
        b"viewabcd"
    );
    assert!(lib.reader(first, &allow).view(a).is_err());
    let catalog = [
        (Selection::Original(later), Disposition::Hold),
        (Selection::View(b), Disposition::Retire),
    ];
    let plan = RetentionPlan::new(S, &catalog);
    let review = lib.review_retention(plan, &admin).unwrap();
    assert_eq!(review.removals.len(), 2);
    lib.apply_retention(plan, review.fingerprint, &admin)
        .unwrap();
    assert!(lib.reader(later, &allow).view(b).is_err());
    assert!(lib.reader(later, &allow).restore().is_ok());
}

#[cfg(feature = "file-store")]
#[test]
fn retiring_from_disk_reopens_and_leaves_other_scopes_and_unrelated_files_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let note = root.join("owner-notes");
    std::fs::write(&note, b"keep this").unwrap();
    let (mut lib, first, later) = create(FileStore::open(root).unwrap());
    let other = lib
        .retain(
            Revision {
                scope: Scope(199),
                ..FIRST
            },
            &b"abcdold!1234"[..],
            fixed(),
            &allow,
        )
        .unwrap()
        .pin;
    let catalog = [
        (Selection::Original(first), Disposition::Retire),
        (Selection::Original(later), Disposition::Keep),
    ];
    let plan = RetentionPlan::new(S, &catalog);
    let review = lib.review_retention(plan, &admin).unwrap();
    assert_eq!(review.objects, 6);
    let unknown = root.join(format!("{:032x}.unexpected", S.0));
    std::fs::write(&unknown, b"do not touch").unwrap();
    assert!(
        lib.apply_retention(plan, review.fingerprint, &admin)
            .is_err()
    );
    assert_eq!(std::fs::read(&unknown).unwrap(), b"do not touch");
    assert!(lib.reader(first, &allow).restore().is_ok());
    std::fs::remove_file(unknown).unwrap();
    lib.apply_retention(plan, review.fingerprint, &admin)
        .unwrap();
    drop(lib);
    let lib = Library::new(Engine::default(), FileStore::open(root).unwrap());
    assert_eq!(
        lib.retention_roots(S, MaintenanceLimits::default(), &admin)
            .unwrap(),
        vec![Key::Manifest(LATER)]
    );
    assert!(matches!(
        lib.reader(first, &allow).restore(),
        Err(Error::Missing)
    ));
    assert_eq!(
        lib.reader(later, &allow).restore().unwrap().as_ref(),
        b"abcdnew!1234"
    );
    assert_eq!(
        lib.reader(other, &allow).restore().unwrap().as_ref(),
        b"abcdold!1234"
    );
    assert_eq!(std::fs::read(note).unwrap(), b"keep this");
}

#[derive(Default)]
struct Interrupted(MemoryStore, bool);
impl Store for Interrupted {
    fn get(&self, k: Key, cap: usize) -> custom_compression::Result<Vec<u8>> {
        self.0.get(k, cap)
    }
    fn create(&mut self, k: Key, b: &[u8]) -> custom_compression::Result<bool> {
        self.0.create(k, b)
    }
}
impl ManagedStore for Interrupted {
    fn scan(
        &self,
        s: Scope,
        f: &mut dyn FnMut(Key, u64) -> custom_compression::Result<()>,
    ) -> custom_compression::Result<()> {
        self.0.scan(s, f)
    }
    fn remove_matching(&mut self, k: Key, id: Identity) -> custom_compression::Result<()> {
        self.0.remove_matching(k, id)?;
        if !self.1 {
            self.1 = true;
            return Err(std::io::Error::other("power loss after removal").into());
        }
        Ok(())
    }
}

#[test]
fn an_interrupted_removal_never_damages_a_surviving_root() {
    let (mut lib, first, later) = create(Interrupted::default());
    let catalog = [
        (Selection::Original(first), Disposition::Retire),
        (Selection::Original(later), Disposition::Keep),
    ];
    let plan = RetentionPlan::new(S, &catalog);
    let before = lib.review_retention(plan, &admin).unwrap();
    assert!(matches!(
        lib.apply_retention(plan, before.fingerprint, &admin),
        Err(Error::Io(_))
    ));
    let mut lib = Library::new(Engine::default(), lib.into_store());
    let keys = lib
        .retention_roots(S, MaintenanceLimits::default(), &admin)
        .unwrap();
    assert_eq!(keys, vec![Key::Manifest(LATER)]);
    assert!(
        lib.apply_retention(plan, before.fingerprint, &admin)
            .is_err()
    );
    let mut next = RetentionPlan::new(S, &catalog[1..]);
    let inspected = lib.review_retention(next, &admin).unwrap();
    assert!(inspected.removals.is_empty());
    assert_eq!(inspected.orphan_bytes, 64);
    next.reclaim_orphans = true;
    let collect = lib.review_retention(next, &admin).unwrap();
    assert_eq!(collect.removals.len(), 1);
    assert_eq!(collect.removals[0].reason, RemovalReason::Orphan);
    assert!(
        lib.apply_retention(next, inspected.fingerprint, &admin)
            .is_err()
    );
    lib.apply_retention(next, collect.fingerprint, &admin)
        .unwrap();
    assert_eq!(
        lib.reader(later, &allow).restore().unwrap().as_ref(),
        b"abcdnew!1234"
    );
    assert_eq!(lib.review_retention(next, &admin).unwrap().orphan_bytes, 0);
}

#[test]
fn unknown_roots_stale_policy_and_permit_denial_do_not_remove_anything() {
    let (mut lib, first, later) = create(MemoryStore::default());
    let catalog = [
        (Selection::Original(first), Disposition::Retire),
        (Selection::Original(later), Disposition::Keep),
    ];
    let plan = RetentionPlan::new(S, &catalog);
    let report = lib.review_retention(plan, &admin).unwrap();
    let mut reversed = catalog;
    reversed.reverse();
    assert_eq!(
        lib.review_retention(RetentionPlan::new(S, &reversed), &admin)
            .unwrap(),
        report
    );
    let mut hold = catalog;
    hold[1].1 = Disposition::Hold;
    assert!(matches!(
        lib.apply_retention(RetentionPlan::new(S, &hold), report.fingerprint, &admin),
        Err(Error::Conflict)
    ));
    let deny_data = |s, a| {
        s == S
            && !matches!(
                a,
                Maintenance::Remove {
                    key: Key::Block(..),
                    ..
                }
            )
    };
    assert!(matches!(
        lib.apply_retention(plan, report.fingerprint, &deny_data),
        Err(Error::Denied)
    ));
    assert!(lib.review_retention(plan, &|_, _| false).is_err());
    assert!(
        lib.retention_roots(S, Default::default(), &|_, _| false)
            .is_err()
    );
    for invalid in [
        RetentionPlan::new(S, &catalog[..1]),
        RetentionPlan::new(Scope(75), &catalog),
    ] {
        assert!(lib.review_retention(invalid, &|_, _| true).is_err());
    }
    assert!(
        lib.review_retention(
            RetentionPlan::new(S, &[catalog[0], catalog[0], catalog[1]]),
            &admin
        )
        .is_err()
    );
    let mut forged = first;
    forged.original.digest[0] ^= 1;
    let altered = [
        (Selection::Original(forged), Disposition::Retire),
        catalog[1],
    ];
    assert!(
        lib.review_retention(RetentionPlan::new(S, &altered), &admin)
            .is_err()
    );
    let mut wrong = fixed();
    wrong.expected = Some(Identity::of(b"xxxx"));
    assert!(
        lib.retain(
            Revision {
                version: 3,
                ..FIRST
            },
            &b"data"[..],
            wrong,
            &allow
        )
        .is_err()
    );
    assert!(matches!(
        lib.apply_retention(plan, report.fingerprint, &admin),
        Err(Error::Conflict)
    ));
    assert_eq!(lib.review_retention(plan, &admin).unwrap().orphan_bytes, 64);
    preview(&mut lib, later);
    assert!(lib.review_retention(plan, &admin).is_err());
    assert!(lib.reader(first, &allow).restore().is_ok());
    assert!(lib.reader(later, &allow).restore().is_ok());
}

#[test]
fn inventory_counts_physical_bytes_and_repeated_validation_are_bounded() {
    let (lib, first, later) = create(MemoryStore::default());
    let catalog = [
        (Selection::Original(first), Disposition::Retire),
        (Selection::Original(later), Disposition::Keep),
    ];
    let mut plan = RetentionPlan::new(S, &catalog);
    for small in [
        MaintenanceLimits {
            max_objects: 5,
            ..Default::default()
        },
        MaintenanceLimits {
            max_stored_bytes: 679,
            ..Default::default()
        },
        MaintenanceLimits {
            max_review_bytes: 1,
            ..Default::default()
        },
    ] {
        plan.limits = small;
        assert!(matches!(
            lib.review_retention(plan, &admin),
            Err(Error::Limit(_))
        ));
    }
    plan.limits = MaintenanceLimits {
        max_objects: 6,
        max_stored_bytes: 680,
        ..Default::default()
    };
    assert!(lib.review_retention(plan, &admin).is_ok());
}

#[cfg(feature = "zstd")]
#[test]
fn the_last_reference_controls_dictionary_cleanup_and_missing_storage_blocks_retirement() {
    let mut engine = Engine::default();
    let bytes = b"warehouse bin reference".repeat(80);
    let id = engine.add_dictionary(&bytes).unwrap();
    let mut lib = Library::new(engine.clone(), MemoryStore::default());
    let settings = Retention {
        encoding: Options::require(CodecId::ZSTD).with_dictionary(id),
        ..Default::default()
    };
    let first = lib
        .retain(FIRST, &b"bin 12"[..], settings, &allow)
        .unwrap()
        .pin;
    let later = lib
        .retain(LATER, &b"bin 13"[..], settings, &allow)
        .unwrap()
        .pin;
    let catalog = [
        (Selection::Original(first), Disposition::Retire),
        (Selection::Original(later), Disposition::Keep),
    ];
    let plan = RetentionPlan::new(S, &catalog);
    let r = lib.review_retention(plan, &admin).unwrap();
    let key = Key::Dictionary(S, id);
    assert!(!r.removals.iter().any(|m| m.key == key));
    lib.apply_retention(plan, r.fingerprint, &admin).unwrap();
    let lib = Library::new(Engine::default(), lib.into_store());
    assert_eq!(
        lib.reader(later, &allow).restore().unwrap().as_ref(),
        b"bin 13"
    );
    let all = [(Selection::Original(later), Disposition::Retire)];
    let retiring = RetentionPlan::new(S, &all);
    assert_eq!(
        lib.review_retention(retiring, &admin)
            .unwrap()
            .removals
            .last()
            .unwrap()
            .key,
        key
    );
    let mut store = lib.into_store();
    store.remove_matching(key, Identity::of(&bytes)).unwrap();
    let lib = Library::new(engine, store);
    // Current readers can still have the dictionary cached, fresh recovery cannot.
    assert!(lib.reader(later, &allow).restore().is_ok());
    assert!(matches!(
        lib.review_retention(retiring, &admin),
        Err(Error::Missing)
    ));
}

#[test]
fn unknown_corrupt_and_cross_scope_objects_fail_closed() {
    let (lib, first, later) = create(MemoryStore::default());
    let mut store = lib.into_store();
    store
        .create(Key::Block(S, [9; 32]), b"mismatched object")
        .unwrap();
    let lib = Library::new(Engine::default(), store);
    let catalog = [
        (Selection::Original(first), Disposition::Retire),
        (Selection::Original(later), Disposition::Keep),
    ];
    let mut plan = RetentionPlan::new(S, &catalog);
    plan.reclaim_orphans = true;
    assert!(matches!(
        lib.review_retention(plan, &admin),
        Err(Error::Integrity)
    ));
    let mut other = first;
    other.revision.scope = Scope(35);
    let wrong = [(Selection::Original(other), Disposition::Retire)];
    assert!(matches!(
        lib.review_retention(RetentionPlan::new(S, &wrong), &admin),
        Err(Error::Conflict)
    ));
    assert!(lib.reader(first, &allow).restore().is_ok());
}
