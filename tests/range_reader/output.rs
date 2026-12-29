use super::*;
use std::borrow::Cow;

#[test]
fn borrow_only_the_authorized_portion_from_one_already_visible_fragment() {
    let (lib, pin) = fixture();
    let span = Cell::new((4, 8));
    let calls = Cell::new(0usize);
    let allow = |rev, action| {
        assert_eq!(rev, REV);
        assert_eq!(
            action,
            Access::Range {
                start: span.get().0,
                end: span.get().1
            }
        );
        calls.set(calls.get() + 1);
        true
    };
    let mut reader = lib
        .reader(pin, &allow)
        .into_range_reader(Session::new(8, 4), 512);
    let cold = reader.read_range_cow(4..8).unwrap();
    assert!(matches!(cold.bytes, Cow::Owned(_)));
    assert_eq!(cold.bytes.as_ref(), b"2222");
    assert_eq!(
        cold.stats,
        ReadStats {
            metadata_bytes: 252,
            output_bytes: 4,
            decoded_bytes: 4,
            stored_bytes: 64,
            chunks: 1,
            ..Default::default()
        }
    );
    calls.set(0);
    let same = reader.read_range_cow(4..8).unwrap();
    assert!(matches!(same.bytes, Cow::Borrowed(_)));
    assert_eq!(same.bytes.as_ref(), b"2222");
    let ptr = same.bytes.as_ptr();
    assert_eq!(
        same.stats,
        ReadStats {
            output_bytes: 4,
            reused_bytes: 4,
            ..Default::default()
        }
    );
    assert!(calls.get() >= 2);
    span.set((5, 7));
    calls.set(0);
    let inside = reader.read_range_cow(5..7).unwrap();
    assert!(matches!(inside.bytes, Cow::Borrowed(_)));
    assert_eq!(inside.bytes.as_ptr(), ptr.wrapping_add(1));
    assert_eq!(inside.bytes.as_ref(), b"22");
    assert_eq!(
        inside.stats,
        ReadStats {
            output_bytes: 2,
            reused_bytes: 2,
            ..Default::default()
        }
    );
    assert!(calls.get() >= 2);
    let totals = reader.stats();
    assert_eq!((totals.output_bytes, totals.reused_bytes), (10, 6));
    assert_eq!(reader.into_session().bytes(), 4);
    assert_eq!(lib.into_store().gets.get(), (1, 1));
}

#[test]
fn caller_space_gets_only_the_approved_prefix_even_with_missing_bytes_in_the_middle() {
    let (lib, pin) = fixture();
    let any = |rev, action| rev == REV && matches!(action, Access::Range { .. });
    let mut reader = lib
        .reader(pin, &any)
        .into_range_reader(Session::new(16, 8), 512);
    let mut dest = [0xcc; 16];
    let address = dest.as_ptr();
    let first = reader.read_range_into(2..5, &mut dest).unwrap();
    assert_eq!(first.bytes.as_ptr(), address);
    assert_eq!(first.bytes, b"112");
    assert_eq!(
        first.stats,
        ReadStats {
            metadata_bytes: 252,
            stored_bytes: 128,
            decoded_bytes: 8,
            chunks: 2,
            output_bytes: 3,
            ..Default::default()
        }
    );
    reader.read_range(7..9).unwrap();
    let full = reader.read_range_into(3..8, &mut dest).unwrap();
    assert_eq!(full.bytes, b"12222");
    assert_eq!(
        full.stats,
        ReadStats {
            output_bytes: 5,
            reused_bytes: 3,
            stored_bytes: 64,
            decoded_bytes: 4,
            chunks: 1,
            ..Default::default()
        }
    );
    assert_eq!(full.bytes.as_ptr(), address);
    let hit = reader.read_range_cow(4..8).unwrap();
    assert!(matches!(hit.bytes, Cow::Owned(_)));
    assert_eq!(hit.bytes.as_ref(), b"2222");
    assert_eq!(hit.stats.reused_bytes, 4);
    assert_eq!(hit.stats.backing_bytes(), 0);
    // The caller's output outlives this operation and even the handle.
    assert_eq!(reader.into_session().bytes(), 7);
    assert_eq!(full.bytes, &ORIGINAL[3..8]);
    assert_eq!(dest[5..], [0xcc; 11]);
    assert_eq!(lib.into_store().gets.get(), (1, 5));
}

