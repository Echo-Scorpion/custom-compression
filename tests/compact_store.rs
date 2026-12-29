use custom_compression::library::*;
use custom_compression::{CodecId, Engine, Error, Options};
use std::io::Cursor;

const REV: Revision = Revision {
    scope: Scope(33),
    item: 810,
    version: 21,
};
fn allow(revision: Revision, _: Access) -> bool {
    revision == REV
}

fn retained(data: &[u8], size: usize) -> (Library<MemoryStore>, Pin) {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let plan = Retention {
        boundary: Boundary::Fixed(size),
        encoding: Options::require(CodecId::STORE),
        ..Retention::default()
    };
    let pin = lib.retain(REV, data, plan, &allow).unwrap().pin;
    (lib, pin)
}

#[test]
fn a_single_file_holds_each_frame_once_and_preserves_live_grants() {
    let data = b"abcabcXYZabc";
    let (original, pin) = retained(data, 3);
    let caps = CompactLimits::default();
    let mut file = Cursor::new(Vec::new());
    let layout = original
        .reader(pin, &allow)
        .stage_compact(&mut file, &[], caps)
        .unwrap();
    assert_eq!(layout.binding.pin, pin);
    assert_eq!(layout.objects, 2);
    // 16-byte prefix, CMR1 with four records, two distinct 63-byte frames.
    assert_eq!(layout.directory_bytes, 16 + 92 + 4 * 40);
    assert_eq!(layout.file_bytes, 16 + 92 + 4 * 40 + 2 * 63);
    assert_eq!(layout.file_bytes as usize, file.get_ref().len());
    let engine = Engine::default();
    let backend = CompactStore::open(&engine, layout.binding, file, caps).unwrap();
    assert!(backend.table_capacity_bytes() >= layout.directory_bytes);
    original
        .into_store()
        .scan(REV.scope, &mut |key, n| {
            let cap = n as usize;
            assert!(matches!(backend.get(key, cap - 1), Err(Error::Limit(_))));
            assert_eq!(backend.get(key, cap)?.len(), cap);
            Ok(())
        })
        .unwrap();
    let lib = Library::new(engine, backend);
    let grant = |r, a| r == REV && a == Access::Range { start: 4, end: 8 };
    let reader = lib.reader(pin, &grant);
    assert_eq!(reader.read_range(4..8).unwrap().bytes, b"bcXY");
    assert!(matches!(reader.read_range(3..8), Err(Error::Denied)));
    assert!(matches!(reader.restore(), Err(Error::Denied)));
    assert_eq!(lib.reader(pin, &allow).restore().unwrap().as_ref(), data);
}

#[cfg(feature = "zstd")]
#[test]
fn a_preloaded_dictionary_cannot_mask_a_missing_dependency() {
    use custom_compression::{Identity, TransformId};
    let mut engine = Engine::default();
    let dict = b"shipment inventory lot location material size".repeat(48);
    let id = engine.add_dictionary(&dict).unwrap();
    let mut lib = Library::new(engine.clone(), MemoryStore::default());
    let data = &dict[..1024];
    let plan = Retention {
        boundary: Boundary::Fixed(256),
        ..Retention::default()
    };
    let pin = lib
        .retain_with(REV, data, plan, &allow, |chunk| {
            Ok(if chunk.index == 1 {
                Options::require(CodecId::STORE).with_transform(TransformId::SHUFFLE16)
            } else {
                Options::require(CodecId::ZSTD).with_dictionary(id)
            })
        })
        .unwrap()
        .pin;
    let caps = CompactLimits::default();
    let mut file = Cursor::new(Vec::new());
    let layout = lib
        .reader(pin, &allow)
        .stage_compact(&mut file, &[], caps)
        .unwrap();
    assert_eq!(
        &file.get_ref()[layout.directory_bytes..][..dict.len()],
        &dict
    );
    let fresh = Engine::default();
    let backend = CompactStore::open(&fresh, layout.binding, &mut file, caps).unwrap();
    let next = Library::new(fresh, backend);
    let reader = next.reader(pin, &allow);
    assert_eq!(reader.restore().unwrap().as_ref(), data);
    let out = reader.read_range(15..970).unwrap();
    assert_eq!(out.bytes, data[15..970]);
    assert_eq!(out.dependency_bytes, dict.len() as u64);

    let mut input = lib.into_store();
    input
        .remove_matching(Key::Dictionary(REV.scope, id), Identity::of(&dict))
        .unwrap();
    let incomplete = Library::new(engine, input);
    let mut dest = Cursor::new(Vec::new());
    assert!(matches!(
        incomplete
            .reader(pin, &allow)
            .stage_compact(&mut dest, &[], caps),
        Err(Error::Missing)
    ));
}

