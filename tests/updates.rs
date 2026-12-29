use custom_compression::{CodecId, Engine, Error, Options, update::Base};
use std::borrow::Cow;

const SELECTION: [u8; 32] = [29; 32];
fn raw() -> Options {
    Options::require(CodecId::STORE)
}

#[test]
fn confirming_a_version_with_identical_bytes_borrows_the_checked_base() {
    let engine = Engine::default();
    let data = b"approved inventory as selected".repeat(300);
    let old = Base::capture(&engine, SELECTION, 190, &data).unwrap();
    let new = Base::capture(&engine, SELECTION, 191, &data).unwrap();
    let ack = old.version().stamp();
    let packet = old.patch(&engine, &new, ack, raw()).unwrap();
    assert_eq!(packet.len(), 44);
    let mut validated = false;
    let output = old
        .apply(&engine, &packet, new.version(), |got| {
            assert_eq!(got, data);
            validated = true;
            Ok(())
        })
        .unwrap();
    assert!(validated && matches!(output, Cow::Borrowed(_)));
    assert!(matches!(
        old.patch(&engine, &new, [0; 32], raw()),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        old.apply(&engine, &packet, new.version(), |_| Err(Error::Denied)),
        Err(Error::Denied)
    ));
}

#[test]
fn sparse_edits_are_small_exact_and_atomic_under_rejection() {
    let e = Engine::default();
    let data = (1..=8000u64).flat_map(u64::to_le_bytes).collect::<Vec<_>>();
    let old = Base::capture(&e, SELECTION, 10, &data).unwrap();
    let mut changed = data.clone();
    changed[2] = 9;
    changed[1120..1128].copy_from_slice(&(-0.0f64).to_le_bytes());
    changed[60421..60428].fill(0xee);
    let new = Base::capture(&e, SELECTION, 11, &changed).unwrap();
    let packet = old.patch(&e, &new, old.version().stamp(), raw()).unwrap();
    assert!(packet.len() < 90, "{} bytes", packet.len());
    let received = old.apply(&e, &packet, new.version(), |_| Ok(())).unwrap();
    assert_eq!(received.as_ref(), changed);
    assert!(matches!(received, Cow::Owned(_)));
    assert!(
        old.apply(&e, &packet, new.version(), |_| Err(Error::Denied))
            .is_err()
    );
    assert_eq!(
        old.version().content,
        custom_compression::Identity::of(&data)
    );
    let other = Base::capture(&e, [1; 32], 10, &data).unwrap();
    assert!(
        other
            .apply(&e, &packet, new.version(), |_| panic!())
            .is_err()
    );
    assert!(
        other
            .patch(&e, &new, other.version().stamp(), raw())
            .is_err()
    );
    assert!(new.apply(&e, &packet, new.version(), |_| panic!()).is_err());
    let wrong = Base::capture(&e, SELECTION, 10, b"another page").unwrap();
    assert!(
        wrong
            .apply(&e, &packet, new.version(), |_| panic!())
            .is_err()
    );
}

#[test]
fn changing_length_in_two_sections_keeps_intervening_data() {
    let e = Engine::default();
    let middle = (0..8192).map(|n| (n * 7) as u8).collect::<Vec<_>>();
    let a = [b"hello".as_slice(), &middle, b"world!"].concat();
    let b = [b"hello once more".as_slice(), &middle, b"go!"].concat();
    let old = Base::capture(&e, SELECTION, 5, &a)
        .unwrap()
        .with_sections([5, 8192, 6])
        .unwrap();
    let new = Base::capture(&e, SELECTION, 6, &b)
        .unwrap()
        .with_sections([15, 8192, 3])
        .unwrap();
    let packet = old.patch(&e, &new, old.version().stamp(), raw()).unwrap();
    assert!(packet.len() < 77);
    // The reader has no section metadata.
    let reader = Base::open(&e, &a, old.version()).unwrap();
    assert_eq!(
        reader
            .apply(&e, &packet, new.version(), |_| Ok(()))
            .unwrap()
            .as_ref(),
        b
    );
    assert!(Base::open(&e, &b, old.version()).is_err());
    for lengths in [
        [0, 8192, 11],
        [5, 8192, 5],
        [7, 8192, 5],
        [usize::MAX, 2, 26],
    ] {
        assert!(
            Base::open(&e, &a, old.version())
                .unwrap()
                .with_sections(lengths)
                .is_err()
        );
    }
}

