use custom_compression::library::*;
use custom_compression::{CodecId, Engine, Error, Identity, Options};
use std::io::Cursor;

const REV: Revision = Revision {
    scope: Scope(13),
    item: 510,
    version: 12,
};

fn allow(revision: Revision, _: Access) -> bool {
    revision == REV
}

fn original(data: &[u8], size: usize) -> (Library<MemoryStore>, Pin) {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let plan = Retention {
        boundary: Boundary::Fixed(size),
        encoding: Options::require(CodecId::STORE),
        ..Default::default()
    };
    let pin = lib.retain(REV, data, plan, &allow).unwrap().pin;
    (lib, pin)
}

#[test]
fn independent_layouts_use_the_same_original_without_replacing_any_frame() {
    let data = b"abcdefghabcdefgh1234";
    let mut blob = Vec::new();
    let mut layouts = Vec::new();
    for size in [4, 7] {
        let (lib, pin) = original(data, size);
        let mut extras = MemoryStore::default();
        let reader = lib.reader(pin, &allow);
        let staged = if blob.is_empty() {
            reader.stage_source(&mut blob, &mut extras, &[], SourceLimits::default())
        } else {
            reader.stage_source(std::io::sink(), &mut extras, &[], SourceLimits::default())
        }
        .unwrap();
        assert_eq!(&blob, data);
        assert_eq!(reader.restore().unwrap().as_ref(), data);
        assert_eq!(staged.binding.pin, pin);
        assert_eq!(staged.binding.index, Identity::of(&staged.index));
        assert_eq!(staged.stats.source_bytes, data.len() as u64);
        assert_eq!(
            staged.stats.mapped_chunks as usize,
            data.len().div_ceil(size)
        );
        let mut keys = Vec::new();
        extras
            .scan(REV.scope, &mut |key, n| {
                keys.push((key, n));
                Ok(())
            })
            .unwrap();
        assert_eq!(keys, [(Key::Manifest(REV), staged.stats.added_bytes)]);
        layouts.push((staged, extras, lib.into_store()));
    }
    assert_ne!(
        layouts[0].0.binding.pin.manifest,
        layouts[1].0.binding.pin.manifest
    );
    for (layout, extras, before) in layouts {
        let backend = SourceStore::open(
            &Engine::default(),
            layout.binding,
            &layout.index,
            Cursor::new(&blob),
            extras,
            SourceLimits::default(),
        )
        .unwrap();
        before
            .scan(REV.scope, &mut |key, size| {
                let n = size as usize;
                assert_eq!(backend.get(key, n)?, before.get(key, n)?);
                assert!(matches!(backend.get(key, n - 1), Err(Error::Limit(_))));
                Ok(())
            })
            .unwrap();
        let lib = Library::new(Engine::default(), backend);
        let pin = layout.binding.pin;
        assert_eq!(lib.reader(pin, &allow).restore().unwrap().as_ref(), data);
        let only = |r, a| r == REV && a == Access::Range { start: 2, end: 9 };
        let reader = lib.reader(pin, &only);
        assert_eq!(reader.read_range(2..9).unwrap().bytes, &data[2..9]);
        assert!(matches!(reader.read_range(1..9), Err(Error::Denied)));
        assert!(matches!(reader.restore(), Err(Error::Denied)));
    }
}

