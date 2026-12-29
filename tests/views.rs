use custom_compression::library::*;
use custom_compression::{CodecId, Engine, Error, Identity, Limits, Options};
const R: Revision = Revision {
    item: 24,
    version: 7,
    scope: Scope(81),
};
fn allow(_: Revision, _: Access) -> bool {
    true
}
fn raw() -> Retention<'static> {
    Retention {
        boundary: Boundary::Fixed(8),
        encoding: Options::require(CodecId::STORE),
        expected: None,
    }
}
fn spec(name: &str) -> ViewSpec {
    ViewSpec::new(
        ViewKind::PAGE,
        Fidelity::Preview,
        name.as_bytes(),
        b"approved-layout-v3",
    )
}
const ORIGINAL: &[u8] = b"private!diagram!notes...pageTwo!";
fn setup() -> (Library<MemoryStore>, Pin) {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib.retain(R, ORIGINAL, raw(), &allow).unwrap().pin;
    (lib, pin)
}

#[test]
fn approved_page_only_uses_an_exact_asset_and_keeps_the_source_private() {
    let (mut lib, pin) = setup();
    let expected = Identity::of(b"Page one\ndiagram!\nend");
    let parts = [
        Piece::Literal(b"Page one\n"),
        Piece::Source(8..16),
        Piece::Literal(b"\nend"),
    ];
    let page = lib
        .prepare_view(pin, spec("page 1"), expected, &parts, &allow)
        .unwrap();
    assert_eq!(page.source_bytes, 8);
    assert_eq!(page.pin.output, expected);
    let only = |rev, action| rev == R && action == Access::View(page.pin.recipe);
    let reader = lib.reader(pin, &only);
    let view = reader.view(page.pin).unwrap();
    assert_eq!(view.as_ref(), b"Page one\ndiagram!\nend");
    assert_eq!(view.pin(), page.pin);
    assert!(matches!(reader.read_range(8..16), Err(Error::Denied)));
    assert!(matches!(reader.restore(), Err(Error::Denied)));
    let mut forged = page.pin;
    forged.spec = spec("page 2");
    assert!(matches!(reader.view(forged), Err(Error::Integrity)));
    assert!(matches!(
        lib.prepare_view(
            pin,
            spec("other"),
            Identity::of(b"private!"),
            &[Piece::Source(0..8)],
            &only
        ),
        Err(Error::Denied)
    ));
    assert!(matches!(
        lib.prepare_view(pin, spec("other"), expected, &[Piece::Source(0..8)], &allow),
        Err(Error::Integrity)
    ));
}

#[test]
fn a_session_reuses_only_visible_fragments_then_checks_the_completed_original() {
    let (mut lib, pin) = setup();
    let make = |lib: &mut Library<MemoryStore>, name: &str, start: u64, end: u64| {
        let mut target = b"title".to_vec();
        target.extend(&ORIGINAL[start as usize..end as usize]);
        lib.prepare_view(
            pin,
            spec(name),
            Identity::of(&target),
            &[Piece::Literal(b"title"), Piece::Source(start..end)],
            &allow,
        )
        .unwrap()
        .pin
    };
    let a = make(&mut lib, "page one", 10, 16);
    let b = make(&mut lib, "page two", 8, 24);
    let reader = lib.reader(pin, &allow);
    let mut session = Session::new(128, 16);
    let first = reader.view_in(a, &mut session).unwrap();
    assert_eq!(first.stats.reused_bytes, 0);
    assert_eq!(session.bytes(), 11);
    let next = reader.view_in(b, &mut session).unwrap();
    assert_eq!(next.stats.reused_bytes, 11);
    assert_eq!(next.stats.new_bytes(), 10);
    assert_eq!(next.as_ref(), b"titlediagram!notes...");
    assert_eq!(session.bytes(), 21);
    let done = reader.complete(&mut session).unwrap();
    assert_eq!(done.original.as_ref(), ORIGINAL);
    assert_eq!(done.stats.reused_bytes, 16);
    assert_eq!(done.stats.chunks, 2);
    assert_eq!(done.stats.new_bytes(), 16);
    let again = reader.complete(&mut session).unwrap();
    assert_eq!(again.stats.chunks, 0);
    assert_eq!(again.stats.reused_bytes, 32);
    assert_eq!(again.original.pin(), pin);
}