#[test]
fn dense_and_sparse_compressed_updates_need_only_portable_codecs() {
    let engine = Engine::default();
    let raw_data = vec![0u8; 80_000];
    let old = Base::capture(&engine, SELECTION, 9, &raw_data).unwrap();
    for step in [1, 17, 701] {
        let mut changed = raw_data.clone();
        for b in changed.iter_mut().step_by(step) {
            *b = 127;
        }
        let new = Base::capture(&engine, SELECTION, 10, &changed).unwrap();
        let patch = |opt| old.patch(&engine, &new, old.version().stamp(), opt);
        let uncompressed = patch(raw()).unwrap();
        if step == 1 {
            assert_eq!(uncompressed.len(), 44 + changed.len())
        }
        let automatic = patch(Options::default()).unwrap();
        assert!(automatic.len() <= uncompressed.len());
        assert_eq!(
            old.apply(&engine, &automatic, new.version(), |_| Ok(()))
                .unwrap()
                .as_ref(),
            changed
        );
        for (id, enabled) in [
            (CodecId::ZSTD, cfg!(feature = "zstd")),
            (CodecId::LZ4, cfg!(feature = "lz4")),
        ] {
            if enabled {
                let encoded = patch(Options::require(id)).unwrap();
                assert!(encoded.len() < 1000);
                assert_eq!(
                    engine
                        .inspect(&encoded[40..encoded.len() - 4])
                        .unwrap()
                        .codec,
                    id
                );
                assert_eq!(
                    old.apply(&engine, &encoded, new.version(), |_| Ok(()))
                        .unwrap()
                        .as_ref(),
                    changed
                );
            } else {
                assert!(patch(Options::require(id)).is_err());
            }
        }
        assert!(patch(Options::default().with_dictionary([11; 32])).is_err());
        assert!(patch(Options::require(CodecId(0x8888))).is_err());
    }
}

#[test]
fn malformed_edits_never_reach_the_validator_even_after_repairing_the_crc() {
    let e = Engine::default();
    let data = vec![b'A'; 1000];
    let old = Base::capture(&e, SELECTION, 1, &data).unwrap();
    let mut changed = data.clone();
    changed[0] = b'B';
    let new = Base::capture(&e, SELECTION, 2, &changed).unwrap();
    let packet = old.patch(&e, &new, old.version().stamp(), raw()).unwrap();
    let rejects = |bytes: &[u8]| {
        assert!(
            old.apply(&e, bytes, new.version(), |_| panic!(
                "invalid edit accepted"
            ))
            .is_err()
        )
    };
    for i in 0..packet.len() {
        rejects(&packet[..i]);
        let mut bad = packet.clone();
        bad[i] ^= 1;
        rejects(&bad);
    }
    for ops in [
        &[0x80, 0, 1, 1, b'B'][..],
        &[0, 1, 0x81, 0, b'B'],
        &[0xff, 0xff, 0xff, 0xff, 0x10, 0, 0],
        &[0, 1, 1, b'B', 0, 0, 0],
        &[0, 1, 1, b'C'],
        &[0, 0, 0],
        &[0, 0, 1],
        &[0, 1, 0],
        &[0, 0xff, 0xff, 0xff, 0xff, 0x0f, 1, b'B'],
        &[0, 1, 0xff, 0xff, 0xff, 0xff, 0x0f],
    ] {
        let mut bad = packet[..40].to_vec();
        bad.extend_from_slice(ops);
        bad.extend_from_slice(&crc32fast::hash(&bad).to_le_bytes());
        rejects(&bad);
    }
}