fn pages(lib: &mut Library<MemoryStore>, pin: Pin) -> [ViewPin; 3] {
    let mut options = lib.view_options();
    options.encoding = Options::require(CodecId::STORE);
    [b'1', b'2', b'3'].map(|n| {
        lib.prepare_view_with(
            pin,
            ViewSpec::new(ViewKind::PAGE, Fidelity::Derived, &[n], b"synthetic"),
            custom_compression::Identity::of(b"[ABCDcdefg]"),
            &[
                Piece::Literal(b"["),
                Piece::Literal(b"ABCD"),
                Piece::Source(6..11),
                Piece::Literal(b"]"),
            ],
            options,
            &allow,
        )
        .unwrap()
        .pin
    })
}

#[test]
fn two_views_keep_independent_pins_and_share_literal_and_original_frames() {
    use std::cell::Cell;
    let (mut lib, pin) = retained(b"ABCDabcdefgh", 4);
    let [page1, page2, other] = pages(&mut lib, pin);
    let caps = CompactLimits::default();
    let mut file = Cursor::new(Vec::new());
    let both = [page2, page1];
    let receipt = lib
        .reader(pin, &allow)
        .stage_compact(&mut file, &both, caps)
        .unwrap();
    // Three originals, the brackets, one frame stored once for both roles.
    assert_eq!(receipt.objects, 5);
    assert_eq!(
        receipt.file_bytes - receipt.directory_bytes as u64,
        3 * 64 + 2 * 61
    );
    let engine = Engine::default();
    let backend = CompactStore::open(&engine, receipt.binding, file, caps).unwrap();
    let prior = lib.into_store();
    prior
        .scan(REV.scope, &mut |key, n| {
            if key == Key::Recipe(REV.scope, other.recipe) {
                assert!(matches!(backend.get(key, n as usize), Err(Error::Missing)));
            } else {
                assert_eq!(backend.get(key, n as usize)?, prior.get(key, n as usize)?);
            }
            Ok(())
        })
        .unwrap();
    let lib = Library::new(engine, backend);
    let active = Cell::new(true);
    let only = |r, a| active.get() && r == REV && a == Access::View(page1.recipe);
    let reader = lib.reader(pin, &only);
    assert_eq!(reader.view(page1).unwrap().as_ref(), b"[ABCDcdefg]");
    assert!(matches!(reader.view(page2), Err(Error::Denied)));
    assert!(matches!(reader.restore(), Err(Error::Denied)));
    let mut handle = reader
        .into_view_file(page1, Session::new(1024, 16), 64)
        .unwrap();
    assert_eq!(handle.read_range(3..10).unwrap().bytes, b"CDcdefg");
    active.set(false);
    assert!(matches!(handle.read_range(3..10), Err(Error::Denied)));
    assert_eq!(
        lib.reader(pin, &allow).view(page2).unwrap().as_ref(),
        b"[ABCDcdefg]"
    );
    assert!(matches!(
        lib.reader(pin, &allow).view(other),
        Err(Error::Missing)
    ));
}

