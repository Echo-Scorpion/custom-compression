use custom_compression::library::*;
use custom_compression::{CodecId, Engine, Options, StreamOptions};
use std::io::Cursor;

const R: Revision = Revision {
    scope: Scope(18),
    item: 370,
    version: 4,
};
const JOB: Job = Job {
    scope: R.scope,
    id: 9,
    issued: 10,
    expires: 1000,
    generation: 13,
};
fn current(job: Job) -> Option<Current> {
    (job == JOB).then_some(Current {
        now: 12,
        generation: 13,
    })
}
fn allow(_: Revision, _: Access) -> bool {
    true
}
fn gate() -> JobGate<'static> {
    JobGate {
        current: &current,
        authorize: &allow,
    }
}
fn raw() -> StreamOptions {
    StreamOptions {
        block_size: 5,
        encoding: Options::require(CodecId::STORE),
    }
}
fn setup() -> (Library<MemoryStore>, Pin) {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(R, &b"planeplanechart"[..], Retention::default(), &allow)
        .unwrap()
        .pin;
    (lib, pin)
}

#[test]
fn pack_reopens_without_the_library_and_reuses_only_identical_chunks() {
    let (lib, pin) = setup();
    let mut bytes = Vec::new();
    let receipt = lib
        .export_to_staging(JOB, &[Selection::Original(pin)], raw(), gate(), &mut bytes)
        .unwrap();
    drop(lib);
    assert_eq!(receipt.stored_len, bytes.len() as u64);
    assert_eq!(receipt.blocks, 2);
    assert_eq!(receipt.references, 3);
    assert_eq!(receipt.logical_bytes, 15);
    let engine = Engine::default();
    let mut pack = engine
        .open_job(Cursor::new(bytes), receipt.root, gate())
        .unwrap();
    assert_eq!(pack.receipt().unwrap(), receipt);
    assert_eq!(
        pack.entries().unwrap(),
        &[JobEntry {
            revision: R,
            output: pin.original,
            view: None
        }]
    );
    let mut recovered = Vec::new();
    assert_eq!(
        pack.restore_to_staging(0, &mut recovered).unwrap().output,
        pin.original
    );
    assert_eq!(recovered, b"planeplanechart");
}

fn pack_one() -> (Vec<u8>, JobReceipt) {
    let (lib, pin) = setup();
    let mut bytes = Vec::new();
    let receipt = lib
        .export_to_staging(JOB, &[Selection::Original(pin)], raw(), gate(), &mut bytes)
        .unwrap();
    (bytes, receipt)
}

#[test]
fn damaged_bytes_outside_a_range_are_detected_at_full_verification() {
    let (mut bytes, receipt) = pack_one();
    let engine = Engine::default();
    let open = |bytes| {
        engine
            .open_job(Cursor::new(bytes), receipt.root, gate())
            .unwrap()
    };
    let mut pack = open(bytes.clone());
    assert_eq!(pack.verify().unwrap(), receipt);
    assert_eq!(pack.read_range(0, 3..13).unwrap().bytes, b"neplanecha");
    assert!(pack.read_range(0, 15..15).unwrap().bytes.is_empty());
    assert!(pack.read_range(0, 0..16).is_err());
    assert!(pack.read_range(1, 0..1).is_err());
    bytes[4 + 65 + 56] ^= 1;
    let mut pack = open(bytes);
    let first = pack.read_range(0, 0..5).unwrap();
    assert_eq!(first.bytes, b"plane");
    assert_eq!(first.chunks, 1);
    assert_eq!(first.stored_bytes, 65);
    assert!(pack.read_range(0, 9..11).is_err());
    assert!(pack.verify().is_err());
}

fn page(lib: &mut Library<MemoryStore>, pin: Pin) -> ViewPin {
    let spec = ViewSpec::new(
        ViewKind::DRAWING,
        Fidelity::Preview,
        b"page 1",
        b"viewer v2",
    )
    .with_quality(72);
    lib.prepare_view(
        pin,
        spec,
        custom_compression::Identity::of(b"view:chart"),
        &[Piece::Literal(b"view:"), Piece::Source(10..15)],
        &allow,
    )
    .unwrap()
    .pin
}

#[test]
fn view_only_pack_strips_adjacent_bytes_source_identity_and_site_dependencies() {
    let (mut lib, pin) = setup();
    let page = page(&mut lib, pin);
    let authorize = |r, a| {
        r == R
            && (a == Access::View(page.recipe)
                || a == Access::OfflineView {
                    job: 9,
                    recipe: page.recipe,
                })
    };
    let policy = JobGate {
        current: &current,
        authorize: &authorize,
    };
    let mut bytes = Vec::new();
    let receipt = lib
        .export_to_staging(JOB, &[Selection::View(page)], raw(), policy, &mut bytes)
        .unwrap();
    assert!(!bytes.windows(5).any(|s| s == b"plane"));
    assert!(
        !bytes
            .windows(32)
            .any(|s| s == pin.original.digest || s == pin.manifest)
    );
    let mut denied = Vec::new();
    assert!(
        lib.export_to_staging(JOB, &[Selection::Original(pin)], raw(), policy, &mut denied)
            .is_err()
    );
    assert!(denied.is_empty());
    drop(lib);
    let engine = Engine::default();
    let mut pack = engine
        .open_job(Cursor::new(bytes), receipt.root, policy)
        .unwrap();
    assert_eq!(
        pack.entries().unwrap()[0].view,
        Some(JobView {
            spec: page.spec,
            recipe: page.recipe
        })
    );
    let mut restored = Vec::new();
    assert_eq!(
        pack.restore_to_staging(0, &mut restored).unwrap().output,
        page.output
    );
    assert_eq!(restored, b"view:chart");
}

