use custom_compression::{CodecId, Engine, Error, Identity, Options, library::*};
use std::cell::Cell;

const REV: Revision = Revision {
    scope: Scope(5),
    item: 42,
    version: 38,
};
const ORIGINAL: &[u8] = b"1111222233334444";

#[derive(Default)]
struct Meter {
    data: MemoryStore,
    gets: Cell<(usize, usize)>,
}
impl Store for Meter {
    fn get(&self, key: Key, cap: usize) -> custom_compression::Result<Vec<u8>> {
        let (index, block) = self.gets.get();
        self.gets.set(match key {
            Key::Manifest(_) => (index + 1, block),
            Key::Block(..) => (index, block + 1),
            _ => panic!("unexpected fetch {key:?}"),
        });
        self.data.get(key, cap)
    }
    fn create(&mut self, key: Key, bytes: &[u8]) -> custom_compression::Result<bool> {
        self.data.create(key, bytes)
    }
}

fn fixture() -> (Library<Meter>, Pin) {
    let mut lib = Library::new(Engine::default(), Meter::default());
    let saved = lib
        .retain(
            REV,
            ORIGINAL,
            Retention {
                boundary: Boundary::Fixed(4),
                encoding: Options::require(CodecId::STORE),
                expected: Some(Identity::of(ORIGINAL)),
            },
            &|rev, action| rev == REV && action == Access::Retain,
        )
        .unwrap();
    (lib, saved.pin)
}

#[test]
fn only_the_first_range_pays_for_opening_the_immutable_manifest() {
    let (lib, pin) = fixture();
    let permit = Cell::new((1, 3));
    let exact = |rev, action| {
        rev == REV
            && action
                == Access::Range {
                    start: permit.get().0,
                    end: permit.get().1,
                }
    };
    let mut ranges = lib
        .reader(pin, &exact)
        .into_range_reader(Session::default(), 1024);
    assert_eq!(ranges.stats(), ReadStats::default());
    assert_eq!(ranges.table_capacity_bytes(), 0);
    let first = ranges.read_range(1..3).unwrap();
    assert_eq!(first.bytes, b"11");
    assert_eq!(first.stats.metadata_bytes, 92 + 4 * 40);
    assert_eq!(first.stats.decoded_bytes, 4);
    assert_eq!(first.stats.chunks, 1);
    let capacity = ranges.table_capacity_bytes();
    assert!((4 * 48..=1024).contains(&capacity));
    permit.set((7, 10));
    let second = ranges.read_range(7..10).unwrap();
    assert_eq!(second.bytes, b"233");
    assert_eq!(second.stats.metadata_bytes, 0);
    assert_eq!(second.stats.chunks, 2);
    assert_eq!(ranges.table_capacity_bytes(), capacity);
    let mut total = first.stats;
    total.accumulate(second.stats);
    assert_eq!(ranges.stats(), total);
    assert_eq!(ranges.into_session().bytes(), 0);
    assert_eq!(lib.into_store().gets.get(), (1, 3));
}

#[test]
fn denial_does_no_io_and_a_denied_repeat_evicts_every_fragment_and_table() {
    let (lib, pin) = fixture();
    let allowed = Cell::new(false);
    let calls = Cell::new(0usize);
    let cutoff = Cell::new(usize::MAX);
    let auth = |rev, action| {
        assert_eq!(rev, REV);
        assert_eq!(action, Access::Range { start: 1, end: 3 });
        calls.set(calls.get() + 1);
        allowed.get() && calls.get() < cutoff.get()
    };
    let mut reads = lib
        .reader(pin, &auth)
        .into_range_reader(Session::new(8, 4), 1024);
    assert!(matches!(reads.read_range(1..3), Err(Error::Denied)));
    assert_eq!(reads.stats(), ReadStats::default());
    allowed.set(true);
    let initial = reads.read_range(1..3).unwrap();
    calls.set(0);
    let hit = reads.read_range(1..3).unwrap();
    assert_eq!(hit.stats.backing_bytes(), 0);
    assert_eq!(hit.stats.reused_bytes, 2);
    assert_eq!(hit.bytes, initial.bytes);
    let before = reads.stats();
    // Revoke at the final check on an exact, previously verified cache hit.
    assert!(calls.get() >= 2);
    cutoff.set(calls.get());
    calls.set(0);
    assert!(matches!(reads.read_range(1..3), Err(Error::Denied)));
    assert_eq!(reads.table_capacity_bytes(), 0);
    assert_eq!(reads.stats(), before);
    cutoff.set(usize::MAX);
    assert_eq!(reads.read_range(1..3).unwrap().stats, initial.stats);
    allowed.set(false);
    assert!(matches!(reads.read_range(1..3), Err(Error::Denied)));
    assert_eq!(reads.into_session().entries(), 0);
    assert_eq!(lib.into_store().gets.get(), (2, 2));
}