#[test]
fn staging_charges_both_input_roles_and_every_decoded_output() {
    let (mut lib, pin) = retained(b"ABCDabcdefgh", 4);
    let [first, second, _] = pages(&mut lib, pin);
    let reader = lib.reader(pin, &allow);
    let stage = |caps| reader.stage_compact(&mut Cursor::new(Vec::new()), &[first, second], caps);
    // 16 + 212 + 2 * (4 + 232 + 3 * 41 + 17) in the directory.
    // Three original frames and two literal-only frames. The literal
    // "ABCD" is checked separately on input even though stored only once.
    let directory = 16 + 212 + 2 * (4 + 232 + 3 * 41 + 17);
    let file = directory as u64 + 3 * 64 + 2 * 61;
    let bounds = CompactLimits {
        max_views: 2,
        max_view_bytes: 22,
        max_decoded_bytes: 12 + 2 * (1 + 4 + 8 + 1),
        max_input_bytes: file - 16 - 8 + 64,
        max_directory_bytes: directory,
        max_file_bytes: file,
        ..CompactLimits::default()
    };
    let receipt = stage(bounds).unwrap();
    assert_eq!(receipt.file_bytes, file);
    assert_eq!(receipt.directory_bytes, directory);
    assert_eq!(receipt.input_bytes, bounds.max_input_bytes);
    assert_eq!(receipt.view_bytes, 22);
    assert_eq!(receipt.decoded_bytes, 40);
    for caps in [
        CompactLimits {
            max_views: 1,
            ..bounds
        },
        CompactLimits {
            max_view_bytes: 21,
            ..bounds
        },
        CompactLimits {
            max_decoded_bytes: 39,
            ..bounds
        },
        CompactLimits {
            max_decoded_bytes: 11,
            ..bounds
        },
        CompactLimits {
            max_input_bytes: bounds.max_input_bytes - 1,
            ..bounds
        },
        CompactLimits {
            max_input_bytes: 0,
            ..bounds
        },
        CompactLimits {
            max_directory_bytes: directory - 1,
            ..bounds
        },
        CompactLimits {
            max_table_bytes: directory,
            ..bounds
        },
        CompactLimits {
            max_file_bytes: file - 1,
            ..bounds
        },
    ] {
        assert!(matches!(stage(caps), Err(Error::Limit(_))), "{caps:?}");
    }
}

#[test]
fn selective_success_does_not_certify_unread_blocks_or_unselected_view_data() {
    let (mut lib, pin) = retained(b"ABCDabcdefgh", 4);
    let [page, _, _] = pages(&mut lib, pin);
    let caps = CompactLimits::default();
    let mut file = Cursor::new(Vec::new());
    let receipt = lib
        .reader(pin, &allow)
        .stage_compact(&mut file, &[page], caps)
        .unwrap();
    let bytes = file.into_inner();
    let engine = Engine::default();
    let mount =
        |b: Vec<u8>| CompactStore::open(&engine, receipt.binding, Cursor::new(b), caps).unwrap();
    assert_eq!(
        mount(bytes.clone()).verify_storage().unwrap(),
        receipt.file_bytes
    );

    // Both the final original frame and a view-only literal lie outside 0..4.
    for (index, original_ok) in [
        (receipt.directory_bytes + 3 * 64 - 1, false),
        (bytes.len() - 1, true),
    ] {
        let mut damaged = bytes.clone();
        damaged[index] ^= 1;
        let lib = Library::new(engine.clone(), mount(damaged));
        let reader = lib.reader(pin, &allow);
        assert_eq!(reader.read_range(0..4).unwrap().bytes, b"ABCD");
        assert_eq!(reader.restore().is_ok(), original_ok);
        assert!(matches!(reader.view(page), Err(Error::Integrity)));
        assert!(matches!(
            lib.into_store().verify_storage(),
            Err(Error::Integrity)
        ));
    }
}

