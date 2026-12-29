use compression_formats::{
    FormatLimits,
    search::{Page, page_text},
};
use custom_compression::Engine;
use custom_compression::library::*;

const REV: Revision = Revision {
    scope: Scope(5),
    item: 88,
    version: 97,
};
const SOURCE: &[u8] = b"internal only. NOT FOR RELEASE";
const PAGES: &[Page<'_>] = &[
    Page {
        number: 2,
        text: "See plate M-05-03. Go to clamp.\nUse CLAMP only after review.",
    },
    Page {
        number: 5,
        text: "M-05-03 set-up, clamp and bolt. Bolt.",
    },
    Page {
        number: 8,
        text: "Reference M-05-04. Ø10\tÉTAGÈRE. 轴承.",
    },
];

fn allow(_: Revision, _: Access) -> bool {
    true
}
fn source(engine: Engine) -> (Library<MemoryStore>, Pin) {
    let mut lib = Library::new(engine, MemoryStore::default());
    let pin = lib
        .retain(REV, SOURCE, Retention::default(), &allow)
        .unwrap()
        .pin;
    (lib, pin)
}
fn manual() -> (Library<MemoryStore>, ViewPin) {
    let (mut lib, pin) = source(Engine::default());
    let prepared = page_text(SOURCE, PAGES, b"release-4", FormatLimits::default())
        .unwrap()
        .prepare(&mut lib, pin, &allow)
        .unwrap();
    (lib, prepared.pin)
}

#[test]
fn only_explicitly_supplied_text_is_in_the_searchable_manual() {
    let (lib, text) = manual();
    let limited = |r, op| r == REV && op == Access::View(text.recipe);
    let view = lib.reader(text.source, &limited).view(text).unwrap();
    assert_eq!(text.spec.kind, ViewKind::TEXT);
    assert_eq!(text.spec.fidelity, Fidelity::Derived);
    let data = view.as_ref();
    assert_eq!(&data[..8], b"PAG1\x03\0\0\0");
    assert_eq!(
        data.len(),
        8 + PAGES.iter().map(|p| 8 + p.text.len()).sum::<usize>()
    );
    assert!(data.ends_with(PAGES[2].text.as_bytes()));
    assert!(!data.windows(8).any(|w| w == b"internal"));
    assert!(lib.reader(text.source, &limited).restore().is_err());
}

use compression_formats::search::{Location, Search, SearchLimits};
use custom_compression::Error;

#[test]
fn scan_finds_distinct_pages_and_whole_identifiers_with_live_text_permission() {
    let (lib, text) = manual();
    let limited = |r, op| r == REV && op == Access::View(text.recipe);
    let document = Search::pages(text, SearchLimits::default()).unwrap();
    let find = |word| document.scan(&lib, word, &limited).unwrap();
    for (word, expected) in [
        ("clamp", vec![2, 5]),
        ("M-05-03", vec![2, 5]),
        ("m-05-04", vec![8]),
        ("BOLT", vec![5]),
        ("05", vec![]),
        ("cla", vec![]),
        ("ø10", vec![8]),
        ("étagère", vec![8]),
        ("轴承", vec![8]),
        ("internal", vec![]),
    ] {
        let hits = find(word);
        assert_eq!(hits.revision, REV);
        assert_eq!(
            hits.locations,
            expected.into_iter().map(Location::Page).collect::<Vec<_>>()
        );
        assert!(!hits.truncated);
        assert_eq!(hits.stats.output_bytes, text.output.len);
    }
    let capped = Search::pages(
        text,
        SearchLimits {
            max_hits: 1,
            ..SearchLimits::default()
        },
    )
    .unwrap();
    let hit = capped.scan(&lib, "clamp", &limited).unwrap();
    assert_eq!(hit.locations, [Location::Page(2)]);
    assert!(hit.truncated);
    assert!(!capped.scan(&lib, "bolt", &limited).unwrap().truncated);
    for term in ["", "a b", "-", "a.", "\tdata", &"A".repeat(256)] {
        assert!(document.scan(&lib, term, &limited).is_err());
    }
    assert!(matches!(
        document.scan(&lib, "hidden", &|_, _| false),
        Err(Error::Denied)
    ));
}