#[test]
fn readers_budget_the_entire_edit_script_and_limit_both_body_encodings() {
    use custom_compression::Limits;
    let writer = Engine::default();
    let old = Base::capture(&writer, SELECTION, 1, b"aaaa").unwrap();
    let new = Base::capture(&writer, SELECTION, 2, b"baaa").unwrap();
    let packet = old
        .patch(&writer, &new, old.version().stamp(), raw())
        .unwrap();
    let mut padded = packet[..40].to_vec();
    padded[4] = 0;
    padded.extend_from_slice(&[0, 2, 2, b'b', b'a']);
    padded.extend_from_slice(&crc32fast::hash(&padded).to_le_bytes());
    let tight = Engine::new(Limits {
        max_block: 4,
        ..Limits::default()
    });
    assert!(matches!(
        old.apply(&tight, &padded, new.version(), |_| panic!(
            "overlong edit reached host"
        )),
        Err(Error::Limit(_))
    ));
    let none = Engine::new(Limits {
        max_chunks: 0,
        ..Limits::default()
    });
    for bytes in [&packet, &padded] {
        assert!(matches!(
            old.apply(&none, bytes, new.version(), |_| panic!()),
            Err(Error::Limit(_))
        ));
    }
    let unchanged = Base::capture(&writer, SELECTION, 2, b"aaaa").unwrap();
    let confirmation = old
        .patch(&none, &unchanged, old.version().stamp(), raw())
        .unwrap();
    assert!(matches!(
        old.apply(&none, &confirmation, unchanged.version(), |_| Ok(()))
            .unwrap(),
        Cow::Borrowed(_)
    ));
}

#[test]
fn insert_delete_empty_and_shifted_sections_rebuild_for_all_portable_methods() {
    let e = Engine::default();
    let mut cases = vec![
        (Vec::new(), Vec::new()),
        (vec![8; 16], Vec::new()),
        (Vec::new(), vec![8; 16]),
        (vec![1, 2, 3, 4], vec![1, 9, 3, 4]),
    ];
    let mut seed = 7931u32;
    let mut number = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 16) as usize
    };
    for _ in 0..1000 {
        let mut a = vec![];
        let mut b = vec![];
        for _ in 0..(number() % 7 + 1) {
            let n = 1 + number() % 240;
            let old = (0..n).map(|_| number() as u8).collect::<Vec<_>>();
            let mut next = old.clone();
            let start = number() % (n + 1);
            let end = start + number() % (n + 1 - start);
            let add = if number() % 3 == 0 {
                end - start
            } else {
                1 + number() % 240
            };
            next.splice(start..end, (0..add).map(|_| number() as u8));
            a.push(old);
            b.push(next);
        }
        let old = a.concat();
        let new = b.concat();
        let first = Base::capture(&e, SELECTION, 4, &old)
            .unwrap()
            .with_sections(a.iter().map(Vec::len))
            .unwrap();
        let next = Base::capture(&e, SELECTION, 8, &new)
            .unwrap()
            .with_sections(b.iter().map(Vec::len))
            .unwrap();
        let encoded = first
            .patch(&e, &next, first.version().stamp(), raw())
            .unwrap();
        let out = first
            .apply(&e, &encoded, next.version(), |_| Ok(()))
            .unwrap();
        assert_eq!(out.as_ref(), new);
        if cases.len() < 12 {
            cases.push((old, new));
        }
    }
    for (a, b) in &cases {
        let old = Base::capture(&e, SELECTION, 7, a).unwrap();
        let new = Base::capture(&e, SELECTION, 8, b).unwrap();
        for (id, enabled) in [
            (CodecId::STORE, true),
            (CodecId::ZSTD, cfg!(feature = "zstd")),
            (CodecId::LZ4, cfg!(feature = "lz4")),
        ] {
            let packet = old.patch(&e, &new, old.version().stamp(), Options::require(id));
            if enabled {
                let packet = packet.unwrap();
                let out = old.apply(&e, &packet, new.version(), |_| Ok(())).unwrap();
                assert_eq!(out.as_ref(), b);
            } else {
                assert!(packet.is_err());
            }
        }
    }
}