#[test]
fn canonical_entries_across_revisions_include_empty_items_and_shared_chunks() {
    let (mut lib, pin) = setup();
    let view = page(&mut lib, pin);
    let empty = lib
        .retain(
            Revision { version: 3, ..R },
            &[][..],
            Retention::default(),
            &allow,
        )
        .unwrap()
        .pin;
    let other = lib
        .retain(
            Revision { version: 5, ..R },
            &b"chart"[..],
            Retention::default(),
            &allow,
        )
        .unwrap()
        .pin;
    let ordered = [
        Selection::Original(empty),
        Selection::Original(pin),
        Selection::View(view),
        Selection::Original(other),
    ];
    let mut bytes = Vec::new();
    let receipt = lib
        .export_to_staging(JOB, &ordered, raw(), gate(), &mut bytes)
        .unwrap();
    assert_eq!(
        (
            receipt.entries,
            receipt.blocks,
            receipt.references,
            receipt.logical_bytes
        ),
        (4, 3, 6, 30)
    );
    let mut reverse = ordered;
    reverse.reverse();
    let mut duplicate = Vec::new();
    let repeated = lib
        .export_to_staging(JOB, &reverse, raw(), gate(), &mut duplicate)
        .unwrap();
    assert_eq!(repeated, receipt);
    assert_eq!(duplicate, bytes);
    let engine = Engine::default();
    let mut reader = engine
        .open_job(Cursor::new(duplicate), receipt.root, gate())
        .unwrap();
    assert_eq!(reader.verify().unwrap(), receipt);
    for (i, s) in [b"".as_slice(), b"planeplanechart", b"view:chart", b"chart"]
        .iter()
        .enumerate()
    {
        assert_eq!(reader.read_range(i, 0..s.len() as u64).unwrap().bytes, *s);
    }
}

#[test]
fn many_small_views_share_one_source_read_budget() {
    let (mut lib, pin) = setup();
    let make = |n: u64| {
        let spec = ViewSpec::new(
            ViewKind::TEXT,
            Fidelity::Derived,
            &n.to_le_bytes(),
            b"reader",
        );
        let id = custom_compression::Identity::of(&b"plane"[n as usize..n as usize + 1]);
        (spec, id, [Piece::Source(n..n + 1)])
    };
    let mut views = Vec::new();
    for n in 0..2 {
        let (spec, id, pieces) = make(n);
        views.push(Selection::View(
            lib.prepare_view(pin, spec, id, &pieces, &allow)
                .unwrap()
                .pin,
        ));
    }
    let engine = Engine::new(custom_compression::Limits {
        max_read_work: 15,
        ..Default::default()
    });
    let lib = Library::new(engine, lib.into_store());
    assert!(
        lib.export_to_staging(JOB, &views[..1], raw(), gate(), std::io::sink())
            .is_ok()
    );
    assert!(matches!(
        lib.export_to_staging(JOB, &views, raw(), gate(), std::io::sink()),
        Err(custom_compression::Error::Limit(_))
    ));
}

use custom_compression::{Error, Limits};
use std::cell::Cell;

struct Withdrawal<'a> {
    live: &'a Cell<bool>,
    on_flush: bool,
    delivered: usize,
}
impl std::io::Write for Withdrawal<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let n = data.len().min(2);
        self.delivered += n;
        if !self.on_flush {
            self.live.set(false)
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.live.set(false);
        Ok(())
    }
}

#[test]
fn expired_superseded_or_withdrawn_jobs_fail_even_after_open() {
    let (bytes, receipt) = pack_one();
    let engine = Engine::default();
    let state = Cell::new(current(JOB));
    let status = |_: Job| state.get();
    let policy = JobGate {
        current: &status,
        authorize: &allow,
    };
    let mut pack = engine
        .open_job(Cursor::new(&bytes), receipt.root, policy)
        .unwrap();
    for update in [
        None,
        Some(Current {
            now: 9,
            generation: 13,
        }),
        Some(Current {
            now: 1000,
            generation: 13,
        }),
        Some(Current {
            now: 99,
            generation: 14,
        }),
    ] {
        state.set(update);
        assert!(matches!(
            engine.open_job(Cursor::new(&bytes), receipt.root, policy),
            Err(Error::Denied)
        ));
        assert!(matches!(pack.entries(), Err(Error::Denied)));
        assert!(matches!(pack.verify(), Err(Error::Denied)));
        assert!(matches!(pack.read_range(0, 0..0), Err(Error::Denied)));
        assert!(matches!(
            pack.restore_to_staging(0, std::io::sink()),
            Err(Error::Denied)
        ));
    }
}

#[test]
fn a_partial_write_or_final_flush_can_revoke_both_directions() {
    let (lib, pin) = setup();
    let (bytes, receipt) = pack_one();
    let engine = Engine::default();
    for on_flush in [false, true] {
        let live = Cell::new(true);
        let status = |j: Job| current(j).filter(|_| live.get());
        let policy = JobGate {
            current: &status,
            authorize: &allow,
        };
        let mut stage = Withdrawal {
            live: &live,
            on_flush,
            delivered: 0,
        };
        assert!(matches!(
            lib.export_to_staging(JOB, &[Selection::Original(pin)], raw(), policy, &mut stage),
            Err(Error::Denied)
        ));
        assert_eq!(stage.delivered, if on_flush { bytes.len() } else { 2 });
        live.set(true);
        stage.delivered = 0;
        let mut pack = engine
            .open_job(Cursor::new(&bytes), receipt.root, policy)
            .unwrap();
        assert!(matches!(
            pack.restore_to_staging(0, &mut stage),
            Err(Error::Denied)
        ));
        assert_eq!(stage.delivered, if on_flush { 15 } else { 2 });
    }
}