#[test]
#[cfg(feature = "zstd")]
fn transformed_and_dictionary_backed_data_survive_a_fresh_engine() {
    use custom_compression::TransformId;
    let dict = b"order inventory description part dimension case".repeat(30);
    let mut engine = Engine::default();
    let id = engine.add_dictionary(&dict).unwrap();
    let mut lib = Library::new(engine, MemoryStore::default());
    let settings = Retention {
        boundary: Boundary::Fixed(256),
        ..Default::default()
    };
    let data = &dict[..768];
    let saved = lib
        .retain_with(REV, data, settings, &allow, |part| {
            Ok(match part.index {
                0 => Options::require(CodecId::STORE),
                1 => Options::require(CodecId::STORE).with_transform(TransformId::SHUFFLE16),
                _ => Options::require(CodecId::ZSTD).with_dictionary(id),
            })
        })
        .unwrap();
    let mut extra = MemoryStore::default();
    let mut blob = Vec::new();
    let layout = lib
        .reader(saved.pin, &allow)
        .stage_source(&mut blob, &mut extra, &[], SourceLimits::default())
        .unwrap();
    assert_eq!(layout.stats.mapped_chunks, 1);
    assert_eq!(layout.index.len(), 80);
    assert_eq!(blob, data);
    assert_eq!(
        extra
            .get(Key::Dictionary(REV.scope, id), dict.len())
            .unwrap(),
        dict
    );
    assert_eq!(layout.stats.added_bytes + 256 + 60, saved.referenced_bytes);
    let store = SourceStore::open(
        &Engine::default(),
        layout.binding,
        &layout.index,
        Cursor::new(blob),
        extra,
        SourceLimits::default(),
    )
    .unwrap();
    lib.into_store()
        .scan(REV.scope, &mut |key, len| {
            assert_eq!(store.get(key, len as usize)?.len(), len as usize);
            Ok(())
        })
        .unwrap();
    let lib = Library::new(Engine::default(), store);
    let r = lib.reader(saved.pin, &allow);
    assert_eq!(r.restore().unwrap().as_ref(), data);
    let portion = r.read_range(128..760).unwrap();
    assert_eq!(portion.bytes, &data[128..760]);
    assert_eq!(portion.dependency_bytes, dict.len() as u64);
}

fn page(lib: &mut Library<MemoryStore>, pin: Pin, prefix: &[u8], content: &[u8]) -> ViewPin {
    lib.prepare_view(
        pin,
        ViewSpec::new(ViewKind::PAGE, Fidelity::Derived, prefix, b"test"),
        Identity::of(&[prefix, &content[2..9]].concat()),
        &[Piece::Literal(prefix), Piece::Source(2..9)],
        &allow,
    )
    .unwrap()
    .pin
}

#[test]
fn selected_recipes_and_literal_dependencies_keep_their_own_grants() {
    let data = b"1234567890abcdef";
    let (mut lib, pin) = original(data, 4);
    let approved = page(&mut lib, pin, b"approved", data);
    let other = page(&mut lib, pin, b"other", data);
    let selected = Access::View(approved.recipe);
    let every =
        |r, a| r == REV && (a == selected || matches!(a, Access::Original | Access::Retain));
    let mut extra = MemoryStore::default();
    let mut blob = Vec::new();
    let layout = lib
        .reader(pin, &every)
        .stage_source(&mut blob, &mut extra, &[approved], SourceLimits::default())
        .unwrap();
    assert_eq!(layout.stats.decoded_bytes, 16 + 8 + 12);
    let mut entries = Vec::new();
    extra
        .scan(REV.scope, &mut |k, _| {
            entries.push(k);
            Ok(())
        })
        .unwrap();
    assert_eq!(entries.len(), 3);
    assert!(entries.contains(&Key::Recipe(REV.scope, approved.recipe)));
    let store = SourceStore::open(
        &Engine::default(),
        layout.binding,
        &layout.index,
        Cursor::new(blob),
        extra,
        SourceLimits::default(),
    )
    .unwrap();
    let next = Library::new(Engine::default(), store);
    let grant = |r, a| r == REV && a == selected;
    let reader = next.reader(pin, &grant);
    let result = reader.view(approved).unwrap();
    assert_eq!(result.as_ref(), b"approved3456789");
    assert_eq!(result.pin(), approved);
    assert!(matches!(reader.read_range(2..9), Err(Error::Denied)));
    assert!(matches!(reader.view(other), Err(Error::Denied)));
    assert!(matches!(
        next.reader(pin, &allow).view(other),
        Err(Error::Missing)
    ));
    let range = reader
        .view_range(approved, 6..11, &mut Session::default())
        .unwrap();
    assert_eq!(range.bytes, b"ed345");
}