#[test]
fn sparse_reads_of_a_view_and_original_share_exact_overlaps_even_after_eviction() {
    let (mut lib, pin) = setup();
    let target = b"new:diagram!notes...";
    let view = lib
        .prepare_view(
            pin,
            spec("part"),
            Identity::of(target),
            &[Piece::Literal(&target[..4]), Piece::Source(8..24)],
            &allow,
        )
        .unwrap()
        .pin;
    let mut session = Session::new(8, 2);
    let reader = lib.reader(pin, &allow);
    let first = reader.view_range(view, 6..12, &mut session).unwrap();
    assert_eq!(first.bytes, b"agram!");
    assert_eq!(first.stats.chunks, 1);
    assert_eq!(first.stats.decoded_bytes, 8);
    let second = reader.read_range_in(12..18, &mut session).unwrap();
    assert_eq!(second.bytes, &ORIGINAL[12..18]);
    assert_eq!(second.stats.reused_bytes, 4);
    assert_eq!(second.stats.chunks, 1);
    assert_eq!(session.entries(), 2);
    assert!(session.bytes() <= 8);
    let next = reader.view_range(view, 12..19, &mut session).unwrap();
    assert_eq!(next.bytes, &target[12..19]);
    assert_eq!(next.stats.reused_bytes, 2);
    assert!(session.bytes() <= 8 && session.entries() <= 2);
    let mut output = vec![];
    let result = reader
        .complete_to_staging(&mut session, &mut output)
        .unwrap();
    assert_eq!(output, ORIGINAL);
    assert_eq!(result.original, pin.original);
    assert!(session.bytes() <= 8);
    assert!(reader.view_range(view, 1..21, &mut session).is_err());
    assert_eq!(session.bytes(), 0);
}

#[test]
fn an_oversized_view_can_be_staged_even_under_a_four_byte_range_limit() {
    let (mut lib, pin) = setup();
    let target = b"second:pageTwo!";
    let view = lib
        .prepare_view(
            pin,
            spec("last"),
            Identity::of(target),
            &[Piece::Literal(b"second:"), Piece::Source(24..32)],
            &allow,
        )
        .unwrap()
        .pin;
    let reopen = Library::new(
        Engine::new(Limits {
            max_range_bytes: 4,
            ..Default::default()
        }),
        lib.into_store(),
    );
    let reader = reopen.reader(pin, &allow);
    let mut session = Session::new(128, 16);
    assert!(matches!(reader.view(view), Err(Error::Limit(_))));
    let range = reader.view_range(view, 7..11, &mut session).unwrap();
    assert_eq!(range.bytes, b"page");
    let mut staged = vec![];
    let stats = reader
        .view_to_staging(view, &mut session, &mut staged)
        .unwrap();
    assert_eq!(staged, target);
    assert_eq!(stats.reused_bytes, 4);
}

#[test]
fn revocation_discards_cached_bytes_and_reauthorization_checks_again() {
    use std::cell::Cell;
    let (mut lib, pin) = setup();
    let view = lib
        .prepare_view(
            pin,
            spec("second"),
            Identity::of(&ORIGINAL[8..24]),
            &[Piece::Source(8..24)],
            &allow,
        )
        .unwrap()
        .pin;
    let enabled = Cell::new(true);
    let auth = |r, op| enabled.get() && r == R && op == Access::View(view.recipe);
    let mut session = Session::new(128, 16);
    let reader = lib.reader(pin, &auth);
    reader.view_in(view, &mut session).unwrap();
    assert_eq!(reader.view_in(view, &mut session).unwrap().stats.chunks, 0);
    enabled.set(false);
    assert!(matches!(
        reader.view_in(view, &mut session),
        Err(Error::Denied)
    ));
    assert_eq!(session.bytes(), 0);
    enabled.set(true);
    assert_eq!(reader.view_in(view, &mut session).unwrap().stats.chunks, 2);
    assert!(matches!(reader.complete(&mut session), Err(Error::Denied)));
    assert_eq!(session.entries(), 0);
    let checks = Cell::new(0);
    let revoke = |_: Revision, _: Access| {
        checks.set(checks.get() + 1);
        checks.get() <= 7
    };
    let reader = lib.reader(pin, &revoke);
    assert!(matches!(
        reader.view_in(view, &mut session),
        Err(Error::Denied)
    ));
    assert_eq!(session.bytes(), 0);
}