#[test]
fn read_rights_do_not_authorize_export_and_all_entries_are_checked_before_staging() {
    let (mut lib, pin) = setup();
    let other = lib
        .retain(
            Revision {
                scope: Scope(42),
                ..R
            },
            &b"chart"[..],
            Retention::default(),
            &allow,
        )
        .unwrap()
        .pin;
    let page = page(&mut lib, pin);
    let original = Selection::Original(pin);
    let mut forged = page;
    forged.source.original.digest[0] ^= 1;
    for list in [
        &[original, Selection::Original(other)],
        &[original, original],
        &[original, Selection::View(forged)],
    ] {
        let mut out = Vec::new();
        assert!(
            lib.export_to_staging(JOB, list, raw(), gate(), &mut out)
                .is_err()
        );
        assert!(out.is_empty());
    }
    for permitted in [Access::Original, Access::OfflineOriginal { job: JOB.id }] {
        let mut out = Vec::new();
        let authorize = |_, a| a == permitted;
        let policy = JobGate {
            current: &current,
            authorize: &authorize,
        };
        assert!(matches!(
            lib.export_to_staging(JOB, &[original], raw(), policy, &mut out),
            Err(Error::Denied)
        ));
        assert!(out.is_empty());
    }
    let mut out = Vec::new();
    for encoding in [
        Options::require(CodecId(0x8003)),
        Options::default().with_dictionary([1; 32]),
        Options::default().with_transform(custom_compression::TransformId(0x8000)),
    ] {
        assert!(
            lib.export_to_staging(
                JOB,
                &[original],
                StreamOptions { encoding, ..raw() },
                gate(),
                &mut out
            )
            .is_err()
        );
        assert!(out.is_empty());
    }
}

#[test]
fn count_logical_length_storage_metadata_range_and_decode_work_are_independent() {
    let (bytes, r) = pack_one();
    for limits in [
        Limits {
            max_chunks: 2,
            ..Limits::default()
        },
        Limits {
            max_total_bytes: 14,
            ..Limits::default()
        },
        Limits {
            max_manifest_bytes: 395,
            ..Limits::default()
        },
        Limits {
            max_stored_bytes: r.stored_len - 1,
            ..Limits::default()
        },
    ] {
        let (lib, pin) = setup();
        let lib = Library::new(Engine::new(limits), lib.into_store());
        assert!(
            lib.export_to_staging(
                JOB,
                &[Selection::Original(pin)],
                raw(),
                gate(),
                std::io::sink()
            )
            .is_err()
        );
        assert!(
            Engine::new(limits)
                .open_job(Cursor::new(&bytes), r.root, gate())
                .is_err()
        );
    }
    let engine = Engine::new(Limits {
        max_range_bytes: 2,
        max_read_work: 5,
        ..Limits::default()
    });
    let mut pack = engine.open_job(Cursor::new(bytes), r.root, gate()).unwrap();
    assert_eq!(pack.read_range(0, 9..10).unwrap().bytes, b"e");
    assert!(matches!(pack.read_range(0, 9..11), Err(Error::Limit(_))));
    assert!(matches!(pack.read_range(0, 0..3), Err(Error::Limit(_))));
    pack.verify().unwrap();
}

const GOLDEN: &[u8] = include_bytes!("../vectors/plain.ccp");
const LONG: Job = Job {
    issued: 1577836800,
    expires: 4102444800,
    ..JOB
};
fn vector_gate() -> JobGate<'static> {
    let current = &|job| {
        (job == LONG).then_some(Current {
            now: 1700000000,
            generation: 13,
        })
    };
    JobGate {
        current,
        authorize: &allow,
    }
}

#[test]
fn independently_generated_golden_pack_round_trips_with_a_minimal_engine() {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(
            R,
            &b"abcabc"[..],
            Retention {
                boundary: Boundary::Fixed(3),
                encoding: raw().encoding,
                expected: None,
            },
            &allow,
        )
        .unwrap()
        .pin;
    let spec = ViewSpec::new(ViewKind::TEXT, Fidelity::Derived, b"first", b"demo");
    let page = lib
        .prepare_view(
            pin,
            spec,
            custom_compression::Identity::of(b"abc"),
            &[Piece::Source(0..3)],
            &allow,
        )
        .unwrap()
        .pin;
    let mut bytes = Vec::new();
    let r = lib
        .export_to_staging(
            LONG,
            &[Selection::Original(pin), Selection::View(page)],
            StreamOptions {
                block_size: 3,
                ..raw()
            },
            vector_gate(),
            &mut bytes,
        )
        .unwrap();
    assert_eq!(bytes, GOLDEN);
    let engine = Engine::default();
    let mut pack = engine
        .open_job(Cursor::new(GOLDEN), r.root, vector_gate())
        .unwrap();
    assert_eq!(pack.verify().unwrap(), r);
    assert_eq!(pack.read_range(1, 1..3).unwrap().bytes, b"bc");
}

fn resign(bytes: &mut [u8]) -> [u8; 32] {
    let end = bytes.len() - 36;
    let root = custom_compression::digest(&[&bytes[..4], &bytes[67..end], b"PEND"].concat());
    bytes[end..end + 32].copy_from_slice(&root);
    root
}

#[test]
fn truncated_substituted_and_even_resealed_nonsensical_catalogs_fail_closed() {
    let engine = Engine::default();
    let root = GOLDEN[GOLDEN.len() - 36..GOLDEN.len() - 4]
        .try_into()
        .unwrap();
    for cut in 0..GOLDEN.len() {
        assert!(
            engine
                .open_job(Cursor::new(&GOLDEN[..cut]), root, vector_gate())
                .is_err()
        );
    }
    for byte in 0..GOLDEN.len() {
        let mut damaged = GOLDEN.to_vec();
        damaged[byte] ^= 1;
        assert!(
            engine
                .open_job(Cursor::new(&damaged), root, vector_gate())
                .and_then(|mut r| r.verify())
                .is_err()
        );
    }
    for offset in [
        67, 71, 107, 147, 155, 255, 295, 299, 307, 347, 385, 386, 455, 463, 495, 499, 559, 563,
        567, 571,
    ] {
        let mut damaged = GOLDEN.to_vec();
        damaged[offset] ^= 0x80;
        let root = resign(&mut damaged);
        assert!(
            engine
                .open_job(Cursor::new(&damaged), root, vector_gate())
                .and_then(|mut r| r.verify())
                .is_err(),
            "offset {offset}"
        );
    }
}