#[test]
fn cancellation_and_smaller_budgets_leave_the_original_usable() {
    use custom_compression::{Control, Limits};
    let e = Engine::default();
    let mut bytes = vec![0; 2048];
    bytes[1] = 11;
    let changed = vec![1; 2048];
    let old = Base::capture(&e, SELECTION, 1, &bytes).unwrap();
    let new = Base::capture(&e, SELECTION, 2, &changed).unwrap();
    let patch = |e: &Engine| old.patch(e, &new, old.version().stamp(), raw());
    let packet = patch(&e).unwrap();
    for limits in [
        Limits {
            max_block: 2047,
            ..Default::default()
        },
        Limits {
            max_encoded_block: packet.len() - 1,
            ..Default::default()
        },
        Limits {
            max_stored_bytes: packet.len() as u64 - 1,
            ..Default::default()
        },
        Limits {
            max_read_work: 2047,
            ..Default::default()
        },
        Limits {
            max_total_bytes: 2047,
            ..Default::default()
        },
        Limits {
            max_range_bytes: 2047,
            ..Default::default()
        },
        Limits {
            max_working_bytes: 2047,
            ..Default::default()
        },
        Limits {
            max_expansion: 0,
            ..Default::default()
        },
    ] {
        let tight = Engine::new(limits);
        assert!(matches!(patch(&tight), Err(Error::Limit(_))));
        assert!(matches!(
            old.apply(&tight, &packet, new.version(), |_| panic!()),
            Err(Error::Limit(_))
        ));
    }
    let light = Engine::new(Limits {
        max_expansion: 1,
        ..Default::default()
    });
    let same = Base::capture(&light, SELECTION, 2, &bytes).unwrap();
    let fallback = old
        .patch(&light, &same, old.version().stamp(), raw())
        .unwrap();
    assert_eq!(fallback.len(), bytes.len() + 44);
    assert_eq!(
        &*old
            .apply(&light, &fallback, same.version(), |_| Ok(()))
            .unwrap(),
        bytes
    );
    let control = Control::default();
    let cancelled = Engine::default().with_control(control.clone());
    assert!(matches!(
        old.apply(&cancelled, &packet, new.version(), |_| {
            control.cancel();
            Ok(())
        }),
        Err(Error::Cancelled)
    ));
    assert!(matches!(patch(&cancelled), Err(Error::Cancelled)));
    assert_eq!(
        &*old.apply(&e, &packet, new.version(), |_| Ok(())).unwrap(),
        changed
    );
}

#[test]
fn a_shift_followed_by_another_small_edit_skips_the_unchanged_middle() {
    let e = Engine::default();
    let middle = (0..12000u32)
        .flat_map(|value| (value.wrapping_mul(7919)).to_le_bytes())
        .collect::<Vec<_>>();
    let base = [b"hello ".as_slice(), &middle, b"world and goodbye"].concat();
    let old = Base::capture(&e, SELECTION, 1, &base).unwrap();
    for end in [b"end".as_slice(), b"end and goodbye"] {
        let updated = [b"welcome ".as_slice(), &middle, end].concat();
        let new = Base::capture(&e, SELECTION, 3, &updated).unwrap();
        let packet = old.patch(&e, &new, old.version().stamp(), raw()).unwrap();
        assert!(packet.len() < 90, "copied shifted middle: {}", packet.len());
        assert_eq!(
            old.apply(&e, &packet, new.version(), |_| Ok(()))
                .unwrap()
                .as_ref(),
            updated
        );
    }
}