#[test]
fn session_remembers_only_approved_fragments_and_never_crosses_a_pin() {
    let (lib, pin) = fixture();
    let only = |rev, op| {
        rev == REV
            && matches!(
                op,
                Access::Range { start: 1, end: 3 } | Access::Range { start: 2, end: 4 }
            )
    };
    let mut reads = lib
        .reader(pin, &only)
        .into_range_reader(Session::new(16, 8), 512);
    reads.read_range(1..3).unwrap();
    let next = reads.read_range(2..4).unwrap();
    assert_eq!(next.bytes, b"11");
    assert_eq!(
        (
            next.stats.reused_bytes,
            next.stats.decoded_bytes,
            next.stats.chunks
        ),
        (1, 4, 1)
    );
    let session = reads.into_session();
    assert_eq!(session.bytes(), 3);
    let mut false_pin = pin;
    false_pin.original.digest[0] ^= 1;
    let mut other = lib.reader(false_pin, &only).into_range_reader(session, 512);
    assert!(matches!(other.read_range(1..3), Err(Error::Integrity)));
    assert_eq!(other.table_capacity_bytes(), 0);
    assert_eq!(other.into_session().bytes(), 0);
    // Repeated metadata is still charged on the one-shot path, even on a hit.
    let mut prior = Session::new(16, 8);
    let once = lib.reader(pin, &only);
    once.read_range_in(1..3, &mut prior).unwrap();
    let again = once.read_range_in(1..3, &mut prior).unwrap();
    assert_eq!(again.stats.reused_bytes, 2);
    assert_eq!(again.stats.backing_bytes(), 92 + 4 * 40);
}

#[test]
fn read_caps_apply_after_open_and_cancellation_invalidates_reuse() {
    use custom_compression::{Control, Limits};
    let (lib, pin) = fixture();
    let control = Control::default();
    let engine = Engine::new(Limits {
        max_range_bytes: 4,
        max_read_work: 4,
        ..Default::default()
    })
    .with_control(control.clone());
    let lib = Library::new(engine, lib.into_store());
    let only = |rev, op| rev == REV && matches!(op, Access::Range { .. });
    let read = |limit| {
        lib.reader(pin, &only)
            .into_range_reader(Session::new(12, 3), limit)
    };
    let mut open = read(1024);
    assert!(open.read_range(16..16).unwrap().bytes.is_empty());
    let size = open.table_capacity_bytes();
    let mut small = read(size - 1);
    assert!(matches!(
        small.read_range(1..2),
        Err(Error::Limit("manifest tables"))
    ));
    assert_eq!(small.table_capacity_bytes(), 0);
    let mut exact = read(size);
    let first = exact.read_range(1..2).unwrap();
    assert_eq!(exact.table_capacity_bytes(), size);
    assert!(matches!(
        exact.read_range(3..5),
        Err(Error::Limit("read work"))
    ));
    assert_eq!(exact.table_capacity_bytes(), 0);
    assert_eq!(exact.read_range(1..2).unwrap().stats, first.stats);
    assert!(matches!(
        exact.read_range(0..5),
        Err(Error::Limit("range bytes"))
    ));
    exact.read_range(1..2).unwrap();
    assert!(matches!(
        exact.read_range(16..17),
        Err(Error::Invalid("range"))
    ));
    exact.read_range(1..2).unwrap();
    control.cancel();
    assert!(matches!(exact.read_range(1..2), Err(Error::Cancelled)));
    assert_eq!(exact.table_capacity_bytes(), 0);
    assert_eq!(exact.into_session().bytes(), 0);
}