#[cfg(feature = "zstd")]
#[test]
fn a_reopened_source_with_a_dictionary_exports_to_standard_blocks_without_it() {
    let mut engine = Engine::default();
    let dict = b"confidential rates and labor".repeat(64);
    let id = engine.add_dictionary(&dict).unwrap();
    let mut lib = Library::new(engine, MemoryStore::default());
    let original = b"material stock 54321, inventory 45.00".repeat(1024);
    let retained = lib
        .retain(
            R,
            &original[..],
            Retention {
                encoding: Options::require(CodecId::ZSTD)
                    .with_dictionary(id)
                    .with_transform(custom_compression::TransformId::DECIMAL_TEXT),
                ..Default::default()
            },
            &allow,
        )
        .unwrap();
    assert_eq!(retained.dictionary_bytes, dict.len() as u64);
    let lib = Library::new(Engine::default(), lib.into_store());
    for codec in [CodecId::STORE, CodecId::ZSTD] {
        let mut bytes = Vec::new();
        let receipt = lib
            .export_to_staging(
                JOB,
                &[Selection::Original(retained.pin)],
                StreamOptions {
                    encoding: Options::require(codec),
                    block_size: 4096,
                },
                gate(),
                &mut bytes,
            )
            .unwrap();
        assert!(!bytes.windows(32).any(|w| w == id));
        assert!(!bytes.windows(12).any(|w| w == b"confidential"));
        let engine = Engine::default();
        let mut pack = engine
            .open_job(Cursor::new(bytes), receipt.root, gate())
            .unwrap();
        let mut restored = Vec::new();
        pack.restore_to_staging(0, &mut restored).unwrap();
        assert_eq!(restored, original);
    }
}

#[test]
fn interrupted_pack_cannot_be_published_as_the_completed_job() {
    let (lib, pin) = setup();
    let (_, r) = pack_one();
    let mut dst = [0; 100];
    assert!(matches!(
        lib.export_to_staging(
            JOB,
            &[Selection::Original(pin)],
            raw(),
            gate(),
            &mut dst[..]
        ),
        Err(Error::Io(_))
    ));
    assert!(
        Engine::default()
            .open_job(Cursor::new(dst), r.root, gate())
            .is_err()
    );
    let control = custom_compression::Control::default();
    let engine = Engine::default().with_control(control.clone());
    let lib = Library::new(engine, lib.into_store());
    control.cancel();
    let mut dst = Vec::new();
    assert!(matches!(
        lib.export_to_staging(JOB, &[Selection::Original(pin)], raw(), gate(), &mut dst),
        Err(Error::Cancelled)
    ));
    assert!(dst.is_empty());
}

#[test]
fn portable_pins_bind_one_revision_or_view_and_require_external_trust() {
    let (mut lib, pin) = setup();
    let page = page(&mut lib, pin);
    for (choice, n) in [
        (Selection::Original(pin), 116),
        (Selection::View(page), 260),
    ] {
        let bytes = choice.to_bytes();
        assert_eq!(bytes.len(), n);
        let trusted = custom_compression::digest(&bytes);
        assert_eq!(Selection::from_bytes(&bytes, trusted).unwrap(), choice);
        for cut in 0..n {
            assert!(
                Selection::from_bytes(&bytes[..cut], custom_compression::digest(&bytes[..cut]))
                    .is_err()
            );
        }
        let mut altered = bytes.clone();
        altered[48] ^= 1;
        assert!(Selection::from_bytes(&altered, trusted).is_err());
        let mut extra = bytes;
        extra.push(0);
        assert!(Selection::from_bytes(&extra, custom_compression::digest(&extra)).is_err());
    }
}

#[test]
fn a_slow_partial_read_stops_requesting_bytes_as_soon_as_the_lease_is_revoked() {
    use std::io::{self, Read, Seek, SeekFrom};
    struct Slow<'a> {
        src: Cursor<Vec<u8>>,
        live: &'a Cell<bool>,
        partial: &'a Cell<bool>,
        fetched: &'a Cell<usize>,
    }
    impl Read for Slow<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            if !self.partial.get() {
                return self.src.read(bytes);
            }
            let n = bytes.len().min(2);
            let n = self.src.read(&mut bytes[..n])?;
            self.fetched.set(self.fetched.get() + n);
            self.live.set(false);
            Ok(n)
        }
    }
    impl Seek for Slow<'_> {
        fn seek(&mut self, how: SeekFrom) -> io::Result<u64> {
            self.src.seek(how)
        }
    }
    let (bytes, r) = pack_one();
    let (live, partial, fetched) = (Cell::new(true), Cell::new(false), Cell::new(0));
    let source = Slow {
        src: Cursor::new(bytes),
        live: &live,
        partial: &partial,
        fetched: &fetched,
    };
    let lease = |j| current(j).filter(|_| live.get());
    let engine = Engine::default();
    let mut reader = engine
        .open_job(
            source,
            r.root,
            JobGate {
                current: &lease,
                authorize: &allow,
            },
        )
        .unwrap();
    partial.set(true);
    let mut stage = Vec::new();
    assert!(matches!(
        reader.restore_to_staging(0, &mut stage),
        Err(Error::Denied)
    ));
    assert!(stage.is_empty());
    assert_eq!(fetched.get(), 2);
}