#[test]
fn stale_selection_or_duplicate_recipe_is_rejected_before_copying_payloads() {
    let (mut lib, pin) = retained(b"ABCDabcdefgh", 4);
    let [first, second, _] = pages(&mut lib, pin);
    let mut changed = first;
    changed.output.digest[9] ^= 1;
    let wrong_request = ViewPin {
        spec: second.spec,
        ..first
    };
    let other_source = ViewPin {
        source: Pin {
            manifest: [0; 32],
            ..pin
        },
        ..first
    };
    let caps = CompactLimits::default();
    let reader = lib.reader(pin, &allow);
    for views in [
        [second, changed],
        [second, wrong_request],
        [second, other_source],
        [first, first],
    ] {
        let mut file = Cursor::new(Vec::new());
        assert!(reader.stage_compact(&mut file, &views, caps).is_err());
        assert!(
            file.get_ref().is_empty(),
            "stale selection triggered file copy"
        );
    }
    let mut occupied = Cursor::new(b"must not change".to_vec());
    assert!(matches!(
        reader.stage_compact(&mut occupied, &[first], caps),
        Err(Error::Conflict)
    ));
    assert_eq!(occupied.get_ref(), b"must not change");
}

#[test]
fn writer_matches_independent_repeated_frame_and_view_vectors() {
    use custom_compression::{Identity, digest};
    let rev = Revision {
        scope: Scope(18),
        item: 370,
        version: 4,
    };
    let grant = |r, _| r == rev;
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let encoding = Options::require(CodecId::STORE);
    let plan = Retention {
        boundary: Boundary::Fixed(3),
        encoding,
        ..Retention::default()
    };
    let pin = lib.retain(rev, &b"abcabc"[..], plan, &grant).unwrap().pin;
    let mut options = lib.view_options();
    options.encoding = encoding;
    let view = lib
        .prepare_view_with(
            pin,
            ViewSpec::new(ViewKind::TEXT, Fidelity::Derived, b"first", b"demo"),
            Identity::of(b"bcabc"),
            &[Piece::Source(1..3), Piece::Literal(b"abc")],
            options,
            &grant,
        )
        .unwrap()
        .pin;
    let mut file = Cursor::new(Vec::new());
    let caps = CompactLimits::default();
    let receipt = lib
        .reader(pin, &grant)
        .stage_compact(&mut file, &[view], caps)
        .unwrap();
    let bytes = file.into_inner();
    assert_eq!(
        Selection::Original(pin).to_bytes(),
        include_bytes!("../vectors/plain.cpn")
    );
    assert_eq!(
        Selection::View(view).to_bytes(),
        include_bytes!("../vectors/plain.cvp")
    );
    assert_eq!(bytes, include_bytes!("../vectors/plain.ccl"));
    assert_eq!(receipt.binding.directory, digest(&bytes[..482]));
    assert_eq!(receipt.objects, 1);
    let engine = Engine::default();
    let reject = |b: &[u8], binding| {
        assert!(CompactStore::open(&engine, binding, Cursor::new(b), caps).is_err())
    };
    for end in 0..bytes.len() {
        reject(&bytes[..end], receipt.binding);
    }
    let mut extended = bytes.clone();
    extended.push(0);
    reject(&extended, receipt.binding);
    let mut stale = receipt.binding;
    stale.pin.revision.scope = Scope(33);
    reject(&bytes, stale);
    for i in 0..482 {
        let mut damaged = bytes.clone();
        damaged[i] ^= 1;
        reject(&damaged, receipt.binding);
    }
    // A directory digest does not excuse impossible sizes, bad tags,
    // inconsistent counts or a recipe attached to the wrong source.
    for i in [0, 4, 8, 12, 16, 188, 192, 196, 308 + 3, 420, 424, 441] {
        let mut damaged = bytes.clone();
        damaged[i] ^= 0xff;
        reject(
            &damaged,
            CompactBinding {
                pin,
                directory: digest(&damaged[..482]),
            },
        );
    }
}