#[test]
fn late_denial_clears_partial_output_and_revokes_a_borrow_before_release() {
    for borrow in [false, true] {
        let (lib, pin) = fixture();
        let checks = Cell::new(0usize);
        let stop = Cell::new(usize::MAX);
        let grant = |rev, action| {
            assert_eq!(rev, REV);
            assert_eq!(action, Access::Range { start: 0, end: 4 });
            checks.set(checks.get() + 1);
            checks.get() < stop.get()
        };
        let mut handle = lib
            .reader(pin, &grant)
            .into_range_reader(Session::new(8, 4), 1024);
        let mut area = [91; 6];
        let initial = handle.read_range_into(0..4, &mut area).unwrap();
        assert_eq!(initial.bytes, b"1111");
        checks.set(0);
        if borrow {
            assert!(matches!(
                handle.read_range_cow(0..4).unwrap().bytes,
                Cow::Borrowed(_)
            ));
        } else {
            assert_eq!(
                handle.read_range_into(0..4, &mut area).unwrap().bytes,
                b"1111"
            );
        }
        let old = handle.stats();
        stop.set(checks.get());
        assert!(stop.get() >= 2);
        checks.set(0);
        area.fill(91);
        if borrow {
            assert!(matches!(handle.read_range_cow(0..4), Err(Error::Denied)));
        } else {
            assert!(matches!(
                handle.read_range_into(0..4, &mut area),
                Err(Error::Denied)
            ));
            assert_eq!(area, [0, 0, 0, 0, 91, 91]);
        }
        assert_eq!(handle.stats(), old);
        assert_eq!(handle.table_capacity_bytes(), 0);
        assert_eq!(handle.into_session().bytes(), 0);
        assert_eq!(lib.into_store().gets.get(), (1, 1));
    }
}

#[test]
fn damaged_second_block_wipes_the_written_prefix_and_next_call_starts_cold() {
    struct Damaged(Meter, Cell<usize>);
    impl Store for Damaged {
        fn get(&self, key: Key, cap: usize) -> custom_compression::Result<Vec<u8>> {
            let mut data = self.0.get(key, cap)?;
            if matches!(key, Key::Block(..)) {
                self.1.set(self.1.get() + 1);
                if self.1.get() == 2 {
                    data[56] ^= 1;
                }
            }
            Ok(data)
        }
        fn create(&mut self, _: Key, _: &[u8]) -> custom_compression::Result<bool> {
            panic!("read path")
        }
    }
    let (saved, pin) = fixture();
    let lib = Library::new(Engine::default(), Damaged(saved.into_store(), Cell::new(0)));
    let grant = |r, op| r == REV && op == Access::Range { start: 2, end: 7 };
    let mut reader = lib
        .reader(pin, &grant)
        .into_range_reader(Session::new(16, 4), 512);
    let mut dest = [0x77; 8];
    assert!(matches!(
        reader.read_range_into(2..7, &mut dest),
        Err(Error::Integrity)
    ));
    assert_eq!(dest, [0, 0, 0x77, 0x77, 0x77, 0x77, 0x77, 0x77]);
    assert_eq!(reader.table_capacity_bytes(), 0);
    assert_eq!(reader.stats(), ReadStats::default());
    let retry = reader.read_range_into(2..7, &mut dest).unwrap();
    assert_eq!(retry.bytes, &ORIGINAL[2..7]);
    assert_eq!(retry.stats.chunks, 2);
    assert_eq!(retry.stats.reused_bytes, 0);
    assert_eq!(retry.stats.metadata_bytes, 252);
    assert_eq!(lib.into_store().0.gets.get(), (2, 4));
}