fn stage_plain(data: &[u8], size: usize) -> (SourceLayout, MemoryStore) {
    let (lib, pin) = original(data, size);
    let mut extra = MemoryStore::default();
    let layout = lib
        .reader(pin, &allow)
        .stage_source(std::io::sink(), &mut extra, &[], SourceLimits::default())
        .unwrap();
    (layout, extra)
}

#[test]
fn whole_source_audit_covers_unread_and_redundant_bytes() {
    let data = b"abcdefghijklmnopabcd";
    let mut damaged = *data;
    damaged[16] ^= 1;
    let (layout, extra) = stage_plain(data, 4);
    let store = SourceStore::open(
        &Engine::default(),
        layout.binding,
        &layout.index,
        Cursor::new(damaged),
        extra,
        SourceLimits::default(),
    )
    .unwrap();
    // The final repeated key can be recovered from the first occurrence.
    assert!(matches!(store.verify_source(), Err(Error::Integrity)));
    let next = Library::new(Engine::default(), store);
    let reader = next.reader(layout.binding.pin, &allow);
    assert_eq!(reader.restore().unwrap().as_ref(), data);
    let mut damaged = *data;
    damaged[5] ^= 1;
    let (layout, extra) = stage_plain(data, 4);
    let store = SourceStore::open(
        &Engine::default(),
        layout.binding,
        &layout.index,
        Cursor::new(damaged),
        extra,
        SourceLimits::default(),
    )
    .unwrap();
    let next = Library::new(Engine::default(), store);
    let reader = next.reader(layout.binding.pin, &allow);
    assert_eq!(reader.read_range(0..2).unwrap().bytes, b"ab");
    assert!(matches!(reader.read_range(4..7), Err(Error::Integrity)));
    assert!(matches!(reader.restore(), Err(Error::Integrity)));
    for data in [&b""[..], &data[..]] {
        let (layout, extra) = stage_plain(data, 4);
        let store = SourceStore::open(
            &Engine::default(),
            layout.binding,
            &layout.index,
            Cursor::new(data),
            extra,
            SourceLimits::default(),
        )
        .unwrap();
        assert_eq!(store.verify_source().unwrap(), layout.binding.pin.original);
        let next = Library::new(Engine::default(), store);
        assert_eq!(
            next.reader(layout.binding.pin, &allow)
                .restore()
                .unwrap()
                .as_ref(),
            data
        );
    }
}

#[test]
fn staging_caps_apply_before_publication_even_when_repeated_links_reuse_one_decode() {
    let data = b"abcd";
    let (mut lib, pin) = original(data, 4);
    let view = lib
        .prepare_view(
            pin,
            ViewSpec::new(ViewKind::PAGE, Fidelity::Derived, b"dup", b"test"),
            Identity::of(&data.repeat(8)),
            &vec![Piece::Source(0..4); 8],
            &allow,
        )
        .unwrap()
        .pin;
    let run = |caps| {
        let mut extra = MemoryStore::default();
        let result =
            lib.reader(pin, &allow)
                .stage_source(std::io::sink(), &mut extra, &[view], caps);
        if result.is_err() {
            assert!(matches!(
                extra.get(Key::Manifest(REV), usize::MAX),
                Err(Error::Missing)
            ));
        }
        result
    };
    let fit = SourceLimits {
        max_decoded_bytes: 8,
        max_view_bytes: 32,
        max_views: 1,
        max_index_bytes: 80,
        max_supplement_bytes: 132 + 232 + 8 * 17,
        ..SourceLimits::default()
    };
    let ok = run(fit).unwrap();
    assert_eq!(ok.stats.decoded_bytes, 8);
    assert_eq!(ok.stats.view_bytes, 32);
    assert_eq!(ok.stats.offered_bytes, fit.max_supplement_bytes);
    for small in [
        SourceLimits {
            max_decoded_bytes: 7,
            ..fit
        },
        SourceLimits {
            max_decoded_bytes: 3,
            ..fit
        },
        SourceLimits {
            max_view_bytes: 31,
            ..fit
        },
        SourceLimits {
            max_views: 0,
            ..fit
        },
        SourceLimits {
            max_index_bytes: 79,
            ..fit
        },
        SourceLimits {
            max_table_bytes: 132,
            ..fit
        },
        SourceLimits {
            max_supplement_bytes: fit.max_supplement_bytes - 1,
            ..fit
        },
    ] {
        assert!(matches!(run(small), Err(Error::Limit(_))), "{small:?}");
    }
}

