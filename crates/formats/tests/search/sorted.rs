use super::*;
use compression_formats::search::Layout;

#[test]
fn the_sorted_directory_keeps_the_first_term_of_each_partition_and_packs_runs() {
    let (mut lib, pin) = source(Engine::default());
    let pages: Vec<_> = (1..=300)
        .map(|number| Page {
            number,
            text: "M-1000 M-1001 M-1002 M-1003",
        })
        .collect();
    let text = page_text(SOURCE, &pages, b"labels", FormatLimits::default())
        .unwrap()
        .prepare(&mut lib, pin, &allow)
        .unwrap()
        .pin;
    let opts = lib.view_options();
    let baseline = Search::pages(text, SearchLimits::default())
        .unwrap()
        .with_partitions(2)
        .unwrap();
    let index = baseline.prepare(&mut lib, opts, &allow).unwrap();
    let sorted = baseline.with_layout(Layout::Sorted);
    let compact = sorted.prepare(&mut lib, opts, &allow).unwrap();
    let got = lib.reader(pin, &allow).view(compact.pin).unwrap();
    assert_ne!(index.pin.spec, compact.pin.spec);
    assert!(got.as_ref().len() < index.pin.output.len as usize / 10);
    let mut expected = b"SIX2\x02\0\0\0".to_vec();
    // Two first-term separators. Each five-byte posting list describes 300
    // equally spaced locations. Two subsequent terms change one byte each.
    for n in [300u32, 4, 1200, 46, 59, 72] {
        expected.extend(n.to_le_bytes());
    }
    expected.extend(b"\x06m-1000\x06m-1002");
    for digit in [b'1', b'3'] {
        let list = [0xac, 0x02, 0xac, 0x02, 1];
        expected.extend(list);
        expected.extend([5, 1, digit]);
        expected.extend(list);
    }
    assert_eq!(got.as_ref(), expected);
}

#[test]
fn ordered_partitions_preserve_sparse_identifiers_and_exact_time_intervals() {
    let (mut lib, text) = manual();
    let (mut timed, track, cues) = captions();
    let limits = SearchLimits {
        max_hits: 1,
        ..SearchLimits::default()
    };
    for n in [1, 2, 4, 16, 256] {
        for (db, search, terms) in [
            (
                &mut lib,
                Search::pages(text, limits).unwrap(),
                &[
                    "after",
                    "m-05-03",
                    "M-05-04",
                    "clamp",
                    "bolt",
                    "Étagère",
                    "ø10",
                    "轴承",
                    "0",
                    "zzx",
                ][..],
            ),
            (
                &mut timed,
                Search::captions(cues, &track, limits).unwrap(),
                &["torque", "o-ring", "m-05-03", "Ø10", "abc", "轴承"][..],
            ),
        ] {
            let sorted = search
                .with_layout(Layout::Sorted)
                .with_partitions(n)
                .unwrap();
            let opts = db.view_options();
            let index = sorted.prepare(db, opts, &allow).unwrap().pin;
            for term in terms {
                let reference = sorted.scan(db, term, &allow).unwrap();
                let hit = sorted.find(db, index, term, &allow).unwrap();
                assert_eq!(hit.locations, reference.locations);
                assert_eq!(hit.truncated, reference.truncated);
                assert!(hit.stats.chunks <= 2);
            }
        }
    }
}

#[test]
fn validate_whole_runs_even_if_the_hit_list_is_already_full() {
    let (mut lib, pin) = source(Engine::default());
    let pages: Vec<_> = (1..=300)
        .map(|number| Page {
            number,
            text: "aaa aab",
        })
        .collect();
    let text = page_text(SOURCE, &pages, b"version", FormatLimits::default())
        .unwrap()
        .prepare(&mut lib, pin, &allow)
        .unwrap()
        .pin;
    let search = Search::pages(
        text,
        SearchLimits {
            max_hits: 1,
            ..Default::default()
        },
    )
    .unwrap()
    .with_layout(Layout::Sorted)
    .with_partitions(1)
    .unwrap();
    let options = lib.view_options();
    let index = search.prepare(&mut lib, options, &allow).unwrap().pin;
    let ok = search.find(&lib, index, "aaa", &allow).unwrap();
    assert_eq!(ok.locations, [Location::Page(1)]);
    assert!(ok.truncated);
    let bytes = lib.reader(pin, &allow).view(index).unwrap().into_bytes();
    assert_eq!(
        &bytes[32..],
        b"\xac\x02\xac\x02\x01\x02\x01b\xac\x02\xac\x02\x01"
    );
    for (at, v) in [
        (3, 0),
        (6, 2),
        (8, 0),
        (12, 7),
        (16, 0),
        (20, 12),
        (23, 255),
        (24, 32),
        (24, 48),
        (28, 0),
        (30, 32),
        (31, 0),
        (33, 4),
        (34, 175),
        (36, 0),
        (37, 4),
        (38, 0),
        (39, b'a'),
        (39, 255),
        (43, 3),
        (44, 0),
    ] {
        let mut data = bytes.clone();
        data[at] = v;
        let invalid = prepared_bytes(&mut lib, index, &data);
        assert!(search.find(&lib, invalid, "aaa", &allow).is_err(), "{at}");
    }
    for bad in [
        &[0, 1][..],
        &[1, 1, 0xab, 2, 1],
        &[0xac, 2, 255, 255, 255, 255, 15],
    ] {
        let mut data = bytes[..42].to_vec();
        data.extend_from_slice(bad);
        let size = data.len() as u32;
        data[24..28].copy_from_slice(&size.to_le_bytes());
        let invalid = prepared_bytes(&mut lib, index, &data);
        assert!(search.find(&lib, invalid, "aaa", &allow).is_err());
    }
}