#[test]
fn staging_revocation_during_readback_cannot_publish_a_receipt() {
    use custom_compression::Control;
    use std::{
        cell::Cell,
        io::{self, Read, Seek, SeekFrom, Write},
    };

    struct Destination<'a> {
        file: Cursor<Vec<u8>>,
        on_flush: &'a dyn Fn(&mut Vec<u8>),
    }
    impl Read for Destination<'_> {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            self.file.read(dst)
        }
    }
    impl Seek for Destination<'_> {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            self.file.seek(from)
        }
    }
    impl Write for Destination<'_> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.file.write(&data[..data.len().min(17)])
        }
        fn flush(&mut self) -> io::Result<()> {
            (self.on_flush)(self.file.get_mut());
            Ok(())
        }
    }
    let (mut lib, pin) = retained(b"ABCDabcdefgh", 4);
    let [first, second, _] = pages(&mut lib, pin);
    let control = Control::default();
    let engine = Engine::default().with_control(control.clone());
    let lib = Library::new(engine, lib.into_store());
    let caps = CompactLimits::default();
    let views = [first, second];
    for restricted in [
        Access::Retain,
        Access::Original,
        Access::View(first.recipe),
        Access::View(second.recipe),
    ] {
        let withdrawn = Cell::new(true);
        let approved = |r, a| r == REV && (a != restricted || !withdrawn.get());
        let reader = lib.reader(pin, &approved);
        let mut file = Destination {
            file: Cursor::new(Vec::new()),
            on_flush: &|_| withdrawn.set(true),
        };
        assert!(matches!(
            reader.stage_compact(&mut file, &views, caps),
            Err(Error::Denied)
        ));
        assert!(file.file.get_ref().is_empty());
        withdrawn.set(false);
        assert!(matches!(
            reader.stage_compact(&mut file, &views, caps),
            Err(Error::Denied)
        ));
        assert!(!file.file.get_ref().is_empty());
    }
    let reader = lib.reader(pin, &allow);
    let mut bad = Destination {
        file: Cursor::new(Vec::new()),
        on_flush: &|v| *v.last_mut().unwrap() ^= 1,
    };
    assert!(matches!(
        reader.stage_compact(&mut bad, &views, caps),
        Err(Error::Integrity)
    ));
    let mut stop = Destination {
        file: Cursor::new(Vec::new()),
        on_flush: &|_| control.cancel(),
    };
    assert!(matches!(
        reader.stage_compact(&mut stop, &views, caps),
        Err(Error::Cancelled)
    ));
}