#[test]
fn bound_index_rejects_structural_errors_even_if_the_new_digest_matches() {
    let data = b"abcdabcdabcd";
    let (layout, _) = stage_plain(data, 4);
    let attempt = |index: &[u8], binding: SourceBinding, bytes: &[u8], caps| {
        let (_, store) = stage_plain(data, 4);
        SourceStore::open(
            &Engine::default(),
            binding,
            index,
            Cursor::new(bytes),
            store,
            caps,
        )
        .map(|_| ())
    };
    let caps = SourceLimits::default();
    let index = &layout.index;
    let trusted = layout.binding;
    let attempt_new = |b: &[u8]| {
        attempt(
            b,
            SourceBinding {
                index: Identity::of(b),
                ..trusted
            },
            data,
            caps,
        )
    };
    assert!(attempt(index, trusted, data, caps).is_ok());
    for end in 0..index.len() {
        assert!(attempt_new(&index[..end]).is_err());
    }
    let mut longer = index.clone();
    longer.push(0);
    assert!(attempt_new(&longer).is_err());
    for (i, x) in [
        (0, 0),
        (4, index[4] ^ 1),
        (36, 5),
        (40, 3),
        (80, 0),
        (120, 1),
        (84, index[84] ^ 1),
        (119, index[119] ^ 1),
    ] {
        let mut other = index.clone();
        other[i] = x;
        assert!(attempt_new(&other).is_err(), "byte {i}");
    }
    for i in 0..index.len() {
        let mut other = index.clone();
        other[i] ^= 1;
        assert!(matches!(
            attempt(&other, trusted, data, caps),
            Err(Error::Integrity)
        ));
    }
    let mut stale = trusted;
    stale.pin.original.digest[3] ^= 1;
    assert!(matches!(
        attempt(index, stale, data, caps),
        Err(Error::Integrity)
    ));
    for source in [&data[..11], &b"abcdabcdabcdx"[..]] {
        assert!(matches!(
            attempt(index, trusted, source, caps),
            Err(Error::Integrity)
        ));
    }
    for lim in [
        SourceLimits {
            max_index_bytes: index.len() - 1,
            ..caps
        },
        SourceLimits {
            max_table_bytes: 212 + 48 * 3,
            ..caps
        },
    ] {
        assert!(matches!(
            attempt(index, trusted, data, lim),
            Err(Error::Limit(_))
        ));
    }
}