#[test]
fn lost_blocks_and_mid_read_withdrawal_clear_metadata_and_do_not_poison_retry() {
    use std::rc::Rc;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Fault {
        None,
        Withdraw,
        NoManifest,
        DamagedManifest,
        NoBlock,
        DamagedBlock,
    }
    struct Backend(Meter, Rc<Cell<Fault>>, Rc<Cell<bool>>);
    impl Store for Backend {
        fn get(&self, key: Key, cap: usize) -> custom_compression::Result<Vec<u8>> {
            let mut bytes = self.0.get(key, cap)?;
            match (key, self.1.get()) {
                (Key::Block(..), Fault::Withdraw) => self.2.set(false),
                (Key::Manifest(..), Fault::NoManifest) | (Key::Block(..), Fault::NoBlock) => {
                    return Err(Error::Missing);
                }
                (Key::Manifest(..), Fault::DamagedManifest)
                | (Key::Block(..), Fault::DamagedBlock) => bytes[0] ^= 1,
                _ => {}
            }
            Ok(bytes)
        }
        fn create(&mut self, _: Key, _: &[u8]) -> custom_compression::Result<bool> {
            panic!("reader must not write")
        }
    }
    let (initial, pin) = fixture();
    let fault = Rc::new(Cell::new(Fault::None));
    let active = Rc::new(Cell::new(true));
    let lib = Library::new(
        Engine::default(),
        Backend(initial.into_store(), Rc::clone(&fault), Rc::clone(&active)),
    );
    let range = |rev, op| rev == REV && matches!(op, Access::Range { .. }) && active.get();
    let make = || {
        lib.reader(pin, &range)
            .into_range_reader(Session::new(16, 4), 512)
    };
    let mut reader = make();
    fault.set(Fault::NoManifest);
    assert!(matches!(reader.read_range(1..2), Err(Error::Missing)));
    fault.set(Fault::DamagedManifest);
    assert!(matches!(reader.read_range(1..2), Err(Error::Integrity)));
    assert_eq!(reader.table_capacity_bytes(), 0);
    fault.set(Fault::None);
    let initial = reader.read_range(1..2).unwrap();
    // An already verified immutable index is independent of a later backing outage.
    fault.set(Fault::NoManifest);
    assert_eq!(reader.read_range(4..5).unwrap().bytes, b"2");
    assert!(matches!(make().read_range(4..5), Err(Error::Missing)));
    for issue in [Fault::NoBlock, Fault::DamagedBlock, Fault::Withdraw] {
        let before = reader.stats();
        fault.set(issue);
        let err = reader.read_range(11..13).unwrap_err();
        assert!(matches!(
            (issue, err),
            (Fault::NoBlock, Error::Missing)
                | (Fault::DamagedBlock, Error::Integrity)
                | (Fault::Withdraw, Error::Denied)
        ));
        assert_eq!(reader.table_capacity_bytes(), 0);
        assert_eq!(reader.stats(), before);
        active.set(true);
        fault.set(Fault::None);
        assert_eq!(reader.read_range(1..2).unwrap().stats, initial.stats);
    }
}

#[test]
fn overlapping_requests_match_fresh_checks_under_eviction_and_permission_changes() {
    let (lib, pin) = fixture();
    let request = Cell::new((0, 0));
    let allowed = Cell::new(true);
    let grant = |rev, action| {
        assert_eq!(rev, REV);
        assert_eq!(
            action,
            Access::Range {
                start: request.get().0,
                end: request.get().1
            }
        );
        allowed.get()
    };
    let once = lib.reader(pin, &grant);
    for (size, entries) in [(0, 0), (1, 1), (5, 2), (32, 128)] {
        let mut history = Session::new(size, entries);
        let mut stream = lib
            .reader(pin, &grant)
            .into_range_reader(Session::new(size, entries), 1024);
        let mut first = true;
        let mut expected = ReadStats::default();
        for i in 0..512u64 {
            let a = (i * 29 + i / 7) % 17;
            let b = a + (i * 11 + i / 3) % (17 - a);
            request.set((a, b));
            allowed.set(i % 31 != 9);
            let saved = stream.read_range(a..b);
            let raw = once.read_range_in(a..b, &mut history);
            if !allowed.get() {
                assert!(matches!(saved, Err(Error::Denied)));
                assert!(matches!(raw, Err(Error::Denied)));
                first = true;
                continue;
            }
            let saved = saved.unwrap();
            let mut raw = raw.unwrap();
            assert_eq!(saved.bytes, &ORIGINAL[a as usize..b as usize]);
            assert_eq!(saved.bytes, raw.bytes);
            if !first {
                raw.stats.metadata_bytes = 0;
            }
            assert_eq!(saved.stats, raw.stats);
            expected.accumulate(raw.stats);
            first = false;
        }
        assert_eq!(stream.stats(), expected);
        let active = stream.into_session();
        assert_eq!(
            (active.bytes(), active.entries()),
            (history.bytes(), history.entries())
        );
    }
}