#[test]
fn independent_edit_and_replacement_examples_restore_exact_bytes() {
    let engine = Engine::default();
    let original = [b'A'; 300];
    let mut edited = original;
    edited[257] = b'B';
    let base = Base::capture(&engine, [7; 32], 10, &original).unwrap();
    for (example, expected) in [
        (&include_bytes!("../vectors/update.ccu")[..], &edited[..]),
        (
            &include_bytes!("../vectors/replace.ccu")[..],
            &b"replaced"[..],
        ),
        #[cfg(feature = "lz4")]
        (
            &include_bytes!("../vectors/replace-lz4.ccu")[..],
            &b"replaced"[..],
        ),
        #[cfg(feature = "lz4")]
        (
            &include_bytes!("../vectors/update-lz4.ccu")[..],
            &edited[..],
        ),
    ] {
        let version = Base::capture(&engine, [7; 32], 11, expected)
            .unwrap()
            .version();
        assert_eq!(
            base.apply(&engine, example, version, |_| Ok(()))
                .unwrap()
                .as_ref(),
            expected
        );
    }
}

#[test]
fn confirmation_never_downgrades_to_an_unreadable_replacement() {
    let e = Engine::new(custom_compression::Limits {
        max_chunks: 0,
        max_expansion: 1,
        ..Default::default()
    });
    let old = Base::capture(&e, SELECTION, 10, &[7; 200]).unwrap();
    let new = Base::capture(&e, SELECTION, 11, &[7; 200]).unwrap();
    assert!(matches!(
        old.patch(&e, &new, old.version().stamp(), raw()),
        Err(Error::Limit(_))
    ));
}

#[test]
fn ordinary_updates_keep_distant_records_between_growing_fields() {
    let engine = Engine::default();
    let old = (1..=9400u64).flat_map(u64::to_le_bytes).collect::<Vec<_>>();
    let mut new = old.clone();
    for i in (0..5).rev() {
        let at = 520 + 15152 * i;
        new.splice(at..at, std::iter::repeat_n(0xee, 88 + 17 * i));
    }
    for (a, b, overhead) in [(&old, &new, new.len() - old.len()), (&new, &old, 0)] {
        let base = Base::capture(&engine, SELECTION, 3, a).unwrap();
        let target = Base::capture(&engine, SELECTION, 4, b).unwrap();
        let packet = base
            .patch(&engine, &target, base.version().stamp(), raw())
            .unwrap();
        let rebuilt = base
            .apply(&engine, &packet, target.version(), |_| Ok(()))
            .unwrap();
        assert_eq!(rebuilt.as_ref(), b);
        assert!(packet.len() <= 100 + overhead, "{} bytes", packet.len());
    }
}

#[test]
fn an_early_fixed_width_edit_does_not_hide_a_later_insert_and_delete() {
    let engine = Engine::default();
    let old = (1..=9300u64).flat_map(u64::to_le_bytes).collect::<Vec<_>>();
    let mut new = old.clone();
    new[12] ^= 1;
    new.drain(67256..67384);
    new.splice(1333..1333, std::iter::repeat_n(0xab, 128));
    assert_eq!(old.len(), new.len());
    let first = Base::capture(&engine, SELECTION, 3, &old).unwrap();
    let target = Base::capture(&engine, SELECTION, 4, &new).unwrap();
    let packet = first
        .patch(&engine, &target, first.version().stamp(), raw())
        .unwrap();
    assert_eq!(
        first
            .apply(&engine, &packet, target.version(), |_| Ok(()))
            .unwrap()
            .as_ref(),
        new
    );
    assert!(packet.len() < 212, "{} bytes", packet.len());
}