#[test]
fn grouping_tiny_partitions_keeps_the_same_index_with_its_own_approval() {
    let (mut lib, text) = manual();
    let opts = lib.view_options();
    for layout in [Layout::Hashed, Layout::Sorted] {
        let search = Search::pages(text, SearchLimits::default())
            .unwrap()
            .with_partitions(64)
            .unwrap()
            .with_layout(layout);
        let baseline = search.prepare(&mut lib, opts, &allow).unwrap();
        for invalid in [0, opts.block_size + 1] {
            assert!(
                search
                    .prepare_grouped(&mut lib, opts, invalid, &allow)
                    .is_err()
            );
        }
        let grouped = search
            .prepare_grouped(&mut lib, opts, 4096, &allow)
            .unwrap();
        assert_eq!(grouped.pin.output, baseline.pin.output);
        assert_eq!(grouped.pin.spec, baseline.pin.spec);
        assert_ne!(grouped.pin.recipe, baseline.pin.recipe);
        assert!(grouped.recipe_bytes < baseline.recipe_bytes);
        assert!(grouped.literal_bytes < baseline.literal_bytes);
        let old = |_, a| a == Access::View(text.recipe) || a == Access::View(baseline.pin.recipe);
        assert!(matches!(
            search.find(&lib, grouped.pin, "bolt", &old),
            Err(Error::Denied)
        ));
        let result = search.find(&lib, grouped.pin, "bolt", &allow).unwrap();
        assert_eq!(result.locations, [Location::Page(5)]);
        assert_eq!(result.stats.chunks, 2);
        for cap in [1, 15, 40, 60] {
            let grouped = search.prepare_grouped(&mut lib, opts, cap, &allow).unwrap();
            assert_eq!(grouped.pin.output, baseline.pin.output);
            assert_eq!(
                lib.reader(text.source, &allow)
                    .view(grouped.pin)
                    .unwrap()
                    .as_ref(),
                lib.reader(text.source, &allow)
                    .view(baseline.pin)
                    .unwrap()
                    .as_ref()
            );
        }
    }
}

#[test]
fn selected_counts_must_leave_a_possible_total_for_the_unread_partitions() {
    let (mut lib, text) = manual();
    let opts = lib.view_options();
    let make = |layout| {
        Search::pages(text, SearchLimits::default())
            .unwrap()
            .with_partitions(2)
            .unwrap()
            .with_layout(layout)
    };
    let sorted = make(Layout::Sorted);
    let shape = sorted.prepare(&mut lib, opts, &allow).unwrap().pin;
    let mut data = b"SIX2\x02\0\0\0".to_vec();
    // Two terms over two locations with four postings need two hits each.
    for n in [2u32, 2, 4, 36, 38, 41] {
        data.extend(n.to_le_bytes());
    }
    data.extend(b"\x01a\x01b\x01\x01\x02\x02\x01");
    let index = prepared_bytes(&mut lib, shape, &data);
    assert!(sorted.find(&lib, index, "a", &allow).is_err());
    data[16] = 3;
    let valid = prepared_bytes(&mut lib, shape, &data);
    assert_eq!(
        sorted.find(&lib, valid, "a", &allow).unwrap().locations,
        [Location::Page(1)]
    );

    let hashed = make(Layout::Hashed);
    let shape = hashed.prepare(&mut lib, opts, &allow).unwrap().pin;
    let mut data = b"SIX1\x02\0\0\0".to_vec();
    for n in [2u32, 2, 2, 36, 40] {
        data.extend(n.to_le_bytes());
    }
    data.extend(b"\x01a\x01\x01\x01b\x01\x01\x01e\x01\x02");
    let wrong = prepared_bytes(&mut lib, shape, &data);
    assert!(hashed.find(&lib, wrong, "a", &allow).is_err());
    data[12] = 3;
    data[16] = 3;
    let valid = prepared_bytes(&mut lib, shape, &data);
    for q in ["a", "b", "e"] {
        assert_eq!(
            hashed.find(&lib, valid, q, &allow).unwrap().locations.len(),
            1
        );
    }
}