#[test]
fn requests_with_eviction_empty_intervals_and_missing_fragments_match_their_grants() {
    let (lib, pin) = fixture();
    let op = Cell::new(Access::Range { start: 0, end: 4 });
    let check = |r, a| r == REV && a == op.get();
    let mut cache = lib
        .reader(pin, &check)
        .into_range_reader(Session::new(3, 1), 512);
    let first = cache.read_range(0..4).unwrap();
    assert_eq!(first.stats.decoded_bytes, 4);
    op.set(Access::Range { start: 1, end: 4 });
    let tail = cache.read_range_cow(1..4).unwrap();
    assert!(matches!(tail.bytes, Cow::Borrowed(_)));
    assert_eq!(tail.bytes.as_ref(), b"111");
    op.set(Access::Range { start: 0, end: 2 });
    let evicted = cache.read_range_cow(0..2).unwrap();
    assert!(matches!(evicted.bytes, Cow::Owned(_)));
    // Inserting the gap evicts the last suffix, but requires one decode.
    assert_eq!(
        (
            evicted.stats.decoded_bytes,
            evicted.stats.chunks,
            evicted.stats.reused_bytes
        ),
        (4, 1, 0)
    );
    op.set(Access::Range { start: 16, end: 16 });
    let empty = cache.read_range_cow(16..16).unwrap();
    assert!(matches!(empty.bytes, Cow::Borrowed([])));
    assert_eq!(empty.stats, ReadStats::default());
    assert!(
        cache
            .read_range_into(16..16, &mut [])
            .unwrap()
            .bytes
            .is_empty()
    );
    assert!(matches!(cache.read_range_cow(0..0), Err(Error::Denied)));
    assert_eq!(cache.table_capacity_bytes(), 0);
    assert_eq!(cache.into_session().entries(), 0);
    assert_eq!(lib.into_store().gets.get(), (1, 2));
}

#[test]
fn failures_clear_both_caches_without_publishing_partial_work() {
    use custom_compression::{Control, Limits};
    let (saved, pin) = fixture();
    let control = Control::default();
    let limits = Limits {
        max_range_bytes: 4,
        max_read_work: 4,
        ..Default::default()
    };
    let lib = Library::new(
        Engine::new(limits).with_control(control.clone()),
        saved.into_store(),
    );
    let enabled = Cell::new(false);
    let grant = |r, a| r == REV && matches!(a, Access::Range { .. }) && enabled.get();
    let mut reads = lib
        .reader(pin, &grant)
        .into_range_reader(Session::new(16, 4), 512);
    let mut buffer = [9; 8];
    assert!(matches!(
        reads.read_range_into(0..4, &mut []),
        Err(Error::Denied)
    ));
    assert!(matches!(reads.read_range_cow(0..4), Err(Error::Denied)));
    enabled.set(true);
    let first = reads.read_range_cow(0..4).unwrap();
    let stats = first.stats;
    assert!(matches!(
        reads.read_range_into(0..4, &mut buffer[..3]),
        Err(Error::Limit("destination"))
    ));
    assert_eq!(buffer, [9; 8]);
    assert_eq!(reads.table_capacity_bytes(), 0);
    assert_eq!(reads.stats(), stats);
    let retry = reads.read_range_into(0..4, &mut buffer).unwrap();
    assert_eq!(retry.stats, stats);
    assert!(matches!(
        reads.read_range_cow(0..5),
        Err(Error::Limit("range bytes"))
    ));
    assert_eq!(reads.table_capacity_bytes(), 0);
    buffer.fill(9);
    assert!(matches!(
        reads.read_range_into(2..6, &mut buffer),
        Err(Error::Limit("read work"))
    ));
    assert_eq!(buffer, [0, 0, 9, 9, 9, 9, 9, 9]);
    let ok = reads.read_range_into(0..4, &mut buffer).unwrap();
    assert_eq!(ok.stats, stats);
    control.cancel();
    assert!(matches!(reads.read_range_cow(0..4), Err(Error::Cancelled)));
    assert_eq!(reads.table_capacity_bytes(), 0);
    assert_eq!(reads.into_session().bytes(), 0);
    assert_eq!(lib.into_store().gets.get(), (4, 4));
}