#[test]
fn a_different_revision_cannot_relabel_a_recipe_or_reuse_session_bytes() {
    let (mut lib, pin) = setup();
    let next = lib
        .retain(Revision { version: 8, ..R }, ORIGINAL, raw(), &allow)
        .unwrap()
        .pin;
    let page = |lib: &mut Library<MemoryStore>, pin| {
        lib.prepare_view(
            pin,
            spec("first"),
            Identity::of(&ORIGINAL[..8]),
            &[Piece::Source(0..8)],
            &allow,
        )
        .unwrap()
        .pin
    };
    let a = page(&mut lib, pin);
    let b = page(&mut lib, next);
    let mut session = Session::new(4096, 16);
    lib.reader(pin, &allow).view_in(a, &mut session).unwrap();
    let v = lib.reader(next, &allow).view_in(b, &mut session).unwrap();
    assert_eq!(v.stats.reused_bytes, 0);
    assert_ne!(a.recipe, b.recipe);
    assert!(matches!(
        lib.reader(next, &allow).view_in(a, &mut session),
        Err(Error::Integrity)
    ));
    assert_eq!(session.bytes(), 0);
    let mut forged = b;
    forged.output = Identity::of(b"revoked!");
    assert!(matches!(
        lib.reader(next, &allow).view(forged),
        Err(Error::Integrity)
    ));
}

#[test]
fn every_fetched_dependency_is_verified_and_a_range_can_avoid_distant_damage() {
    struct Damaged(MemoryStore, Key);
    impl Store for Damaged {
        fn get(&self, key: Key, cap: usize) -> custom_compression::Result<Vec<u8>> {
            let mut v = self.0.get(key, cap)?;
            if self.1 == key {
                v[0] ^= 1
            }
            Ok(v)
        }
        fn create(&mut self, _: Key, _: &[u8]) -> custom_compression::Result<bool> {
            unreachable!()
        }
    }
    let frame = Engine::default()
        .encode(&ORIGINAL[8..16], raw().encoding)
        .unwrap();
    for key in [
        Key::Block(R.scope, custom_compression::digest(&frame)),
        Key::Manifest(R),
    ] {
        let (mut lib, pin) = setup();
        let page = lib
            .prepare_view(
                pin,
                spec("page"),
                Identity::of(b"startdiagram!"),
                &[Piece::Literal(b"start"), Piece::Source(8..16)],
                &allow,
            )
            .unwrap()
            .pin;
        let lib = Library::new(Engine::default(), Damaged(lib.into_store(), key));
        let mut session = Session::new(256, 4);
        let reader = lib.reader(pin, &allow);
        assert!(reader.view_in(page, &mut session).is_err());
        assert_eq!(session.bytes(), 0);
        if matches!(key, Key::Block(..)) {
            assert_eq!(
                reader.view_range(page, 0..5, &mut session).unwrap().bytes,
                b"start"
            );
        }
        let lib = Library::new(
            Engine::default(),
            Damaged(lib.into_store().0, Key::Recipe(R.scope, page.recipe)),
        );
        assert!(matches!(
            lib.reader(pin, &allow).view_in(page, &mut session),
            Err(Error::Integrity)
        ));
        assert_eq!(session.bytes(), 0);
    }
}