use compression_formats::captions::{Cue, Transcript};
fn captions() -> (Library<MemoryStore>, Transcript, ViewPin) {
    let (mut lib, pin) = source(Engine::default());
    let track = Transcript::new("en-US", 14998, FormatLimits::default()).unwrap();
    let cues = [
        Cue {
            start_ms: 0,
            end_ms: 123,
            text: "<TORQUE> clamp & torque.",
        },
        Cue {
            start_ms: 123,
            end_ms: 7111,
            text: "o-ring",
        },
        Cue {
            start_ms: 7760,
            end_ms: 14998,
            text: "M-05-03 torque Ø10",
        },
    ];
    let text = track
        .render(SOURCE, &cues, b"staff")
        .unwrap()
        .prepare(&mut lib, pin, &allow)
        .unwrap();
    (lib, track, text.pin)
}

#[test]
fn the_same_term_rules_apply_to_intervals_in_one_approved_caption_track() {
    let (lib, track, text) = captions();
    let limits = SearchLimits::default();
    let c = Search::captions(text, &track, limits).unwrap();
    let find = |q| {
        c.scan(&lib, q, &|r, a| r == REV && a == Access::View(text.recipe))
            .unwrap()
            .locations
    };
    let last = Location::Interval {
        start_ms: 7760,
        end_ms: 14998,
    };
    assert_eq!(
        find("TORQUE"),
        [
            Location::Interval {
                start_ms: 0,
                end_ms: 123
            },
            last
        ]
    );
    assert_eq!(find("m-05-03"), [last]);
    assert_eq!(find("ø10"), [last]);
    assert!(find("lt").is_empty());
    assert!(find("OR").is_empty());
    assert!(
        Search::captions(
            text,
            &Transcript::new("es", 14998, FormatLimits::default()).unwrap(),
            limits
        )
        .is_err()
    );
    assert!(
        Search::captions(
            text,
            &Transcript::new("en-US", 14999, FormatLimits::default()).unwrap(),
            limits
        )
        .is_err()
    );
    assert!(Search::pages(text, limits).is_err());
    assert!(Search::captions(manual().1, &track, limits).is_err());
    let cap = SearchLimits {
        max_locations: 1,
        ..limits
    };
    assert!(matches!(
        Search::captions(text, &track, cap)
            .unwrap()
            .scan(&lib, "absent", &allow),
        Err(Error::Limit(_))
    ));
}