#[test]
fn stage_requires_retain_original_and_each_selected_view_until_completion() {
    use std::{
        cell::Cell,
        io::{self, Write},
    };
    let data = b"abcdefgh1234";
    let (mut lib, pin) = original(data, 4);
    let page = page(&mut lib, pin, b"prefix", data);
    for denied in [Access::Original, Access::Retain, Access::View(page.recipe)] {
        let mut blob = Vec::new();
        let deny = |r, a| r == REV && a != denied;
        assert!(matches!(
            lib.reader(pin, &deny).stage_source(
                &mut blob,
                &mut MemoryStore::default(),
                &[page],
                SourceLimits::default()
            ),
            Err(Error::Denied)
        ));
        assert!(blob.is_empty());
        let calls = Cell::new(0usize);
        let prescan = |_, a| {
            if a == denied {
                calls.set(calls.get() + 1);
            }
            true
        };
        lib.reader(pin, &prescan)
            .stage_source(
                io::sink(),
                &mut MemoryStore::default(),
                &[page],
                SourceLimits::default(),
            )
            .unwrap();
        let count = calls.get();
        assert!(count > 3);
        for at in 1..=count {
            calls.set(0);
            let revoked = |_, a| {
                if a == denied {
                    calls.set(calls.get() + 1);
                }
                calls.get() < at
            };
            assert!(matches!(
                lib.reader(pin, &revoked).stage_source(
                    io::sink(),
                    &mut MemoryStore::default(),
                    &[page],
                    SourceLimits::default()
                ),
                Err(Error::Denied)
            ));
        }
    }
    let mut stale = page;
    stale.source.revision.scope = Scope(14);
    assert!(matches!(
        lib.reader(pin, &allow).stage_source(
            io::sink(),
            &mut MemoryStore::default(),
            &[stale],
            SourceLimits::default()
        ),
        Err(Error::Integrity)
    ));
    let mut altered = page;
    altered.output.digest[0] ^= 1;
    assert!(matches!(
        lib.reader(pin, &allow).stage_source(
            io::sink(),
            &mut MemoryStore::default(),
            &[altered],
            SourceLimits::default()
        ),
        Err(Error::Integrity)
    ));

    struct Withdraw<'a>(&'a Cell<bool>, usize);
    impl Write for Withdraw<'_> {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            self.0.set(false);
            self.1 += 1;
            Ok(1)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let active = Cell::new(true);
    let mut sink = Withdraw(&active, 0);
    let mut extra = MemoryStore::default();
    assert!(matches!(
        lib.reader(pin, &|_, _| active.get()).stage_source(
            &mut sink,
            &mut extra,
            &[],
            SourceLimits::default()
        ),
        Err(Error::Denied)
    ));
    assert_eq!(sink.1, 1);
    assert!(matches!(
        extra.get(Key::Manifest(REV), 1024),
        Err(Error::Missing)
    ));
}

#[test]
fn capped_reads_scope_isolation_permission_changes_and_short_source_io() {
    use custom_compression::Control;
    use std::{
        cell::Cell,
        io::{self, Read, Seek, SeekFrom},
    };
    struct Counted<'a> {
        src: Cursor<&'a [u8]>,
        count: &'a Cell<usize>,
        stop: bool,
        control: Control,
    }
    impl Seek for Counted<'_> {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            self.src.seek(from)
        }
    }
    impl Read for Counted<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.src.read(&mut out[..1])?;
            self.count.set(self.count.get() + n);
            if self.stop {
                self.control.cancel();
            }
            Ok(n)
        }
    }
    let data = b"abcdefgh";
    for stop in [false, true] {
        let (layout, mut extra) = stage_plain(data, 4);
        let scope = REV.scope;
        let hash = custom_compression::digest(
            &Engine::default()
                .encode(&data[..4], Options::require(CodecId::STORE))
                .unwrap(),
        );
        let key = Key::Block(scope, hash);
        let alien = Key::Dictionary(Scope(999), hash);
        let different = Key::Manifest(Revision { version: 13, ..REV });
        extra.create(alien, b"test").unwrap();
        extra.create(different, b"other").unwrap();
        let count = Cell::new(0);
        let control = Control::default();
        let src = Counted {
            src: Cursor::new(&data[..]),
            count: &count,
            stop,
            control: control.clone(),
        };
        let engine = Engine::default().with_control(control);
        let mut store = SourceStore::open(
            &engine,
            layout.binding,
            &layout.index,
            src,
            extra,
            SourceLimits::default(),
        )
        .unwrap();
        assert!(store.table_capacity_bytes() >= 172);
        assert!(matches!(store.get(key, 63), Err(Error::Limit(_))));
        assert!(matches!(store.get(alien, 99), Err(Error::Missing)));
        assert!(matches!(store.get(different, 99), Err(Error::Missing)));
        assert!(matches!(store.create(key, b"x"), Err(Error::Denied)));
        assert_eq!(count.get(), 0);
        let lib = Library::new(Engine::default(), store);
        let pin = layout.binding.pin;
        assert!(matches!(
            lib.reader(pin, &|_, _| false).read_range(2..3),
            Err(Error::Denied)
        ));
        assert_eq!(count.get(), 0);
        let lost = |_: Revision, _: Access| count.get() == 0;
        let mut reader = lib
            .reader(pin, &lost)
            .into_range_reader(Session::new(64, 4), 4096);
        let result = reader.read_range(2..3);
        if stop {
            assert!(matches!(result, Err(Error::Cancelled)));
            assert_eq!(count.get(), 1);
            assert!(matches!(
                lib.reader(pin, &allow).restore(),
                Err(Error::Cancelled)
            ));
        } else {
            assert!(matches!(result, Err(Error::Denied)));
            assert_eq!(count.get(), 4);
            assert_eq!(
                lib.reader(pin, &allow).read_range(5..6).unwrap().bytes,
                b"f"
            );
            assert_eq!(count.get(), 8);
        }
    }
}