#[test]
fn expensive_sparse_views_and_oversized_output_fail_before_publication() {
    let (mut lib, pin) = setup();
    let target = [ORIGINAL[0], ORIGINAL[17]];
    let parts = [Piece::Source(0..1), Piece::Source(17..18)];
    let view = lib
        .prepare_view(
            pin,
            spec("scattered"),
            Identity::of(&target),
            &parts,
            &allow,
        )
        .unwrap();
    let limits = Limits {
        max_read_work: 15,
        ..Default::default()
    };
    let mut lib = Library::new(Engine::new(limits), lib.into_store());
    assert!(matches!(
        lib.prepare_view(pin, spec("new"), Identity::of(&target), &parts, &allow),
        Err(Error::Limit(_))
    ));
    assert!(matches!(
        lib.reader(pin, &allow).view(view.pin),
        Err(Error::Limit(_))
    ));
    assert_eq!(
        lib.reader(pin, &allow)
            .view_range(view.pin, 1..2, &mut Session::default())
            .unwrap()
            .stats
            .decoded_bytes,
        8
    );
    assert!(
        lib.prepare_view(
            pin,
            spec("bad"),
            Identity::of(b"x"),
            &[Piece::Source(99..100)],
            &allow
        )
        .is_err()
    );
    assert!(
        lib.prepare_view(
            pin,
            spec("bad"),
            Identity::of(b"x"),
            &[Piece::Literal(b"y")],
            &allow
        )
        .is_err()
    );
    let empty = lib
        .prepare_view(pin, spec("empty"), Identity::of(&[]), &[], &allow)
        .unwrap();
    assert_eq!(
        lib.reader(pin, &allow).view(empty.pin).unwrap().as_ref(),
        b""
    );
}

#[test]
fn metadata_is_never_fetched_above_a_tighter_overall_cap() {
    use std::cell::Cell;
    struct Count(MemoryStore, Cell<usize>);
    impl Store for Count {
        fn get(&self, key: Key, cap: usize) -> custom_compression::Result<Vec<u8>> {
            self.1.set(cap);
            self.0.get(key, cap)
        }
        fn create(&mut self, _: Key, _: &[u8]) -> custom_compression::Result<bool> {
            unreachable!()
        }
    }
    let (mut lib, pin) = setup();
    let v = lib
        .prepare_view(pin, spec("zero"), Identity::of(b""), &[], &allow)
        .unwrap()
        .pin;
    let mut store = Count(lib.into_store(), Cell::new(0));
    for view in [false, true] {
        let limits = Limits {
            max_stored_bytes: 10,
            ..Default::default()
        };
        let lib = Library::new(Engine::new(limits), store);
        let r = lib.reader(pin, &allow);
        if view {
            assert!(r.view(v).is_err())
        } else {
            assert!(r.restore().is_err())
        }
        store = lib.into_store();
        assert_eq!(store.1.get(), 10);
    }
}

#[test]
fn completing_with_a_full_cache_preserves_a_previously_viewed_tail() {
    let (lib, pin) = setup();
    for staged in [false, true] {
        let reader = lib.reader(pin, &allow);
        let mut session = Session::new(8, 1);
        reader.read_range_in(24..32, &mut session).unwrap();
        let stats = if staged {
            reader
                .complete_to_staging(&mut session, std::io::sink())
                .unwrap()
                .stats
        } else {
            reader.complete(&mut session).unwrap().stats
        };
        assert_eq!(stats.reused_bytes, 8);
        assert_eq!(stats.chunks, 3);
        assert_eq!(session.bytes(), 8);
    }
}

#[test]
fn preparing_a_view_preflights_the_same_literal_and_source_work_as_cold_delivery() {
    let (lib, pin) = setup();
    let mut lib = Library::new(
        Engine::new(Limits {
            max_read_work: 16,
            ..Default::default()
        }),
        lib.into_store(),
    );
    assert!(matches!(
        lib.prepare_view(
            pin,
            spec("big"),
            Identity::of(&[3; 17]),
            &[Piece::Literal(&[3; 17])],
            &allow
        ),
        Err(Error::Limit(_))
    ));
    let links = [
        Piece::Source(8..10),
        Piece::Literal(b"X"),
        Piece::Source(10..11),
    ];
    assert!(matches!(
        lib.prepare_view(pin, spec("scatter"), Identity::of(b"diXa"), &links, &allow),
        Err(Error::Limit(_))
    ));
}