#[test]
fn gate_rechecks_after_slow_final_permission_decisions() {
    struct Flushed<'a>(&'a Cell<bool>);
    impl std::io::Write for Flushed<'_> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0.set(true);
            Ok(())
        }
    }
    let (lib, pin) = setup();
    let (bytes, r) = pack_one();
    let engine = Engine::default();
    let active = Cell::new(true);
    let flushed = Cell::new(false);
    let status = |j| current(j).filter(|_| active.get());
    for cancel_on in [Access::Original, Access::OfflineOriginal { job: JOB.id }] {
        let authorize = |_, a| {
            if flushed.get() && a == cancel_on {
                active.set(false)
            }
            true
        };
        let gate = JobGate {
            current: &status,
            authorize: &authorize,
        };
        active.set(true);
        flushed.set(false);
        assert!(matches!(
            lib.export_to_staging(
                JOB,
                &[Selection::Original(pin)],
                raw(),
                gate,
                Flushed(&flushed)
            ),
            Err(Error::Denied)
        ));
        if cancel_on != Access::Original {
            active.set(true);
            flushed.set(false);
            let mut reader = engine.open_job(Cursor::new(&bytes), r.root, gate).unwrap();
            assert!(matches!(
                reader.restore_to_staging(0, Flushed(&flushed)),
                Err(Error::Denied)
            ));
        }
    }
}

#[test]
fn impossible_exports_reserve_mandatory_metadata_before_touching_staging() {
    let (lib, pin) = setup();
    let mut store = lib.into_store();
    // One nonempty entry needs 192+4+40+112 metadata bytes, 4 magic
    // bytes, and at least one complete framed block.
    for limits in [
        Limits {
            max_manifest_bytes: 308,
            ..Limits::default()
        },
        Limits {
            max_stored_bytes: 411,
            ..Limits::default()
        },
        Limits {
            max_stored_bytes: 426,
            ..Limits::default()
        },
    ] {
        let lib = Library::new(Engine::new(limits), store);
        let mut out = Vec::new();
        let mode = StreamOptions {
            block_size: 15,
            ..raw()
        };
        assert!(matches!(
            lib.export_to_staging(JOB, &[Selection::Original(pin)], mode, gate(), &mut out),
            Err(Error::Limit(_))
        ));
        assert!(out.is_empty());
        store = lib.into_store();
    }
    let lib = Library::new(
        Engine::new(Limits {
            max_manifest_bytes: 348,
            max_stored_bytes: 427,
            ..Limits::default()
        }),
        store,
    );
    let mut bytes = Vec::new();
    lib.export_to_staging(
        JOB,
        &[Selection::Original(pin)],
        StreamOptions {
            block_size: 15,
            ..raw()
        },
        gate(),
        &mut bytes,
    )
    .unwrap();
    assert_eq!(bytes.len(), 427);
}

#[test]
fn a_consumer_can_seek_an_offline_entry_after_the_source_is_gone() {
    use std::io::{Read, Seek, SeekFrom};
    let (bytes, receipt) = pack_one();
    let engine = Engine::default();
    let mut pack = engine
        .open_job(Cursor::new(bytes), receipt.root, gate())
        .unwrap();
    assert!(pack.entry_file(1, 3).is_err());
    assert!(pack.entry_file(0, 0).is_err());
    let mut file = pack.entry_file(0, 3).unwrap();
    let mut dst = [0; 20];
    assert_eq!(file.read(&mut dst).unwrap(), 3);
    assert_eq!(&dst[..3], b"pla");
    assert_eq!(file.seek(SeekFrom::End(-5)).unwrap(), 10);
    file.read_exact(&mut dst[..5]).unwrap();
    assert_eq!(&dst[..5], b"chart");
    assert_eq!(file.read(&mut dst).unwrap(), 0);
    assert_eq!(file.seek(SeekFrom::Current(-7)).unwrap(), 8);
    file.read_exact(&mut dst[..4]).unwrap();
    assert_eq!(&dst[..4], b"nech");
    file.seek(SeekFrom::Start(u64::MAX)).unwrap();
    assert!(file.seek(SeekFrom::Current(1)).is_err());
    assert_eq!(file.read(&mut dst).unwrap(), 0);
    file.rewind().unwrap();
    let mut copy = Vec::new();
    file.read_to_end(&mut copy).unwrap();
    assert_eq!(copy, b"planeplanechart");
    assert_eq!(file.stats().output_bytes, 27);
    assert_eq!(pack.verify().unwrap(), receipt);
}