#[test]
fn concurrent_independent_readers_have_isolated_cursors_and_exact_grants() {
    let bytes: Vec<_> = (0u32..1024).flat_map(u32::to_le_bytes).collect();
    let (layout, extra) = stage_plain(&bytes, 63);
    let store = SourceStore::open(
        &Engine::default(),
        layout.binding,
        &layout.index,
        Cursor::new(&bytes),
        extra,
        SourceLimits::default(),
    )
    .unwrap();
    let library = Library::new(Engine::default(), store);
    let pin = layout.binding.pin;
    std::thread::scope(|threads| {
        for id in 0..4usize {
            let expected = &bytes;
            let lib = &library;
            threads.spawn(move || {
                for i in 0..128 {
                    let begin = (id * 1019 + i * 971) % (expected.len() - 77);
                    let span = begin as u64..(begin + 77) as u64;
                    let required = Access::Range {
                        start: span.start,
                        end: span.end,
                    };
                    let permit = |r, a| r == REV && a == required;
                    let reader = lib.reader(pin, &permit);
                    assert_eq!(
                        reader.read_range(span).unwrap().bytes,
                        &expected[begin..begin + 77]
                    );
                    assert!(matches!(reader.restore(), Err(Error::Denied)));
                }
            });
        }
    });
}

#[test]
fn staging_stops_on_storage_failure_and_an_early_eof_cannot_expose_bytes() {
    use std::io::{self, Read, Seek, SeekFrom, Write};
    struct Fail;
    impl Write for Fail {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("failed commit"))
        }
    }
    let data = b"abcdefghijkl";
    let (lib, pin) = original(data, 4);
    let mut extra = MemoryStore::default();
    assert!(matches!(
        lib.reader(pin, &allow)
            .stage_source(Fail, &mut extra, &[], SourceLimits::default()),
        Err(Error::Io(_))
    ));
    assert!(matches!(
        extra.get(Key::Manifest(REV), 1024),
        Err(Error::Missing)
    ));
    let layout = lib
        .reader(pin, &allow)
        .stage_source(io::sink(), &mut extra, &[], SourceLimits::default())
        .unwrap();
    struct Short(Cursor<&'static [u8]>);
    impl Read for Short {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }
    impl Seek for Short {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if pos == SeekFrom::End(0) {
                Ok(12)
            } else {
                self.0.seek(pos)
            }
        }
    }
    let store = SourceStore::open(
        &Engine::default(),
        layout.binding,
        &layout.index,
        Short(Cursor::new(&data[..6])),
        extra,
        SourceLimits::default(),
    )
    .unwrap();
    assert!(matches!(store.verify_source(), Err(Error::Io(_))));
    let library = Library::new(Engine::default(), store);
    let mut reader = library
        .reader(pin, &allow)
        .into_range_reader(Session::new(64, 8), 4096);
    let mut dst = [0x7b; 7];
    assert!(matches!(
        reader.read_range_into(0..7, &mut dst),
        Err(Error::Io(_))
    ));
    assert_eq!(dst, [0, 0, 0, 0, 0x7b, 0x7b, 0x7b]);
}