#[test]
fn optional_resynchronization_can_share_a_hard_probe_budget_or_be_disabled() {
    use custom_compression::update::Search;
    let engine = Engine::default();
    let old = (0..=7800u64).flat_map(u64::to_le_bytes).collect::<Vec<_>>();
    let mut new = old.clone();
    for at in [60_000, 32_000, 1000] {
        new.splice(at..at, std::iter::repeat_n(0xcc, 475));
    }
    let a = Base::capture(&engine, SELECTION, 3, &old).unwrap();
    let b = Base::capture(&engine, SELECTION, 4, &new).unwrap();
    let len = |window, probes| {
        let packet = a
            .patch_with_search(
                &engine,
                &b,
                a.version().stamp(),
                raw(),
                Search { window, probes },
            )
            .unwrap();
        assert_eq!(
            a.apply(&engine, &packet, b.version(), |_| Ok(()))
                .unwrap()
                .as_ref(),
            new
        );
        packet.len()
    };
    let local = len(0, 0);
    assert!(local > 57_000);
    assert_eq!(len(2048, 0), local);
    assert_eq!(len(0, u32::MAX), local);
    assert_eq!(len(256, u32::MAX), local);
    assert_eq!(len(2048, 4), local);
    // 128 source samples plus 476 target checks. Reusing the last
    // displacement on the next insertion still needs one more probe.
    let one = len(2048, 604);
    assert!(one > 27_000 && one < 32_000, "{one}");
    assert!(len(2048, 605) < 1600);
    assert!(len(2048, 860) < 1600);
    assert!(len(u16::MAX, u32::MAX) < 1600);
}

#[test]
fn shifted_runs_still_require_authority_identity_and_available_scratch() {
    use custom_compression::{Control, Limits, update::Search};
    let e = Engine::default();
    let old = (0..6000u64).flat_map(u64::to_le_bytes).collect::<Vec<_>>();
    let mut new = old.clone();
    for at in [43000, 15300, 5200] {
        new.splice(at..at + 40, std::iter::repeat_n(0xee, 475));
    }
    let a = Base::capture(&e, SELECTION, 3, &old).unwrap();
    let b = Base::capture(&e, SELECTION, 4, &new).unwrap();
    let send = |eng: &Engine, s| a.patch_with_search(eng, &b, a.version().stamp(), raw(), s);
    let short = send(&e, Search::default()).unwrap();
    let long = send(&e, Search::LOCAL).unwrap();
    assert!(short.len() < 2000 && long.len() > 35000);
    let limits = |room| {
        Engine::new(Limits {
            max_working_bytes: new.len() + room,
            ..Default::default()
        })
    };
    assert_eq!(send(&limits(511), Search::default()).unwrap(), long);
    assert_eq!(send(&limits(512), Search::default()).unwrap(), short);
    let replacement = send(
        &Engine::new(Limits {
            max_chunks: 1,
            ..Default::default()
        }),
        Search::default(),
    )
    .unwrap();
    assert_eq!(replacement.len(), 44 + new.len());
    let cancel = Control::default();
    let paused = e.clone().with_control(cancel.clone());
    assert!(matches!(
        a.apply(&paused, &short, b.version(), |_| {
            cancel.cancel();
            Ok(())
        }),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        send(&paused, Search::default()),
        Err(Error::Cancelled)
    ));
    let mut other = b.version();
    other.content.digest[0] ^= 1;
    for packet in [&long, &short, &replacement] {
        assert!(a.apply(&e, packet, other, |_| panic!()).is_err());
        assert!(matches!(
            a.apply(&e, packet, b.version(), |_| Err(Error::Denied)),
            Err(Error::Denied)
        ));
        assert_eq!(
            a.apply(&e, packet, b.version(), |_| Ok(()))
                .unwrap()
                .as_ref(),
            new
        );
    }
}