#[test]
fn passed_session_can_supply_a_borrow_only_after_verifying_the_new_readers_pin() {
    let (lib, pin) = fixture();
    let approve = |r, a| r == REV && a == Access::Range { start: 1, end: 4 };
    let mut history = Session::new(16, 4);
    lib.reader(pin, &approve)
        .read_range_in(1..4, &mut history)
        .unwrap();
    let mut again = lib.reader(pin, &approve).into_range_reader(history, 512);
    let known = again.read_range_cow(1..4).unwrap();
    assert!(matches!(known.bytes, Cow::Borrowed(_)));
    assert_eq!(known.stats.metadata_bytes, 252);
    assert_eq!(known.stats.reused_bytes, 3);
    let mut stale = pin;
    stale.manifest[0] ^= 1;
    let mut other = lib
        .reader(stale, &approve)
        .into_range_reader(again.into_session(), 512);
    assert!(matches!(other.read_range_cow(1..4), Err(Error::Integrity)));
    assert_eq!(other.table_capacity_bytes(), 0);
    assert_eq!(other.into_session().bytes(), 0);
    assert_eq!(lib.into_store().gets.get(), (3, 1));
}

#[test]
fn every_interval_matches_existing_reads_when_outputs_change_between_requests() {
    let (lib, pin) = fixture();
    let needed = Cell::new((0, 0));
    let allow = Cell::new(true);
    let grant = |r, a| {
        r == REV
            && a == Access::Range {
                start: needed.get().0,
                end: needed.get().1,
            }
            && allow.get()
    };
    for (size, entries) in [(0, 0), (2, 1), (7, 3), (64, 32)] {
        let make = || {
            lib.reader(pin, &grant)
                .into_range_reader(Session::new(size, entries), 512)
        };
        let (mut old, mut flex, mut reuse) = (make(), make(), make());
        let mut dest = [12u8; 20];
        let mut iteration = 0usize;
        for repetitions in 0..2 {
            for left in 0..=16 {
                for right in left..=16 {
                    let (a, b) = if repetitions == 0 {
                        (left, right)
                    } else {
                        (16 - right, 16 - left)
                    };
                    needed.set((a, b));
                    let range = a..b;
                    iteration += 1;
                    allow.set(!iteration.is_multiple_of(19));
                    let saved = old.read_range(range.clone());
                    let optional = flex.read_range_cow(range.clone());
                    dest.fill(12);
                    let buffer = reuse.read_range_into(range, &mut dest);
                    if allow.get() {
                        let expected = &ORIGINAL[a as usize..b as usize];
                        let PartialRead { bytes, stats } = saved.unwrap();
                        let other = optional.unwrap();
                        let assigned = buffer.unwrap();
                        assert_eq!(bytes, expected);
                        assert_eq!(other.bytes.as_ref(), expected);
                        assert_eq!(assigned.bytes, expected);
                        assert_eq!(stats, other.stats);
                        assert_eq!(stats, assigned.stats);
                        assert!(dest[bytes.len()..].iter().all(|&x| x == 12));
                    } else {
                        assert!(matches!(saved, Err(Error::Denied)));
                        assert!(matches!(optional, Err(Error::Denied)));
                        assert!(matches!(buffer, Err(Error::Denied)));
                        assert_eq!(dest, [12; 20]);
                    }
                    for other in [&flex, &reuse] {
                        assert_eq!(old.stats(), other.stats());
                        assert_eq!(old.table_capacity_bytes(), other.table_capacity_bytes());
                    }
                }
            }
        }
        let entries = |s: Session| (s.entries(), s.bytes());
        let actual = entries(old.into_session());
        assert_eq!(actual, entries(flex.into_session()));
        assert_eq!(actual, entries(reuse.into_session()));
    }
}