#[test]
fn a_revoked_entry_file_does_not_return_buffered_bytes_even_at_eof() {
    use std::cell::Cell;
    use std::io::{ErrorKind, Read, Seek, SeekFrom};
    let (bytes, receipt) = pack_one();
    let engine = Engine::default();
    let enabled = Cell::new(true);
    let generation = Cell::new(JOB.generation);
    let now = Cell::new(JOB.issued);
    let current = |job| {
        (job == JOB).then_some(Current {
            now: now.get(),
            generation: generation.get(),
        })
    };
    let check = |r, a| enabled.get() && r == R && a == Access::OfflineOriginal { job: JOB.id };
    let mut pack = engine
        .open_job(
            Cursor::new(bytes),
            receipt.root,
            JobGate {
                current: &current,
                authorize: &check,
            },
        )
        .unwrap();
    let mut file = pack.entry_file(0, 3).unwrap();
    let mut dst = [0; 2];
    file.read_exact(&mut dst).unwrap();
    assert_eq!(&dst, b"pl");
    let count = file.stats();
    enabled.set(false);
    assert_eq!(
        file.read(&mut dst).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(&dst, b"pl");
    assert_eq!(file.stats(), count);
    enabled.set(true);
    assert_eq!(file.stream_position().unwrap(), 2);
    file.read_exact(&mut dst).unwrap();
    assert_eq!(&dst, b"an");
    assert_eq!(
        file.stats().chunks,
        2,
        "revocation must discard prior bytes"
    );
    file.seek(SeekFrom::End(0)).unwrap();
    generation.set(JOB.generation + 1);
    assert_eq!(
        file.read(&mut dst).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    generation.set(JOB.generation);
    now.set(JOB.expires);
    assert_eq!(
        file.rewind().unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(
        file.read(&mut []).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
}

#[test]
fn repeated_seeks_reuse_only_one_verified_entry_block_within_the_cap() {
    use std::io::{Read, Seek, SeekFrom};
    let (bytes, receipt) = pack_one();
    let engine = Engine::default();
    let mut pack = engine
        .open_job(Cursor::new(bytes), receipt.root, gate())
        .unwrap();
    for (limit, reads) in [(0, 6u64), (4, 6), (5, 3), (900, 3)] {
        let mut file = pack.entry_file(0, 3).unwrap().with_buffer_limit(limit);
        for offset in [0, 1, 7, 11, 12, 0] {
            file.seek(SeekFrom::Start(offset)).unwrap();
            let mut dst = [99; 1];
            assert_eq!(file.read(&mut dst).unwrap(), 1);
            assert_eq!(dst[0], b"planeplanechart"[offset as usize]);
        }
        let stats = file.stats();
        assert_eq!(stats.output_bytes, 6);
        assert_eq!(stats.stored_bytes, 65 * reads);
        assert_eq!(stats.decoded_bytes, 5 * reads);
        assert_eq!(stats.chunks, reads);
    }
}

#[test]
fn an_entry_file_checks_all_of_one_read_before_copying_an_approved_view() {
    use custom_compression::{Control, Limits};
    use std::io::{Read, Seek};
    let (mut lib, pin) = setup();
    let page = page(&mut lib, pin);
    let mut bytes = Vec::new();
    let receipt = lib
        .export_to_staging(JOB, &[Selection::View(page)], raw(), gate(), &mut bytes)
        .unwrap();
    drop(lib);
    let permit = |revision, action| {
        revision == R
            && action
                == Access::OfflineView {
                    job: JOB.id,
                    recipe: page.recipe,
                }
    };
    let gate = JobGate {
        authorize: &permit,
        current: &current,
    };
    let mut damaged = bytes.clone();
    damaged[4 + 65 + 56] ^= 1;
    let control = Control::default();
    let engine = Engine::default().with_control(control.clone());
    let mut pack = engine
        .open_job(Cursor::new(damaged), receipt.root, gate)
        .unwrap();
    let mut file = pack.entry_file(0, 50).unwrap();
    let mut out = [9; 10];
    assert!(file.read(&mut out).is_err());
    assert_eq!(out, [9; 10]);
    assert_eq!(file.stream_position().unwrap(), 0);
    file.read_exact(&mut out[..5]).unwrap();
    assert_eq!(&out[..5], b"view:");
    file.rewind().unwrap();
    control.cancel();
    assert!(file.read(&mut out).is_err());
    assert_eq!(
        file.stream_position().unwrap_err().kind(),
        std::io::ErrorKind::Other
    );
    let denied = Engine::new(Limits {
        max_read_work: 4,
        ..Limits::default()
    });
    let mut pack = denied
        .open_job(Cursor::new(bytes.clone()), receipt.root, gate)
        .unwrap();
    assert!(pack.entry_file(0, 2).unwrap().read(&mut out).is_err());
    let tight = Engine::new(Limits {
        max_read_work: 5,
        max_range_bytes: 2,
        ..Limits::default()
    });
    let mut pack = tight
        .open_job(Cursor::new(bytes), receipt.root, gate)
        .unwrap();
    let mut file = pack.entry_file(0, 10).unwrap();
    assert_eq!(file.read(&mut out).unwrap(), 2);
    assert_eq!(&out[..2], b"vi");
}

#[test]
fn a_fixed_entry_plan_matches_the_simple_portable_export() {
    let (mut lib, pin) = setup();
    let view = page(&mut lib, pin);
    let selections = [Selection::View(view), Selection::Original(pin)];
    let mut baseline = Vec::new();
    let expected = lib
        .export_to_staging(JOB, &selections, raw(), gate(), &mut baseline)
        .unwrap();
    let list = selections.map(|selection| JobItem::new(selection, raw()));
    let mut planned = Vec::new();
    let receipt = lib
        .export_plan_to_staging(JOB, &list, gate(), &mut planned)
        .unwrap();
    assert_eq!(receipt, expected);
    assert_eq!(planned, baseline);
}

#[test]
fn cuts_follow_approved_output_offsets_and_can_reuse_a_chunk_in_a_different_entry() {
    let (mut lib, pin) = setup();
    let view = page(&mut lib, pin);
    let mut plan = [
        JobItem::new(Selection::View(view), raw()).with_ends(&[2, 5, 10]),
        JobItem::new(Selection::Original(pin), raw()),
    ];
    let mut data = vec![];
    let receipt = lib
        .export_plan_to_staging(JOB, &plan, gate(), &mut data)
        .unwrap();
    assert_eq!((receipt.blocks, receipt.references), (4, 6));
    plan.reverse();
    let mut second = vec![];
    assert_eq!(
        lib.export_plan_to_staging(JOB, &plan, gate(), &mut second)
            .unwrap(),
        receipt
    );
    assert_eq!(data, second);
    drop(lib);
    let engine = Engine::default();
    let mut reader = engine
        .open_job(Cursor::new(data), receipt.root, gate())
        .unwrap();
    assert_eq!(reader.verify().unwrap(), receipt);
    let range = reader.read_range(1, 1..3).unwrap();
    assert_eq!(range.bytes, b"ie");
    assert_eq!(range.stored_bytes, 2 * 60 + 5);
    let mut view = vec![];
    reader.restore_to_staging(1, &mut view).unwrap();
    assert_eq!(view, b"view:chart");
}

#[cfg(feature = "lz4")]
fn pair() -> (Library<MemoryStore>, [Pin; 2]) {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pins = [
        R,
        Revision {
            item: R.item + 1,
            ..R
        },
    ]
    .map(|r| {
        lib.retain(r, &b"planeplanechart"[..], Retention::default(), &allow)
            .unwrap()
            .pin
    });
    (lib, pins)
}

#[cfg(feature = "lz4")]
#[test]
fn equal_bytes_cannot_override_a_required_method() {
    let (lib, [first, second]) = pair();
    let mode = |pin, id| {
        JobItem::new(
            Selection::Original(pin),
            StreamOptions {
                block_size: 15,
                encoding: Options::require(id),
            },
        )
    };
    let list = [mode(first, CodecId::STORE), mode(second, CodecId::LZ4)];
    let mut data = vec![];
    let receipt = lib
        .export_plan_to_staging(JOB, &list, gate(), &mut data)
        .unwrap();
    assert_eq!((receipt.blocks, receipt.references), (2, 2));
    let method = |start: usize| u16::from_le_bytes(data[start + 4..start + 6].try_into().unwrap());
    assert_eq!(method(4), CodecId::STORE.0);
    assert_eq!(method(4 + 60 + 15), CodecId::LZ4.0);
    drop(lib);
    let engine = Engine::default();
    let mut reader = engine
        .open_job(Cursor::new(data), receipt.root, gate())
        .unwrap();
    assert_eq!(reader.verify().unwrap(), receipt);
}

#[cfg(feature = "lz4")]
#[test]
fn a_fallback_matching_existing_storage_fits_the_exact_frame_and_metadata_budgets() {
    use custom_compression::Limits;
    let (lib, [first, second]) = pair();
    let mut store = lib.into_store();
    let mut requested = raw();
    requested.block_size = 15;
    let list = [
        JobItem::new(Selection::Original(first), requested),
        JobItem::new(
            Selection::Original(second),
            StreamOptions {
                encoding: Options::prefer(CodecId::LZ4),
                ..requested
            },
        ),
    ];
    for limits in [
        Limits::default(),
        Limits {
            max_stored_bytes: 623,
            max_manifest_bytes: 544,
            max_chunks: 2,
            ..Limits::default()
        },
    ] {
        let lib = Library::new(Engine::new(limits), store);
        let mut data = vec![];
        let receipt = lib
            .export_plan_to_staging(JOB, &list, gate(), &mut data)
            .unwrap();
        assert_eq!(
            (receipt.stored_len, receipt.blocks, receipt.references),
            (623, 1, 2)
        );
        let engine = Engine::new(limits);
        let mut pack = engine
            .open_job(Cursor::new(data), receipt.root, gate())
            .unwrap();
        assert_eq!(pack.verify().unwrap(), receipt);
        store = lib.into_store();
    }
}

#[test]
fn a_plan_rejects_out_of_bounds_or_incompatible_parts_before_writing() {
    let (mut lib, pin) = setup();
    let view = page(&mut lib, pin);
    let original = JobItem::new(Selection::Original(pin), raw());
    let selected = JobItem::new(Selection::View(view), raw());
    let mut output = vec![];
    for bad in [
        &[][..],
        &[0, 5, 10],
        &[5, 5, 10],
        &[4, 3, 10],
        &[5, 9],
        &[4, 10],
        &[1, 2, 6, 11],
        &[u64::MAX, 10],
    ] {
        let list = [original, selected.with_ends(bad)];
        assert!(
            lib.export_plan_to_staging(JOB, &list, gate(), &mut output)
                .is_err()
        );
        assert!(output.is_empty());
    }
    let mut forged = view;
    forged.source.manifest[0] ^= 1;
    let mut foreign = pin;
    foreign.revision.scope = Scope(R.scope.0 + 100);
    for bad in [
        original.with_ends(&[5, 10, 15]),
        JobItem::new(Selection::Original(foreign), raw()),
        JobItem::new(Selection::View(forged), raw()),
        JobItem::new(
            Selection::View(view),
            StreamOptions {
                block_size: 0,
                ..raw()
            },
        ),
        JobItem::new(
            Selection::View(view),
            StreamOptions {
                encoding: Options::default().with_dictionary([0; 32]),
                ..raw()
            },
        ),
        JobItem::new(
            Selection::View(view),
            StreamOptions {
                encoding: Options::require(CodecId(0x8000)),
                ..raw()
            },
        ),
    ] {
        assert!(
            lib.export_plan_to_staging(JOB, &[original, bad], gate(), &mut output)
                .is_err()
        );
        assert!(output.is_empty());
    }
    let permitted = JobGate {
        current: &current,
        authorize: &|_, a| !matches!(a, Access::OfflineView { .. }),
    };
    assert!(matches!(
        lib.export_plan_to_staging(JOB, &[original, selected], permitted, &mut output),
        Err(Error::Denied)
    ));
    assert!(output.is_empty());
}

#[test]
fn view_boundaries_can_cross_literal_and_source_joins_without_exposing_neighboring_bytes() {
    let (mut lib, pin) = setup();
    let view = page(&mut lib, pin);
    let empty = lib
        .retain(
            Revision {
                item: R.item + 1,
                ..R
            },
            &[][..],
            Retention::default(),
            &allow,
        )
        .unwrap()
        .pin;
    let list = [
        JobItem::new(Selection::View(view), raw()).with_ends(&[3, 8, 10]),
        JobItem::new(Selection::Original(empty), raw()).with_ends(&[]),
    ];
    let mut data = vec![];
    let receipt = lib
        .export_plan_to_staging(JOB, &list, gate(), &mut data)
        .unwrap();
    assert_eq!(
        (receipt.entries, receipt.references, receipt.logical_bytes),
        (2, 3, 10)
    );
    assert!(!data.windows(5).any(|w| w == b"plane"));
    assert!(data.windows(5).any(|w| w == b"w:cha"));
    assert!(
        !data
            .windows(32)
            .any(|w| w == pin.original.digest || w == pin.manifest)
    );
    let engine = Engine::default();
    let mut pack = engine
        .open_job(Cursor::new(&data), receipt.root, gate())
        .unwrap();
    let part = pack.read_range(0, 3..8).unwrap();
    assert_eq!(part.bytes, b"w:cha");
    assert_eq!(part.chunks, 1);
    assert!(pack.read_range(1, 0..0).unwrap().bytes.is_empty());
    assert_eq!(pack.verify().unwrap(), receipt);

    let mut store = lib.into_store();
    for limits in [
        Limits {
            max_chunks: 2,
            ..Limits::default()
        },
        Limits {
            max_total_bytes: 9,
            ..Limits::default()
        },
        Limits {
            max_read_work: 4,
            ..Limits::default()
        },
        Limits {
            max_manifest_bytes: 507,
            ..Limits::default()
        },
        Limits {
            max_stored_bytes: receipt.stored_len - 1,
            ..Limits::default()
        },
    ] {
        let lib = Library::new(Engine::new(limits), store);
        assert!(
            lib.export_plan_to_staging(JOB, &list, gate(), std::io::sink())
                .is_err()
        );
        store = lib.into_store();
    }
    let control = custom_compression::Control::default();
    let lib = Library::new(Engine::default().with_control(control.clone()), store);
    control.cancel();
    let mut output = Vec::new();
    assert!(
        lib.export_plan_to_staging(JOB, &list, gate(), &mut output)
            .is_err()
    );
    assert!(output.is_empty());
}

#[cfg(feature = "lz4")]
#[test]
fn a_first_lz4_trial_and_its_reused_fallback_can_fit_the_last_storage_byte() {
    let (lib, [first, second]) = pair();
    let limits = Limits {
        max_stored_bytes: 623,
        max_manifest_bytes: 544,
        max_chunks: 2,
        ..Limits::default()
    };
    let lib = Library::new(Engine::new(limits), lib.into_store());
    let list = [
        JobItem::new(
            Selection::Original(first),
            StreamOptions {
                block_size: 15,
                encoding: Options::prefer(CodecId::LZ4),
            },
        ),
        JobItem::new(
            Selection::Original(second),
            StreamOptions {
                block_size: 15,
                ..raw()
            },
        ),
    ];
    let mut data = vec![];
    let receipt = lib
        .export_plan_to_staging(JOB, &list, gate(), &mut data)
        .unwrap();
    assert_eq!(
        (receipt.stored_len, receipt.blocks, receipt.references),
        (623, 1, 2)
    );
    let engine = Engine::new(limits);
    let mut pack = engine
        .open_job(Cursor::new(data), receipt.root, gate())
        .unwrap();
    assert_eq!(pack.verify().unwrap(), receipt);
}

#[cfg(feature = "lz4")]
#[test]
fn a_new_required_codec_must_fit_metadata_before_trying_the_encoder() {
    let (lib, [first, second]) = pair();
    let lib = Library::new(
        Engine::new(Limits {
            max_manifest_bytes: 544,
            max_encoded_block: 75,
            ..Limits::default()
        }),
        lib.into_store(),
    );
    let list = [
        JobItem::new(
            Selection::Original(first),
            StreamOptions {
                block_size: 15,
                ..raw()
            },
        ),
        JobItem::new(
            Selection::Original(second),
            StreamOptions {
                block_size: 15,
                encoding: Options::require(CodecId::LZ4),
            },
        ),
    ];
    let mut out = vec![];
    assert!(matches!(
        lib.export_plan_to_staging(JOB, &list, gate(), &mut out),
        Err(Error::Limit("job size"))
    ));
    assert!(out.len() <= 4 + 75);
}

#[path = "jobs/cache.rs"]
mod cache;

#[path = "jobs/resume.rs"]
mod resume;

#[test]
fn complete_entry_identity_is_required_even_for_one_verified_block() {
    // The independently produced fixture uses the same "abc" frame twice
    // for the original and once for the selected view. Change only its
    // catalog output identity and supply the corresponding external root.
    let engine = Engine::default();
    for (index, digest_at) in [(1, 463), (0, 263)] {
        let mut bytes = GOLDEN.to_vec();
        bytes[digest_at] ^= 1;
        let root = resign(&mut bytes);
        let mut pack = engine
            .open_job(Cursor::new(&bytes), root, vector_gate())
            .unwrap();
        assert_eq!(pack.read_range(index, 0..3).unwrap().bytes, b"abc");
        let mut sink = Vec::new();
        assert!(matches!(
            pack.restore_to_staging(index, &mut sink),
            Err(Error::Integrity)
        ));
        if index == 1 {
            assert!(
                sink.is_empty(),
                "the only frame already has a checked identity"
            );
        }
        assert!(matches!(pack.verify(), Err(Error::Integrity)));
        pack.restore_to_staging(1 - index, std::io::sink()).unwrap();
    }
}

#[test]
fn an_empty_entry_still_requires_the_empty_output_identity() {
    let engine = Engine::default();
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(R, &[][..], Retention::default(), &allow)
        .unwrap()
        .pin;
    let mut bytes = vec![];
    let receipt = lib
        .export_to_staging(JOB, &[Selection::Original(pin)], raw(), gate(), &mut bytes)
        .unwrap();
    assert_eq!(receipt.references, 0);
    engine
        .open_job(Cursor::new(&bytes), receipt.root, gate())
        .unwrap()
        .verify()
        .unwrap();
    bytes[4 + 156] ^= 1;
    let end = bytes.len() - 36;
    let root = custom_compression::digest(&[&bytes[..end], b"PEND"].concat());
    bytes[end..end + 32].copy_from_slice(&root);
    let mut job = engine.open_job(Cursor::new(&bytes), root, gate()).unwrap();
    assert!(matches!(job.verify(), Err(Error::Integrity)));
}