#[test]
fn a_cancellation_at_publish_never_reports_success_and_retry_is_idempotent() {
    use custom_compression::Control;
    struct Cancel {
        store: MemoryStore,
        flag: Option<Control>,
        recipe: bool,
    }
    impl Store for Cancel {
        fn get(&self, k: Key, cap: usize) -> custom_compression::Result<Vec<u8>> {
            self.store.get(k, cap)
        }
        fn create(&mut self, k: Key, b: &[u8]) -> custom_compression::Result<bool> {
            let new = self.store.create(k, b)?;
            if ((matches!(k, Key::Manifest(..)) && !self.recipe)
                || (matches!(k, Key::Recipe(..)) && self.recipe))
                && let Some(flag) = self.flag.take()
            {
                flag.cancel()
            }
            Ok(new)
        }
    }
    let flag = Control::default();
    let mut lib = Library::new(
        Engine::default().with_control(flag.clone()),
        Cancel {
            store: MemoryStore::default(),
            flag: Some(flag),
            recipe: false,
        },
    );
    assert!(matches!(
        lib.retain(R, ORIGINAL, raw(), &allow),
        Err(Error::Cancelled)
    ));
    let mut store = lib.into_store();
    store.recipe = true;
    let flag = Control::default();
    store.flag = Some(flag.clone());
    let mut lib = Library::new(Engine::default().with_control(flag), store);
    let saved = lib.retain(R, ORIGINAL, raw(), &allow).unwrap();
    assert_eq!(saved.added_bytes, 0);
    let prepare = |lib: &mut Library<Cancel>| {
        lib.prepare_view(
            saved.pin,
            spec("preview"),
            Identity::of(b"abc"),
            &[Piece::Literal(b"abc")],
            &allow,
        )
    };
    assert!(matches!(prepare(&mut lib), Err(Error::Cancelled)));
    let mut lib = Library::new(Engine::default(), lib.into_store());
    assert_eq!(prepare(&mut lib).unwrap().added_bytes, 0);
}