#[test]
fn repeated_padding_in_fixed_slots_is_not_a_good_new_alignment() {
    use custom_compression::update::Search;
    let engine = Engine::default();
    let mut target = vec![0; 500 * 151];
    for (i, row) in target.chunks_exact_mut(151).enumerate() {
        row[..8].copy_from_slice(&(i as u64).to_le_bytes());
        for (j, b) in row[75..].iter_mut().enumerate() {
            *b = (17 * i + j * 19 + i / 2) as u8;
        }
    }
    let mut prior = target.clone();
    prior[4] = 55;
    for row in [13, 110, 207, 304, 401] {
        let start = row * 151 + 8;
        prior[start..start + 55].fill(0xcc);
    }
    let a = Base::capture(&engine, SELECTION, 3, &prior).unwrap();
    let b = Base::capture(&engine, SELECTION, 4, &target).unwrap();
    let size = |s| {
        let frame = a
            .patch_with_search(&engine, &b, a.version().stamp(), raw(), s)
            .unwrap();
        assert_eq!(
            a.apply(&engine, &frame, b.version(), |_| Ok(()))
                .unwrap()
                .as_ref(),
            target
        );
        frame.len()
    };
    let plain = size(Search::LOCAL);
    assert!(plain < 400);
    for window in [384, 2048, 16384] {
        let actual = size(Search {
            window,
            probes: 65536,
        });
        assert!(actual <= plain, "{window} slots, {actual} bytes vs {plain}");
    }
}

#[test]
fn long_constant_fields_do_not_pull_an_aligned_page_into_the_next_row() {
    use custom_compression::update::Search;
    let mut restored = Vec::new();
    for row in 0..80u32 {
        restored.extend(row.to_le_bytes());
        restored.extend_from_slice(&[0; 484]);
        for id in 0..20u32 {
            restored.extend((id * 7001 + row * 373).to_le_bytes());
        }
    }
    let mut prior = restored.clone();
    prior[12] = 1;
    for row in [5, 31, 75] {
        let start = row * 568 + 4;
        prior[start..start + 210].fill(0xaa);
    }
    let e = Engine::default();
    let a = Base::capture(&e, SELECTION, 3, &prior).unwrap();
    let b = Base::capture(&e, SELECTION, 4, &restored).unwrap();
    let len = |s| {
        a.patch_with_search(&e, &b, a.version().stamp(), raw(), s)
            .unwrap()
            .len()
    };
    let aligned = len(Search::LOCAL);
    let indexed = len(Search::default());
    assert!(indexed <= aligned, "{indexed} vs {aligned}");
}

#[test]
fn varied_anchor_collisions_and_exhausted_windows_are_always_lossless() {
    use custom_compression::update::Search;
    let e = Engine::default();
    let mut state = 193557u64;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 32) as usize
    };
    for cycle in 0..180 {
        let mut prior = Vec::new();
        let mut expected = Vec::new();
        for j in 0..8 {
            let n = 200 + next() % 1500;
            let edit = next() % 600;
            let tile = if cycle % 3 == 0 {
                vec![0; 48]
            } else {
                (0..1 + next() % 128).map(|_| next() as u8).collect()
            };
            let fixed = tile.iter().copied().cycle().take(n).collect::<Vec<_>>();
            prior.extend_from_slice(&fixed);
            expected.extend_from_slice(&fixed);
            let padding = if j % 3 == 0 { 0 } else { next() as u8 };
            if next() % 2 == 1 {
                prior.extend(std::iter::repeat_n(padding, edit));
            } else {
                expected.extend(std::iter::repeat_n(padding, edit));
            }
        }
        let a = Base::capture(&e, SELECTION, 1, &prior).unwrap();
        let b = Base::capture(&e, SELECTION, 2, &expected).unwrap();
        for search in [
            Search::LOCAL,
            Search::default(),
            Search {
                window: next() as u16,
                probes: (next() % 1024) as u32,
            },
        ] {
            let p = a
                .patch_with_search(&e, &b, a.version().stamp(), raw(), search)
                .unwrap();
            assert!(p.len() <= expected.len() + 44);
            let got = a.apply(&e, &p, b.version(), |_| Ok(())).unwrap();
            assert_eq!(got.as_ref(), expected);
        }
    }
}