#[test]
fn a_shared_source_cannot_replace_a_missing_literal_when_repacked() {
    use custom_compression::Identity;
    let (mut lib, pin) = retained(b"ABCDabcdefgh", 4);
    let [page, _, _] = pages(&mut lib, pin);
    let mut blob = Vec::new();
    let mut extra = MemoryStore::default();
    let shared = lib
        .reader(pin, &allow)
        .stage_source(&mut blob, &mut extra, &[page], SourceLimits::default())
        .unwrap();
    let mut blocks = vec![];
    extra
        .scan(REV.scope, &mut |key, n| {
            if n == 64 && matches!(key, Key::Block(..)) {
                blocks.push(key);
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(blocks.len(), 1);
    let key = blocks[0];
    let b = extra.get(key, 64).unwrap();
    assert_eq!(&b[56..60], b"ABCD");
    extra.remove_matching(key, Identity::of(&b)).unwrap();
    let engine = Engine::default();
    let store = SourceStore::open(
        &engine,
        shared.binding,
        &shared.index,
        Cursor::new(blob),
        extra,
        SourceLimits::default(),
    )
    .unwrap();
    let backed = Library::new(engine, store);
    let reader = backed.reader(pin, &allow);
    let stage = |views: &[ViewPin]| {
        reader.stage_compact(
            &mut Cursor::new(Vec::new()),
            views,
            CompactLimits::default(),
        )
    };
    assert!(stage(&[]).is_ok());
    assert!(matches!(stage(&[page]), Err(Error::Missing)));
}

#[test]
fn many_source_instructions_need_no_second_table_on_mount() {
    // A small repeated fragment and two literals. The directory already
    // contains every instruction. Only frame locations must be retained.
    let (mut lib, pin) = retained(b"xy", 2);
    let mut pieces = vec![Piece::Source(1..2); 2048];
    pieces.insert(0, Piece::Literal(b"["));
    pieces.push(Piece::Literal(b"]"));
    let expected = format!("[{}]", "y".repeat(2048));
    let view = lib
        .prepare_view(
            pin,
            ViewSpec::new(ViewKind::PAGE, Fidelity::Derived, b"many", b"compact"),
            custom_compression::Identity::of(expected.as_bytes()),
            &pieces,
            &allow,
        )
        .unwrap()
        .pin;
    let directory = 16 + 92 + 40 + 4 + 232 + 2048 * 17 + 2 * 41;
    let caps = CompactLimits {
        max_table_bytes: directory + 256,
        ..Default::default()
    };
    let mut file = Cursor::new(Vec::new());
    let receipt = lib
        .reader(pin, &allow)
        .stage_compact(&mut file, &[view], caps)
        .unwrap();
    assert_eq!(receipt.directory_bytes, directory);
    let engine = Engine::default();
    let backend = CompactStore::open(&engine, receipt.binding, &mut file, caps).unwrap();
    let held = backend.table_capacity_bytes();
    assert!(held <= caps.max_table_bytes);
    let fresh = Library::new(engine.clone(), backend);
    assert_eq!(
        fresh.reader(pin, &allow).view(view).unwrap().as_ref(),
        expected.as_bytes()
    );
    drop(fresh);
    assert!(matches!(
        CompactStore::open(
            &engine,
            receipt.binding,
            &mut file,
            CompactLimits {
                max_table_bytes: held - 1,
                ..caps
            }
        ),
        Err(Error::Limit(_))
    ));
}

#[test]
fn zero_objects_and_oversubscribed_literal_declarations_are_distinguished() {
    let engine = Engine::default();
    let (mut lib, pin) = retained(b"", 2);
    let view = lib
        .prepare_view(
            pin,
            ViewSpec::new(ViewKind::PAGE, Fidelity::Derived, b"empty", b"compact"),
            custom_compression::Identity::of(b""),
            &[],
            &allow,
        )
        .unwrap()
        .pin;
    let limits = CompactLimits {
        max_decoded_bytes: 0,
        max_view_bytes: 0,
        ..Default::default()
    };
    let mut file = Cursor::new(Vec::new());
    let receipt = lib
        .reader(pin, &allow)
        .stage_compact(&mut file, &[view], limits)
        .unwrap();
    assert_eq!(receipt.objects, 0);
    assert_eq!(receipt.file_bytes, receipt.directory_bytes as u64);
    let store = CompactStore::open(&engine, receipt.binding, file, limits).unwrap();
    assert_eq!(store.verify_storage().unwrap(), receipt.file_bytes);
    let opened = Library::new(engine.clone(), store);
    let reader = opened.reader(pin, &allow);
    assert!(reader.restore().unwrap().as_ref().is_empty());
    assert!(reader.view(view).unwrap().as_ref().is_empty());

    // The record length leaves space for just one literal. A second one
    // must be rejected before a frame can be added beyond that reservation.
    let data = include_bytes!("../vectors/plain.ccl");
    let mut bad = data.to_vec();
    let start = 16 + 172 + 4 + 232;
    assert_eq!(bad[start], 1);
    let literal = bad[start + 17..start + 58].to_vec();
    bad[start..start + 41].copy_from_slice(&literal);
    bad[start + 41] = 2;
    let original = include_bytes!("../vectors/plain.cpn");
    let source = Selection::from_bytes(original, custom_compression::digest(original))
        .unwrap()
        .source();
    let binding = CompactBinding {
        pin: source,
        directory: custom_compression::digest(&bad[..482]),
    };
    assert!(matches!(
        CompactStore::open(&engine, binding, Cursor::new(bad), CompactLimits::default()),
        Err(Error::Invalid("view literal count"))
    ));
}