#[test]
fn a_seekable_view_reauthorizes_each_operation_and_does_not_deliver_on_error() {
    use std::{
        cell::Cell,
        io::{ErrorKind, Read, Seek, SeekFrom},
    };
    let (mut lib, pin) = setup();
    let expected = b"file:diagram!";
    let movie = lib
        .prepare_view(
            pin,
            spec("stream"),
            Identity::of(expected),
            &[Piece::Literal(b"file:"), Piece::Source(8..16)],
            &allow,
        )
        .unwrap()
        .pin;
    let ok = Cell::new(true);
    let authorize = |r, a| r == R && a == Access::View(movie.recipe) && ok.get();
    let mut file = lib
        .reader(pin, &authorize)
        .into_view_file(movie, Session::new(4096, 100), 4)
        .unwrap();
    let mut buf = [0u8; 10];
    assert_eq!(file.read(&mut buf).unwrap(), 4);
    assert_eq!(&buf[..4], b"file");
    assert_eq!(file.seek(SeekFrom::End(-8)).unwrap(), 5);
    file.read_exact(&mut buf[..8]).unwrap();
    assert_eq!(&buf[..8], b"diagram!");
    assert_eq!(file.read(&mut buf).unwrap(), 0);
    assert!(file.seek(SeekFrom::Current(-100)).is_err());
    assert_eq!(file.stream_position().unwrap(), 13);
    file.rewind().unwrap();
    let mut all = Vec::new();
    file.read_to_end(&mut all).unwrap();
    assert_eq!(all, expected);
    assert_eq!(file.stats().output_bytes, 25);
    assert_eq!(file.stats().reused_bytes, 0);
    file.rewind().unwrap();
    file.read_exact(&mut buf).unwrap();
    assert_eq!(file.stats().reused_bytes, 10);
    file.rewind().unwrap();
    ok.set(false);
    buf.fill(127);
    assert_eq!(
        file.read(&mut buf).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(buf, [127; 10]);
    assert_eq!(
        file.seek(SeekFrom::End(0)).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(file.into_session().bytes(), 0);
    assert!(
        lib.reader(pin, &authorize)
            .into_view_file(movie, Session::default(), 4)
            .is_err()
    );
    assert!(
        lib.reader(pin, &allow)
            .into_view_file(movie, Session::default(), 0)
            .is_err()
    );
    let mut bad = movie;
    bad.output.len += 1;
    assert!(
        lib.reader(pin, &allow)
            .into_view_file(bad, Session::default(), 4)
            .is_err()
    );
}

#[cfg(feature = "zstd")]
#[test]
fn source_and_session_reuse_never_turn_a_dictionary_frame_into_a_literal() {
    let mut engine = Engine::default();
    let id = engine
        .add_dictionary(&b"source text repeated".repeat(50))
        .unwrap();
    let mut lib = Library::new(engine, MemoryStore::default());
    let pin = lib
        .retain(
            R,
            &b"abc"[..],
            Retention {
                encoding: Options::require(CodecId::ZSTD).with_dictionary(id),
                ..Default::default()
            },
            &allow,
        )
        .unwrap()
        .pin;
    let mut view = lib
        .prepare_view(
            pin,
            spec("combined"),
            Identity::of(b"abcabc"),
            &[Piece::Source(0..3), Piece::Literal(b"abc")],
            &allow,
        )
        .unwrap()
        .pin;
    let mut store = lib.into_store();
    let manifest = store.get(Key::Manifest(R), 2048).unwrap();
    let mut recipe = store.get(Key::Recipe(R.scope, view.recipe), 2048).unwrap();
    let last = recipe.len() - 40;
    recipe[last..].copy_from_slice(&manifest[manifest.len() - 40..]);
    view.recipe = custom_compression::digest(&recipe);
    store
        .create(Key::Recipe(R.scope, view.recipe), &recipe)
        .unwrap();
    let lib = Library::new(Engine::default(), store);
    let reader = lib.reader(pin, &allow);
    let mut session = Session::new(100, 8);
    assert_eq!(
        reader.view_range(view, 0..3, &mut session).unwrap().bytes,
        b"abc"
    );
    assert!(reader.view_range(view, 3..6, &mut session).is_err());
    assert_eq!(session.bytes(), 0);
    assert!(reader.view(view).is_err());
    assert!(
        reader
            .view_to_staging(view, &mut session, std::io::sink())
            .is_err()
    );
    assert_eq!(reader.restore().unwrap().as_ref(), b"abc");
}

#[test]
fn small_reads_reuse_one_decoded_block_only_in_the_authorized_file() {
    use std::io::{Read, Seek, SeekFrom};
    let (mut lib, pin) = setup();
    let bytes = b"0123456789abcdef";
    let view = lib
        .prepare_view(
            pin,
            spec("play"),
            Identity::of(bytes),
            &[Piece::Literal(bytes)],
            &allow,
        )
        .unwrap()
        .pin;
    let acl = |r, a| r == R && a == Access::View(view.recipe);
    let mut file = lib
        .reader(pin, &acl)
        .into_view_file(view, Session::new(20, 20), 2)
        .unwrap();
    let mut dst = [0u8; 6];
    file.read_exact(&mut dst).unwrap();
    assert_eq!(&dst, b"012345");
    file.seek(SeekFrom::Start(12)).unwrap();
    file.read_exact(&mut dst[..2]).unwrap();
    assert_eq!(&dst[..2], b"cd");
    assert_eq!(file.stats().chunks, 1);
    assert_eq!(file.stats().decoded_bytes, bytes.len() as u64);
    assert_eq!(file.stats().reused_bytes, 0);
    assert_eq!(file.stats().new_bytes(), 8);
    let mut session = file.into_session();
    assert_eq!(session.bytes(), 8);
    let part = lib
        .reader(pin, &acl)
        .view_range(view, 0..16, &mut session)
        .unwrap();
    assert_eq!(part.bytes, bytes);
    assert_eq!(part.stats.chunks, 1);
    assert_eq!(part.stats.reused_bytes, 8);
}

#[test]
fn a_pinned_file_loads_the_indexes_once_and_drops_its_buffer_on_error() {
    use std::{
        cell::Cell,
        io::{Read, Seek, SeekFrom},
    };
    let (mut lib, pin) = setup();
    let bytes = b"head-and-footer";
    let prepared = lib
        .prepare_view(
            pin,
            spec("proxy"),
            Identity::of(bytes),
            &[Piece::Literal(bytes)],
            &allow,
        )
        .unwrap();
    let ok = Cell::new(true);
    let auth = |r, a| r == R && a == Access::View(prepared.pin.recipe) && ok.get();
    let mut file = lib
        .reader(pin, &auth)
        .into_view_file(prepared.pin, Session::new(32, 8), 5)
        .unwrap();
    let opened = file.stats().metadata_bytes;
    assert!(opened > prepared.recipe_bytes);
    let mut out = [0u8; 5];
    file.read_exact(&mut out).unwrap();
    assert_eq!(file.stats().metadata_bytes, opened);
    ok.set(false);
    assert!(file.read(&mut out).is_err());
    ok.set(true);
    assert_eq!(&out, b"head-");
    file.read_exact(&mut out).unwrap();
    assert_eq!(file.stats().chunks, 2);
    assert_eq!(&out, b"and-f");
    assert!(file.seek(SeekFrom::Current(-100)).is_err());
    file.read_exact(&mut out).unwrap();
    assert_eq!(file.stats().chunks, 3);
    assert_eq!(file.stats().metadata_bytes, opened);
    assert_eq!(file.into_session().bytes(), 5);
}

#[test]
fn file_buffer_obeys_limits_and_excludes_blocks_with_any_hidden_fragment() {
    use std::io::Read;
    let (mut lib, pin) = setup();
    let mut check = |span: std::ops::Range<u64>, limit, chunks| {
        let expected = &ORIGINAL[span.start as usize..span.end as usize];
        let view = lib
            .prepare_view(
                pin,
                spec("frag"),
                Identity::of(expected),
                &[Piece::Source(span)],
                &allow,
            )
            .unwrap()
            .pin;
        let acl = |r, a| r == R && a == Access::View(view.recipe);
        let mut file = lib
            .reader(pin, &acl)
            .into_view_file(view, Session::default(), 1)
            .unwrap()
            .with_buffer_limit(limit);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, expected);
        assert_eq!(file.stats().chunks, chunks);
        assert_eq!(file.into_session().bytes(), 0);
    };
    check(8..16, 0, 8);
    check(8..16, 7, 8);
    check(8..16, 8, 1);
    check(9..16, 256, 7);
    check(7..18, 256, 4);
}

#[test]
fn custom_literal_storage_bounds_seek_amplification_without_changing_the_view() {
    use custom_compression::StreamOptions;
    let (mut lib, pin) = setup();
    let expected = b"0123456789abcdef";
    let mut make = |size, encoding| {
        lib.prepare_view_with(
            pin,
            spec("access"),
            Identity::of(expected),
            &[Piece::Literal(expected)],
            StreamOptions {
                block_size: size,
                encoding,
            },
            &allow,
        )
    };
    let plain = Options::require(CodecId::STORE);
    let whole = make(16, plain).unwrap();
    let fine = make(4, plain).unwrap();
    assert!(make(0, plain).is_err());
    assert!(make(usize::MAX, plain).is_err());
    assert!(make(4, plain.with_dictionary([0u8; 32])).is_err());
    assert_ne!(whole.pin.recipe, fine.pin.recipe);
    assert_eq!(whole.pin.output, fine.pin.output);
    assert_eq!(whole.pin.spec, fine.pin.spec);
    assert!(fine.literal_bytes > whole.literal_bytes);
    let reader = lib.reader(pin, &allow);
    assert_eq!(reader.view(fine.pin).unwrap().as_ref(), expected);
    let piece = reader
        .view_range(fine.pin, 10..11, &mut Session::default())
        .unwrap();
    assert_eq!(piece.stats.decoded_bytes, 4);
    assert_eq!(piece.bytes, b"a");
}

#[test]
fn derived_work_can_recheck_authority_before_releasing_a_result() {
    let (mut lib, pin) = setup();
    let page = lib
        .prepare_view(
            pin,
            spec("location"),
            Identity::of(b"page"),
            &[Piece::Literal(b"page")],
            &allow,
        )
        .unwrap()
        .pin;
    let current = std::cell::Cell::new(true);
    let gate = |r, op| current.get() && r == R && op == Access::View(page.recipe);
    let reader = lib.reader(pin, &gate);
    let bytes = reader.view(page).unwrap();
    reader.check_view_access(bytes.pin()).unwrap();
    let mut other = page;
    other.source.revision.version += 1;
    assert!(matches!(
        reader.check_view_access(other),
        Err(Error::Integrity)
    ));
    current.set(false);
    assert!(matches!(reader.check_view_access(page), Err(Error::Denied)));
}

#[test]
fn pinned_typed_ranges_preserve_the_cursor_budgets_and_live_grants() {
    use std::{
        cell::Cell,
        io::{Read, Seek},
    };
    let (mut lib, pin) = setup();
    let view = lib
        .prepare_view(
            pin,
            spec("table"),
            Identity::of(b"IDX:diagram!"),
            &[Piece::Literal(b"IDX:"), Piece::Source(8..16)],
            &allow,
        )
        .unwrap()
        .pin;
    let ok = Cell::new(true);
    let grant = |r, a| r == pin.revision && a == Access::View(view.recipe) && ok.get();
    let mut file = lib
        .reader(pin, &grant)
        .into_view_file(view, Session::new(128, 8), 6)
        .unwrap();
    let opening = file.stats();
    let mut prefix = [0; 2];
    file.read_exact(&mut prefix).unwrap();
    let after = file.stats();
    let span = file.read_range(3..9).unwrap();
    assert_eq!(span.bytes, b":diagr");
    assert_eq!(span.stats.metadata_bytes, 0);
    assert!(opening.metadata_bytes > 0);
    let mut total = after;
    total.accumulate(span.stats);
    assert_eq!(file.stats(), total);
    assert_eq!(file.stream_position().unwrap(), 2);
    assert_eq!(file.read_range(3..9).unwrap().stats.reused_bytes, 6);
    assert!(matches!(file.read_range(0..7), Err(Error::Limit(_))));
    assert!(matches!(file.read_range(12..13), Err(Error::Invalid(_))));
    assert!(file.read_range(12..12).unwrap().bytes.is_empty());
    assert_eq!(file.read_range(3..9).unwrap().stats.reused_bytes, 0);
    ok.set(false);
    assert!(matches!(file.read_range(3..9), Err(Error::Denied)));
    assert!(matches!(file.read_range(0..0), Err(Error::Denied)));
    assert_eq!(file.into_session().bytes(), 0);
}

#[test]
fn view_tables_and_decoded_frame_memory_are_separate_from_storage_costs() {
    let (mut lib, pin) = setup();
    let page = lib
        .prepare_view(
            pin,
            spec("lookup"),
            Identity::of(b"seen"),
            &[Piece::Literal(b"seen")],
            &allow,
        )
        .unwrap()
        .pin;
    let mut reader = lib
        .reader(pin, &allow)
        .into_view_file(page, Session::default(), 4)
        .unwrap();
    let metadata = reader.table_capacity_bytes();
    assert!(metadata > 0);
    assert_eq!(reader.frame_capacity_bytes(), 0);
    reader.read_range(0..1).unwrap();
    assert!(reader.frame_capacity_bytes() >= 4);
    assert_eq!(metadata, reader.table_capacity_bytes());
    let mut reader = reader.with_buffer_limit(0);
    reader.read_range(1..4).unwrap();
    assert_eq!(reader.frame_capacity_bytes(), 0);
}