#[test]
fn a_mapped_original_cannot_mask_a_missing_view_literal() {
    let data = b"ABCD";
    let (mut lib, pin) = original(data, 4);
    let mut options = lib.view_options();
    options.encoding = Options::require(CodecId::STORE);
    let view = lib
        .prepare_view_with(
            pin,
            ViewSpec::new(ViewKind::PAGE, Fidelity::Derived, b"overlap", b"test"),
            Identity::of(b"ABCDABCD"),
            &[Piece::Source(0..4), Piece::Literal(data)],
            options,
            &allow,
        )
        .unwrap()
        .pin;
    let mut extra = MemoryStore::default();
    let layout = lib
        .reader(pin, &allow)
        .stage_source(
            std::io::sink(),
            &mut extra,
            &[view],
            SourceLimits::default(),
        )
        .unwrap();
    assert_eq!(layout.stats.mapped_chunks, 1);
    let mut blocks = vec![];
    extra
        .scan(REV.scope, &mut |k, _| {
            if let Key::Block(_, hash) = k {
                blocks.push((k, hash));
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(blocks.len(), 1);
    let (key, digest) = blocks[0];
    let literal = extra.get(key, 64).unwrap();
    assert_eq!(Identity::of(&literal).digest, digest);
    assert_eq!(lib.into_store().get(key, 64).unwrap(), literal);

    let mount = |supplement| {
        let engine = Engine::default();
        let store = SourceStore::open(
            &engine,
            layout.binding,
            &layout.index,
            Cursor::new(data),
            supplement,
            SourceLimits::default(),
        )
        .unwrap();
        Library::new(engine, store)
    };
    extra.remove_matching(key, Identity::of(&literal)).unwrap();
    let missing = mount(extra);
    let reader = missing.reader(pin, &allow);
    assert_eq!(reader.restore().unwrap().as_ref(), data);
    assert!(matches!(reader.view(view), Err(Error::Missing)));
    assert!(matches!(
        reader.view_range(view, 4..8, &mut Session::default()),
        Err(Error::Missing)
    ));

    let mut extra = MemoryStore::default();
    let backend = missing.into_store();
    for k in [Key::Manifest(REV), Key::Recipe(REV.scope, view.recipe)] {
        extra.create(k, &backend.get(k, 512).unwrap()).unwrap();
    }
    extra.create(key, &[0; 64]).unwrap();
    let damaged = mount(extra);
    let reader = damaged.reader(pin, &allow);
    assert!(matches!(reader.view(view), Err(Error::Integrity)));
    assert!(matches!(
        reader.view_range(view, 5..6, &mut Session::default()),
        Err(Error::Integrity)
    ));
    assert!(matches!(
        reader.stage_source(
            std::io::sink(),
            &mut MemoryStore::default(),
            &[view],
            SourceLimits::default()
        ),
        Err(Error::Integrity)
    ));
    let backend = damaged.into_store();
    assert!(matches!(
        backend.get_literal(Scope(14), digest, 64),
        Err(Error::Missing)
    ));
    assert!(matches!(
        backend.get_literal(REV.scope, digest, 63),
        Err(Error::Limit(_))
    ));
}