#[cfg(feature = "zstd")]
#[test]
fn budget_includes_each_sorted_dictionary_entry_but_never_retains_a_decoder() {
    let mut engine = Engine::default();
    let a = b"assembly number torque direction".repeat(6);
    let b = b"inspection status approved serial".repeat(10);
    let x = engine.add_dictionary(&a).unwrap();
    let y = engine.add_dictionary(&b).unwrap();
    let data = [a[..128].to_vec(), b[..128].to_vec(), a[..128].to_vec()].concat();
    let mut intake = Library::new(engine, MemoryStore::default());
    let all = |_, _| true;
    let saved = intake
        .retain_with(
            REV,
            &data[..],
            Retention {
                boundary: Boundary::Fixed(128),
                ..Default::default()
            },
            &all,
            |chunk| {
                Ok(
                    Options::require(CodecId::ZSTD).with_dictionary(if chunk.index == 1 {
                        y
                    } else {
                        x
                    }),
                )
            },
        )
        .unwrap();
    let view = intake
        .prepare_view(
            saved.pin,
            ViewSpec::new(ViewKind::PAGE, Fidelity::Preview, b"excerpt", b"v1"),
            Identity::of(&data[..4]),
            &[Piece::Source(0..4)],
            &all,
        )
        .unwrap();
    let library = Library::new(Engine::default(), intake.into_store());
    let make = |cap| {
        library
            .reader(saved.pin, &all)
            .into_range_reader(Session::default(), cap)
    };
    let mut open = make(1024);
    let boundaries = open.read_range(126..258).unwrap();
    assert_eq!(boundaries.bytes, &data[126..258]);
    assert_eq!(boundaries.stats.metadata_bytes, 92 + 40 * 3 + 36 * 2);
    assert_eq!(
        boundaries.stats.dependency_bytes,
        (a.len() + b.len()) as u64
    );
    let tables = open.table_capacity_bytes();
    assert!(tables >= 3 * 48 + 2 * 36);
    assert!(matches!(
        make(tables - 1).read_range(0..1),
        Err(Error::Limit("manifest tables"))
    ));
    assert_eq!(make(tables).read_range(0..1).unwrap().bytes, &data[..1]);
    let second = open.read_range(128..144).unwrap();
    assert_eq!(second.stats.metadata_bytes, 0);
    assert_eq!(second.stats.dependency_bytes, b.len() as u64);
    let page = library
        .reader(saved.pin, &all)
        .into_view_file(view.pin, Session::default(), 16)
        .unwrap();
    assert!(page.table_capacity_bytes() > tables);
}

#[test]
fn zero_tables_fit_only_an_empty_original_and_the_grant_still_applies() {
    let mut lib = Library::new(Engine::default(), Meter::default());
    let saved = lib
        .retain(REV, &b""[..], Retention::default(), &|_, _| true)
        .unwrap();
    let allowed = Cell::new(true);
    let check = |rev, a| rev == REV && a == Access::Range { start: 0, end: 0 } && allowed.get();
    let mut open = lib
        .reader(saved.pin, &check)
        .into_range_reader(Session::default(), 0);
    assert_eq!(open.read_range(0..0).unwrap().stats.backing_bytes(), 92);
    assert_eq!(open.read_range(0..0).unwrap().stats.backing_bytes(), 0);
    assert_eq!(open.table_capacity_bytes(), 0);
    allowed.set(false);
    assert!(matches!(open.read_range(0..0), Err(Error::Denied)));
    assert_eq!(lib.into_store().gets.get(), (1, 0));
}

#[test]
fn switching_to_another_pin_discards_old_fragments_even_before_the_first_read() {
    let (lib, pin) = fixture();
    let only = |rev, op| rev == REV && matches!(op, Access::Range { start: 2, end: 4 });
    let mut history = Session::new(8, 2);
    lib.reader(pin, &only)
        .read_range_in(2..4, &mut history)
        .unwrap();
    let same = lib
        .reader(pin, &only)
        .into_range_reader(history, 512)
        .into_session();
    assert_eq!(same.bytes(), 2);
    let mut changed = pin;
    changed.revision.version += 1;
    let next = lib.reader(changed, &only).into_range_reader(same, 512);
    assert_eq!(next.into_session().bytes(), 0);
    assert_eq!(lib.into_store().gets.get(), (1, 1));
}

#[test]
fn authorize_then_authenticate_the_pin_before_trusting_its_claimed_length() {
    let (lib, mut pin) = fixture();
    pin.original.len = 0;
    let permitted = Cell::new(false);
    let grant =
        |r, action| r == REV && action == Access::Range { start: 0, end: 1 } && permitted.get();
    let one = lib.reader(pin, &grant);
    let mut reused = lib
        .reader(pin, &grant)
        .into_range_reader(Session::default(), 1024);
    assert!(matches!(one.read_range(0..1), Err(Error::Denied)));
    assert!(matches!(reused.read_range(0..1), Err(Error::Denied)));
    permitted.set(true);
    assert!(matches!(one.read_range(0..1), Err(Error::Integrity)));
    assert!(matches!(reused.read_range(0..1), Err(Error::Integrity)));
    assert_eq!(reused.table_capacity_bytes(), 0);
    assert_eq!(lib.into_store().gets.get(), (2, 0));
}

#[path = "range_reader/output.rs"]
mod output;