#[test]
fn build_one_compressed_index_binds_the_exact_text_and_requires_producer_rights() {
    let (mut lib, text) = manual();
    let opts = lib.view_options();
    let search = Search::pages(text, SearchLimits::default())
        .unwrap()
        .with_partitions(8)
        .unwrap();
    for blocked in [Access::Original, Access::Prepare, Access::View(text.recipe)] {
        assert!(matches!(
            search.prepare(&mut lib, opts, &|_, a| a != blocked),
            Err(Error::Denied)
        ));
    }
    let created = search.prepare(&mut lib, opts, &allow).unwrap();
    let index = created.pin;
    assert_eq!(index.source, text.source);
    assert_eq!(index.spec.kind, ViewKind::SEARCH);
    assert_eq!(index.spec.fidelity, Fidelity::Derived);
    assert_eq!(created.source_bytes, 0);
    assert_eq!(
        created.added_bytes,
        created.recipe_bytes + created.literal_bytes
    );
    let raw = lib.reader(text.source, &allow).view(index).unwrap();
    assert_eq!(&raw.as_ref()[..8], b"SIX1\x08\0\0\0");
    let header = raw.as_ref()[8..52]
        .chunks_exact(4)
        .map(|n| u32::from_le_bytes(n.try_into().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(&header[..3], [3, 18, 20]);
    assert!(header[3..].windows(2).all(|p| p[0] <= p[1]));
    assert_eq!(*header.last().unwrap() as u64, index.output.len);
    let again = search.prepare(&mut lib, opts, &allow).unwrap();
    assert_eq!(again.pin, index);
    assert_eq!(again.added_bytes, 0);
    let alt = page_text(SOURCE, PAGES, b"release-5", FormatLimits::default())
        .unwrap()
        .prepare(&mut lib, text.source, &allow)
        .unwrap();
    let newer = Search::pages(alt.pin, SearchLimits::default())
        .unwrap()
        .with_partitions(8)
        .unwrap()
        .prepare(&mut lib, opts, &allow)
        .unwrap();
    assert_eq!(newer.pin.output, index.output);
    assert_ne!(newer.pin.spec.request, index.spec.request);
    assert_eq!(newer.added_bytes, newer.recipe_bytes);
}

fn compare(lib: &mut Library<MemoryStore>, search: &Search<'_>, text: ViewPin, queries: &[&str]) {
    let opts = lib.view_options();
    let index = search.prepare(lib, opts, &allow).unwrap().pin;
    let can_read =
        |r, a| r == REV && (a == Access::View(text.recipe) || a == Access::View(index.recipe));
    for term in queries {
        let truth = search.scan(lib, term, &can_read).unwrap();
        let hit = search.find(lib, index, term, &can_read).unwrap();
        assert_eq!(hit.revision, truth.revision);
        assert_eq!(hit.locations, truth.locations, "{term}");
        assert_eq!(hit.truncated, truth.truncated);
        assert!(hit.stats.output_bytes < index.output.len);
        assert!(hit.stats.metadata_bytes > 0 && hit.stats.chunks <= 2);
    }
    assert!(lib.reader(text.source, &can_read).restore().is_err());
}
#[test]
fn verified_directory_and_one_partition_match_the_complete_scan() {
    let (mut lib, text) = manual();
    let (mut media, track, cues) = captions();
    for max_hits in [0, 1, 2, 50] {
        let limits = SearchLimits {
            max_hits,
            ..SearchLimits::default()
        };
        compare(
            &mut lib,
            &Search::pages(text, limits).unwrap(),
            text,
            &[
                "M-05-03",
                "ÉtAGÈRE",
                "轴承",
                "go",
                "bolt",
                "after",
                "CLAMP",
                "ø10",
                "internal",
                "other",
            ],
        );
        compare(
            &mut media,
            &Search::captions(cues, &track, limits).unwrap(),
            cues,
            &[
                "torque", "O-RING", "M-05-03", "ø10", "CLAMP", "absent", "lt",
            ],
        );
    }
}

use custom_compression::Control;
use std::cell::Cell;

#[test]
fn last_check_withdrawal_and_cancellation_stop_matches_misses_and_repeats() {
    let (mut lib, text) = manual();
    let search = Search::pages(text, SearchLimits::default()).unwrap();
    let opts = lib.view_options();
    let index = search.prepare(&mut lib, opts, &allow).unwrap().pin;
    for q in ["bolt", "internal"] {
        for grant in [Access::View(index.recipe), Access::View(text.recipe)] {
            let count = Cell::new(0);
            let observe = |_: Revision, a: Access| {
                if a == grant {
                    count.set(count.get() + 1);
                }
                true
            };
            let _ = search.find(&lib, index, q, &observe).unwrap();
            let n = count.get();
            assert!(n >= 2);
            for step in 1..=n {
                count.set(0);
                let cutoff = |r, a| observe(r, a) && count.get() < step;
                assert!(matches!(
                    search.find(&lib, index, q, &cutoff),
                    Err(Error::Denied)
                ));
            }
            if grant == Access::View(text.recipe) {
                count.set(0);
                search.scan(&lib, q, &observe).unwrap();
                let last = count.replace(0);
                let revoke = |r, a| observe(r, a) && count.get() < last;
                assert!(matches!(search.scan(&lib, q, &revoke), Err(Error::Denied)));
            }
        }
    }
    let control = Control::default();
    let lib = Library::new(
        Engine::default().with_control(control.clone()),
        lib.into_store(),
    );
    let cancel = |_, op| {
        if op == Access::View(text.recipe) {
            control.cancel();
        }
        true
    };
    assert!(matches!(
        search.find(&lib, index, "bolt", &cancel),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        search.scan(&lib, "bolt", &allow),
        Err(Error::Cancelled)
    ));
}

use custom_compression::Identity;

fn prepared_bytes(lib: &mut Library<MemoryStore>, template: ViewPin, bytes: &[u8]) -> ViewPin {
    lib.prepare_view(
        template.source,
        template.spec,
        Identity::of(bytes),
        &[Piece::Literal(bytes)][..usize::from(!bytes.is_empty())],
        &allow,
    )
    .unwrap()
    .pin
}
fn single(term: &[u8], list: &[u8], caption: bool) -> Vec<u8> {
    let mut bytes = b"SIX1\x01\0\0\0".to_vec();
    bytes[6] = u8::from(caption);
    for n in [1u32, 1, 1, 25 + (term.len() + list.len()) as u32] {
        bytes.extend(n.to_le_bytes());
    }
    bytes.push(term.len() as u8);
    bytes.extend(term);
    bytes.extend(list);
    bytes
}
#[test]
fn a_signed_off_but_malformed_posting_is_rejected_even_for_a_miss() {
    let (mut lib, text) = manual();
    let search = Search::pages(text, SearchLimits::default())
        .unwrap()
        .with_partitions(1)
        .unwrap();
    let opts = lib.view_options();
    let index = search.prepare(&mut lib, opts, &allow).unwrap().pin;
    let valid = single(b"bolt", &[1, 2], false);
    let trial = prepared_bytes(&mut lib, index, &valid);
    assert_eq!(
        search.find(&lib, trial, "bolt", &allow).unwrap().locations,
        [Location::Page(2)]
    );
    let mut invalid = Vec::new();
    for i in 0..valid.len() {
        invalid.push(valid[..i].to_vec());
    }
    for i in [0, 4, 6, 8, 12, 16, 20, 24, 29, 30] {
        let mut broken = valid.clone();
        broken[i] = if i == 6 { 1 } else { 0 };
        invalid.push(broken);
    }
    for list in [
        &[1u8, 128, 0][..],
        &[1, 128, 128, 128, 128, 16],
        &[1, 1, 1],
        &[1, 0],
        &[2, 2, 2],
        &[0],
        &[1, 255],
    ] {
        invalid.push(single(b"bolt", list, false));
    }
    for term in [
        &b"A"[..],
        b"",
        &[255],
        b"a b",
        b"word.",
        b"-word",
        b"a\tb",
        b"___",
    ] {
        invalid.push(single(term, &[1, 3], false));
    }
    for bytes in invalid {
        let broken = prepared_bytes(&mut lib, index, &bytes);
        assert!(
            search.find(&lib, broken, "absent", &allow).is_err(),
            "{bytes:?}"
        );
    }
}

#[test]
fn caps_are_enforced_on_both_build_and_query_and_no_stale_index_is_accepted() {
    let (mut lib, text) = manual();
    let opts = lib.view_options();
    let d = SearchLimits::default();
    let search = Search::pages(text, d).unwrap();
    let index = search.prepare(&mut lib, opts, &allow).unwrap().pin;
    for cap in [
        SearchLimits {
            max_locations: 2,
            ..d
        },
        SearchLimits {
            max_postings: 19,
            ..d
        },
        SearchLimits { max_terms: 17, ..d },
        SearchLimits {
            max_text_bytes: text.output.len as usize - 1,
            ..d
        },
        SearchLimits {
            max_index_bytes: index.output.len as usize - 1,
            ..d
        },
        SearchLimits {
            max_index_bytes: 0,
            ..d
        },
        SearchLimits {
            max_partition_bytes: 1,
            ..d
        },
    ] {
        let limited = Search::pages(text, cap).unwrap();
        assert!(
            matches!(
                limited.prepare(&mut lib, opts, &allow),
                Err(Error::Limit(_))
            ),
            "{cap:?}"
        );
        assert!(
            matches!(
                limited.find(&lib, index, "absent", &allow),
                Err(Error::Limit(_))
            ),
            "{cap:?}"
        );
    }
    for n in [0, 3, 5, 257, 512] {
        assert!(Search::pages(text, d).unwrap().with_partitions(n).is_err());
    }
    assert!(
        Search::pages(text, d)
            .unwrap()
            .with_partitions(4)
            .unwrap()
            .find(&lib, index, "bolt", &allow)
            .is_err()
    );
    for stale in [
        ViewPin {
            recipe: [0; 32],
            ..text
        },
        ViewPin {
            source: Pin {
                revision: Revision {
                    version: REV.version + 1,
                    ..REV
                },
                ..text.source
            },
            ..text
        },
        ViewPin {
            source: Pin {
                revision: Revision {
                    scope: Scope(6),
                    ..REV
                },
                ..text.source
            },
            ..text
        },
        ViewPin {
            spec: ViewSpec {
                producer: [0; 32],
                ..text.spec
            },
            ..text
        },
        ViewPin {
            output: Identity::of(b"other"),
            ..text
        },
    ] {
        assert!(matches!(
            Search::pages(stale, d)
                .unwrap()
                .find(&lib, index, "clamp", &allow),
            Err(Error::Integrity)
        ));
    }
    assert!(search.find(&lib, text, "bolt", &allow).is_err());
    assert!(search.find(&lib, index, "two words", &allow).is_err());
}

#[test]
fn corruption_outside_the_chosen_partition_does_not_block_an_independent_lookup() {
    use std::cell::RefCell;
    struct Instrumented {
        inner: MemoryStore,
        blocks: RefCell<Vec<Key>>,
        fault: Cell<Option<Key>>,
    }
    impl Store for Instrumented {
        fn get(&self, key: Key, cap: usize) -> custom_compression::Result<Vec<u8>> {
            let mut data = self.inner.get(key, cap)?;
            if matches!(key, Key::Block(..)) {
                self.blocks.borrow_mut().push(key);
            }
            if self.fault.get() == Some(key) {
                let last = data.len() - 1;
                data[last] ^= 1;
            }
            Ok(data)
        }
        fn create(&mut self, key: Key, data: &[u8]) -> custom_compression::Result<bool> {
            self.inner.create(key, data)
        }
    }
    let (mut lib, text) = manual();
    let bound = Search::pages(text, SearchLimits::default())
        .unwrap()
        .with_partitions(256)
        .unwrap();
    let options = lib.view_options();
    let index = bound.prepare(&mut lib, options, &allow).unwrap().pin;
    let store = Instrumented {
        inner: lib.into_store(),
        blocks: RefCell::default(),
        fault: Cell::new(None),
    };
    let lib = Library::new(Engine::default(), store);
    let first = bound.find(&lib, index, "bolt", &allow).unwrap();
    assert_eq!(first.locations, [Location::Page(5)]);
    let store = lib.into_store();
    let blocks = store.blocks.take();
    assert_eq!(blocks.len(), 2);
    store.fault.set(Some(blocks[1]));
    let lib = Library::new(Engine::default(), store);
    assert!(bound.find(&lib, index, "bolt", &allow).is_err());
    assert!(lib.reader(text.source, &allow).view(index).is_err());
    assert_eq!(
        bound.find(&lib, index, "ø10", &allow).unwrap().locations,
        [Location::Page(8)]
    );
    assert_eq!(
        lib.reader(text.source, &allow).restore().unwrap().as_ref(),
        SOURCE
    );
    let store = lib.into_store();
    store.fault.set(Some(blocks[0]));
    let lib = Library::new(Engine::default(), store);
    assert!(bound.find(&lib, index, "ø10", &allow).is_err());
    assert!(bound.find(&lib, index, "absent", &allow).is_err());
}

#[test]
fn boundaries_unicode_expansion_adjacent_cues_and_non_terms() {
    let (mut lib, pin) = source(Engine::default());
    let limits = SearchLimits::default();
    let opts = lib.view_options();
    let long = "a".repeat(256);
    let phrases = format!("İSTANBUL i Ångström αΒΓ ΟΣ _ID_A- -- ... {long}");
    let selected = page_text(
        SOURCE,
        &[
            Page {
                number: 127,
                text: &phrases,
            },
            Page {
                number: 128,
                text: "id_a",
            },
            Page {
                number: u32::MAX,
                text: "ID_A",
            },
        ],
        b"prod",
        FormatLimits::default(),
    )
    .unwrap()
    .prepare(&mut lib, pin, &allow)
    .unwrap()
    .pin;
    let search = Search::pages(selected, limits)
        .unwrap()
        .with_partitions(1)
        .unwrap();
    let index = search.prepare(&mut lib, opts, &allow).unwrap().pin;
    for q in [
        "İSTANBUL",
        "i",
        "ångström",
        "ΑΒΓ",
        "ΟΣ",
        "id_a",
        &"a".repeat(255),
    ] {
        assert_eq!(
            search.find(&lib, index, q, &allow).unwrap().locations,
            search.scan(&lib, q, &allow).unwrap().locations
        );
    }
    assert_eq!(
        search.find(&lib, index, "id_a", &allow).unwrap().locations,
        [
            Location::Page(127),
            Location::Page(128),
            Location::Page(u32::MAX)
        ]
    );
    let blank = page_text(
        SOURCE,
        &[Page {
            number: 1,
            text: "--- _.",
        }],
        b"prod",
        FormatLimits::default(),
    )
    .unwrap()
    .prepare(&mut lib, pin, &allow)
    .unwrap()
    .pin;
    let search = Search::pages(blank, limits).unwrap();
    let index = search.prepare(&mut lib, opts, &allow).unwrap().pin;
    assert!(
        search
            .find(&lib, index, "ID_A", &allow)
            .unwrap()
            .locations
            .is_empty()
    );

    let (mut lib, track, cues) = captions();
    let search = Search::captions(cues, &track, limits)
        .unwrap()
        .with_partitions(1)
        .unwrap();
    let index = search.prepare(&mut lib, opts, &allow).unwrap().pin;
    for data in [
        &[1, 0, 0][..],
        &[1, 254, 255, 127, 1],
        &[1, 255, 255, 255, 255, 15, 1],
        &[1, 2],
    ] {
        let bad = prepared_bytes(&mut lib, index, &single(b"torque", data, true));
        assert!(search.find(&lib, bad, "torque", &allow).is_err());
    }
}

#[test]
fn malformed_page_content_is_never_treated_as_a_partial_search_result() {
    let (mut lib, text) = manual();
    let good = lib
        .reader(text.source, &allow)
        .view(text)
        .unwrap()
        .into_bytes();
    let mut cases = vec![good[..good.len() - 1].to_vec()];
    let mut trailing = good.clone();
    trailing.push(0);
    cases.push(trailing);
    for (at, b) in [
        (0, 0),
        (4, 2),
        (8, 0),
        (12, 255),
        (16, 255),
        (17, 0),
        (16 + PAGES[0].text.len(), 1),
    ] {
        let mut other = good.clone();
        other[at] = b;
        cases.push(other);
    }
    let opts = lib.view_options();
    for data in cases {
        let view = prepared_bytes(&mut lib, text, &data);
        let s = Search::pages(
            view,
            SearchLimits {
                max_hits: 1,
                ..SearchLimits::default()
            },
        )
        .unwrap();
        assert!(s.scan(&lib, "clamp", &allow).is_err());
        assert!(s.prepare(&mut lib, opts, &allow).is_err());
    }
    for data in [
        Page {
            number: 0,
            text: "zero",
        },
        Page {
            number: 1,
            text: "   ",
        },
        Page {
            number: 1,
            text: "a\0b",
        },
    ] {
        assert!(page_text(SOURCE, &[data], b"a", FormatLimits::default()).is_err());
    }
    assert!(page_text(SOURCE, &[PAGES[1], PAGES[0]], b"a", FormatLimits::default()).is_err());
    assert!(
        page_text(
            SOURCE,
            PAGES,
            b"a",
            FormatLimits {
                max_output_bytes: good.len() - 1,
                ..FormatLimits::default()
            }
        )
        .is_err()
    );
}

#[test]
fn scoped_lookup_reuses_directory_and_metadata_but_cannot_reuse_permissions() {
    let (mut lib, text) = manual();
    let search = Search::pages(text, SearchLimits::default()).unwrap();
    let options = lib.view_options();
    let index = search.prepare(&mut lib, options, &allow).unwrap().pin;
    let single = search.find(&lib, index, "bolt", &allow).unwrap();
    let current = Cell::new(true);
    let auth = |r, a| {
        r == REV
            && (a == Access::View(index.recipe)
                || (a == Access::View(text.recipe) && current.get()))
    };
    let sums = search
        .with_index(&lib, index, &auth, |session| {
            let initial = session.stats();
            assert_eq!(initial.chunks, 1);
            assert!(initial.metadata_bytes > 0);
            let first = session.find("bolt")?;
            assert_eq!(first.locations, single.locations);
            assert_eq!(first.stats.chunks, 1);
            assert_eq!(session.stats(), single.stats);
            assert_eq!(session.find("bolt")?.stats.chunks, 0);
            let nested = session.find("clamp")?;
            assert_eq!(nested.locations, [Location::Page(2), Location::Page(5)]);
            assert_eq!(nested.stats.metadata_bytes, 0);
            assert_eq!(session.stats().metadata_bytes, initial.metadata_bytes);
            Ok(session.stats())
        })
        .unwrap();
    assert!(sums.backing_bytes() < 3 * single.stats.backing_bytes());
    for term in ["bolt", "absent"] {
        current.set(true);
        let result = search.with_index(&lib, index, &auth, |session| {
            session.find("bolt")?;
            current.set(false);
            session.find(term)
        });
        assert!(matches!(result, Err(Error::Denied)));
    }
    current.set(true);
    let expired = search.with_index(&lib, index, &auth, |session| {
        let got = session.find("bolt")?;
        current.set(false);
        Ok(got)
    });
    assert!(matches!(expired, Err(Error::Denied)));
}

#[test]
fn scoped_text_can_avoid_an_index_without_losing_live_grants() {
    let (lib, track, text) = captions();
    let search = Search::captions(text, &track, SearchLimits::default()).unwrap();
    let active = Cell::new(true);
    let grant = |r, a| r == REV && a == Access::View(text.recipe) && active.get();
    let initial = search.scan(&lib, "torque", &grant).unwrap();
    let got = search
        .with_text(&lib, &grant, |session| {
            assert_eq!(session.stats(), initial.stats);
            assert_eq!(session.find("torque")?.locations, initial.locations);
            assert!(session.find("absent")?.locations.is_empty());
            assert_eq!(session.find("TORQUE")?.stats.backing_bytes(), 0);
            Ok(session.find("ø10")?.locations)
        })
        .unwrap();
    assert_eq!(
        got,
        [Location::Interval {
            start_ms: 7760,
            end_ms: 14998
        }]
    );
    let denied = search.with_text(&lib, &grant, |session| {
        session.find("torque")?;
        active.set(false);
        session.find("absent")
    });
    assert!(matches!(denied, Err(Error::Denied)));
    active.set(true);
    let denied = search.with_text(&lib, &grant, |session| {
        let matched = session.find("torque")?;
        active.set(false);
        Ok(matched)
    });
    assert!(matches!(denied, Err(Error::Denied)));
}

#[path = "search/sorted.rs"]
mod sorted;

#[test]
fn lookup_memory_distinguishes_held_text_from_indexed_reads() {
    use compression_formats::search::Layout;
    let (mut lib, pin) = source(Engine::default());
    let long = "a ".repeat(32768);
    let text = page_text(
        SOURCE,
        &[
            Page {
                number: 1,
                text: &long,
            },
            Page {
                number: 2,
                text: "b",
            },
        ],
        b"release-5",
        FormatLimits::default(),
    )
    .unwrap()
    .prepare(&mut lib, pin, &allow)
    .unwrap()
    .pin;
    let search = Search::pages(text, SearchLimits::default()).unwrap();
    search
        .with_text(&lib, &allow, |session| {
            let capacity = session.buffers();
            assert!((65537..=text.output.len as usize).contains(&capacity.text_bytes));
            assert!(capacity.location_bytes >= 2 * size_of::<(Location, usize)>());
            assert_eq!(
                capacity.directory_bytes + capacity.table_bytes + capacity.frame_bytes,
                0
            );
            assert_eq!(session.find("b")?.locations, [Location::Page(2)]);
            assert_eq!(capacity, session.buffers());
            Ok(())
        })
        .unwrap();
    for layout in [Layout::Hashed, Layout::Sorted] {
        let search = Search::pages(text, SearchLimits::default())
            .unwrap()
            .with_layout(layout);
        let options = lib.view_options();
        let index = search.prepare(&mut lib, options, &allow).unwrap().pin;
        search
            .with_index(&lib, index, &allow, |session| {
                let start = session.buffers();
                assert_eq!(start.text_bytes + start.location_bytes, 0);
                assert!(start.directory_bytes > 0 && start.table_bytes > 0);
                assert_eq!(session.find("a")?.locations, [Location::Page(1)]);
                let after = session.buffers();
                assert_eq!(start.directory_bytes, after.directory_bytes);
                assert!(after.frame_bytes > 0);
                Ok(())
            })
            .unwrap();
    }
}