#[test]
fn repeated_insertions_use_the_supplied_search_budget_for_more_than_the_first_few_rows() {
    use custom_compression::update::Search;
    let engine = Engine::default();
    let mut old = Vec::new();
    let mut new = Vec::new();
    for row in 0..100u64 {
        let rest = (0..50u64)
            .flat_map(|col| (col * 73 + row * 9839).to_le_bytes())
            .collect::<Vec<_>>();
        old.extend_from_slice(&rest);
        new.extend(std::iter::repeat_n(b'x', 96 + (row as usize) % 15));
        new.extend_from_slice(&rest);
    }
    let first = Base::capture(&engine, SELECTION, 42, &old).unwrap();
    let last = Base::capture(&engine, SELECTION, 43, &new).unwrap();
    let search = Search {
        window: 384,
        probes: 4096,
    };
    let packet = first
        .patch_with_search(&engine, &last, first.version().stamp(), raw(), search)
        .unwrap();
    let actual = first
        .apply(&engine, &packet, last.version(), |_| Ok(()))
        .unwrap();
    assert_eq!(actual.as_ref(), new);
    assert!(
        packet.len() <= new.len() - old.len() + 500,
        "{} bytes",
        packet.len()
    );
}

fn copied_field() -> (Vec<u8>, Vec<u8>) {
    let mut prior = vec![0; 256];
    prior.extend([b'A'; 128]);
    prior.extend([b'B'; 128]);
    prior.extend((0..60_000).map(|n| n as u8));
    let mut target = prior.clone();
    target[0] ^= 1;
    target[256..384].fill(b'X');
    target[384..512].fill(b'A');
    for i in (0..=2200).step_by(100) {
        target[512 + i] ^= 0x80;
    }
    *target.last_mut().unwrap() ^= 0x80;
    (prior, target)
}

#[test]
fn a_copied_field_cannot_replace_a_following_sparse_equal_width_tail() {
    use custom_compression::update::Search;
    let (prior, target) = copied_field();
    let check = |engine: &Engine| {
        let old = Base::capture(engine, SELECTION, 78, &prior).unwrap();
        let next = Base::capture(engine, SELECTION, 79, &target).unwrap();
        let control = old
            .patch_with_search(engine, &next, old.version().stamp(), raw(), Search::LOCAL)
            .unwrap();
        let packet = old
            .patch(engine, &next, old.version().stamp(), raw())
            .unwrap();
        assert_eq!(
            old.apply(engine, &packet, next.version(), |_| Ok(()))
                .unwrap()
                .as_ref(),
            target
        );
        assert!(control.len() < 500);
        assert!(
            packet.len() <= control.len(),
            "{} vs {}",
            packet.len(),
            control.len()
        );
    };
    check(&Engine::default());
    check(&Engine::new(custom_compression::Limits {
        max_intermediate: 512,
        max_encoded_block: 512,
        max_stored_bytes: 512,
        ..Default::default()
    }));
}

#[test]
fn discarding_a_shift_preserves_pending_edits_across_adjacent_sections() {
    use custom_compression::update::Search;
    let (prior, target) = copied_field();
    let old = [&[1; 512][..], prior.as_slice(), &[4; 256][..]].concat();
    let mut new = [&[1; 512][..], target.as_slice(), &[4; 256][..]].concat();
    for place in [0, 125, 511, 512 + target.len(), 635 + target.len()] {
        new[place] ^= 3;
    }
    let e = Engine::new(custom_compression::Limits {
        max_encoded_block: 512,
        max_chunks: 32,
        ..Default::default()
    });
    let cuts = [512, prior.len(), 256];
    let previous = Base::capture(&e, SELECTION, 1, &old)
        .unwrap()
        .with_sections(cuts)
        .unwrap();
    let next = Base::capture(&e, SELECTION, 2, &new)
        .unwrap()
        .with_sections(cuts)
        .unwrap();
    let ack = previous.version().stamp();
    let plain = previous
        .patch_with_search(&e, &next, ack, raw(), Search::LOCAL)
        .unwrap();
    let actual = previous.patch(&e, &next, ack, raw()).unwrap();
    assert_eq!(actual, plain);
    assert_eq!(
        previous
            .apply(&e, &actual, next.version(), |_| Ok(()))
            .unwrap()
            .as_ref(),
        new
    );
}
