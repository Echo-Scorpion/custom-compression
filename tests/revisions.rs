use custom_compression::library::*;
use custom_compression::{CodecId, Engine, Error, Identity, Limits, Options};
const REV: Revision = Revision {
    scope: Scope(45),
    item: 739,
    version: 1,
};
fn allow(_: Revision, _: Access) -> bool {
    true
}
fn blocks(size: usize) -> Retention<'static> {
    Retention {
        boundary: Boundary::Fixed(size),
        encoding: Options::require(CodecId::STORE),
        ..Default::default()
    }
}
#[test]
fn revisions_share_stored_chunks_without_chaining_their_manifests() {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let first = b"abcdefgh1234";
    let second = b"abcd56781234";
    let a = lib.retain(REV, &first[..], blocks(4), &allow).unwrap();
    let b = lib
        .retain(
            Revision { version: 2, ..REV },
            &second[..],
            blocks(4),
            &allow,
        )
        .unwrap();
    assert_eq!(a.pin.original, Identity::of(first));
    assert_eq!(a.chunks, 3);
    assert_eq!(b.chunks, 3);
    assert_eq!(a.created_chunks, 3);
    assert_eq!(b.created_chunks, 1);
    assert_eq!(b.reused_chunks, 2);
    assert_eq!(b.added_bytes, b.manifest_bytes + 64);
    assert_eq!(a.referenced_bytes, a.manifest_bytes + 3 * 64);
    let reopened = Library::new(Engine::default(), lib.into_store());
    for (pin, data) in [(b.pin, second), (a.pin, first)] {
        let reader = reopened.reader(pin, &allow);
        let original = reader.restore().unwrap();
        assert_eq!(original.as_ref(), data);
        assert_eq!(original.pin(), pin);
        let range = reader.read_range(3..6).unwrap();
        assert_eq!(range.bytes, &data[3..6]);
        assert_eq!(range.chunks, 2);
        assert_eq!(range.stored_bytes, 128);
    }
}

#[test]
fn large_files_can_be_staged_and_revocation_stops_the_next_chunk() {
    use std::{
        cell::Cell,
        io::{self, Write},
    };
    let mut lib = Library::new(
        Engine::new(Limits {
            max_range_bytes: 4,
            ..Default::default()
        }),
        MemoryStore::default(),
    );
    let src = b"alpha-beta-gamma";
    let saved = lib.retain(REV, &src[..], blocks(4), &allow).unwrap();
    let r = lib.reader(saved.pin, &allow);
    assert!(matches!(r.restore(), Err(Error::Limit(_))));
    let mut stage = Vec::new();
    assert_eq!(
        r.restore_to_staging(&mut stage).unwrap(),
        saved.pin.original
    );
    assert_eq!(stage, src);
    struct Withdraw<'a>(&'a Cell<bool>, Vec<u8>);
    impl Write for Withdraw<'_> {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.set(false);
            self.1.extend(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let enabled = Cell::new(true);
    let auth = |rev, op| enabled.get() && rev == REV && op == Access::Original;
    let mut dst = Withdraw(&enabled, vec![]);
    let r = lib.reader(saved.pin, &auth);
    assert!(matches!(r.read_range(0..1), Err(Error::Denied)));
    assert!(matches!(r.restore_to_staging(&mut dst), Err(Error::Denied)));
    assert_eq!(dst.1, b"alph");
    assert!(matches!(
        r.restore_to_staging(io::sink()),
        Err(Error::Denied)
    ));
}

#[cfg(feature = "file-store")]
#[test]
fn durable_store_reopens_and_detects_substitution_before_release() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = b"123456781234";
    let store = FileStore::open(dir.path()).unwrap();
    assert!(FileStore::open(dir.path()).is_err());
    let mut lib = Library::new(Engine::default(), store);
    let saved = lib.retain(REV, &bytes[..], blocks(4), &allow).unwrap();
    assert_eq!(saved.created_chunks, 2);
    let on_disk: u64 = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|p| p.unwrap().metadata().unwrap().len())
        .sum();
    assert_eq!(on_disk, saved.added_bytes);
    let again = lib.retain(REV, &bytes[..], blocks(4), &allow).unwrap();
    assert_eq!(again.added_bytes, 0);
    assert_eq!(again.pin, saved.pin);
    let changed = b"1234abcd1234";
    assert!(matches!(
        lib.retain(REV, &changed[..], blocks(4), &allow),
        Err(Error::Conflict)
    ));
    drop(lib);
    let store = FileStore::open(dir.path()).unwrap();
    let lib = Library::new(Engine::default(), store);
    assert_eq!(
        lib.reader(saved.pin, &allow).restore().unwrap().as_ref(),
        bytes
    );
    let frame = Engine::default()
        .encode(b"1234", blocks(4).encoding)
        .unwrap();
    let blob = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|f| f.ok())
        .find(|f| std::fs::read(f.path()).is_ok_and(|b| b == frame))
        .unwrap()
        .path();
    std::fs::write(&blob, vec![42; frame.len()]).unwrap();
    assert!(matches!(
        lib.reader(saved.pin, &allow).restore(),
        Err(Error::Integrity)
    ));
    assert_eq!(
        lib.reader(saved.pin, &allow)
            .read_range(4..8)
            .unwrap()
            .bytes,
        b"5678"
    );
    let mut lib = lib;
    assert!(matches!(
        lib.retain(REV, &bytes[..], blocks(4), &allow),
        Err(Error::Conflict)
    ));
    std::fs::remove_file(&blob).unwrap();
    assert!(matches!(
        lib.reader(saved.pin, &allow).restore(),
        Err(Error::Missing)
    ));
}

#[cfg(feature = "cdc")]
#[test]
fn compare_the_cost_of_an_early_insertion_with_four_boundary_strategies() {
    let mut seed = 731485927u32;
    let base = (0..131072)
        .flat_map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed.to_le_bytes()
        })
        .collect::<Vec<_>>();
    let mut changed = base.clone();
    changed.insert(259, 43);
    let compare = |a, b| {
        let mut lib = Library::new(Engine::default(), MemoryStore::default());
        let plan = |boundary| Retention {
            boundary,
            ..blocks(1)
        };
        let first = lib.retain(REV, &base[..], plan(a), &allow).unwrap();
        let v2 = Revision { version: 2, ..REV };
        let next = lib.retain(v2, &changed[..], plan(b), &allow).unwrap();
        assert_eq!(
            lib.reader(next.pin, &allow).restore().unwrap().as_ref(),
            changed
        );
        (first, next)
    };
    let whole = compare(Boundary::Whole, Boundary::Whole);
    let fixed = compare(Boundary::Fixed(8192), Boundary::Fixed(8192));
    let mode = Boundary::ContentDefined {
        min: 2048,
        average: 8192,
        max: 32768,
    };
    let cdc = compare(mode, mode);
    let parts = compare(
        Boundary::Ends(&[512, 524288]),
        Boundary::Ends(&[513, 524289]),
    );
    println!(
        "added whole {} fixed {} cdc {} ends {}",
        whole.1.added_bytes, fixed.1.added_bytes, cdc.1.added_bytes, parts.1.added_bytes
    );
    assert!(cdc.1.reused_chunks > cdc.1.chunks / 2);
    assert!(cdc.1.added_bytes < fixed.1.added_bytes / 4);
    assert!(parts.1.added_bytes < cdc.1.added_bytes);
    assert_eq!(whole.1.reused_chunks, 0);
}

#[cfg(feature = "zstd")]
#[test]
fn mixed_chunks_and_dictionary_closure_survive_an_empty_engine_and_new_scope() {
    let mut e = Engine::default();
    let dict = b"document components catalog code description approval current date".repeat(16);
    let d = e.add_dictionary(&dict).unwrap();
    let mut lib = Library::new(e, MemoryStore::default());
    let source = b"catalog code 7741 price 000042 current date".repeat(100);
    let chooser = |part: Chunk<'_>| {
        assert_eq!(part.bytes.len(), 100);
        if part.index == 0 {
            assert_eq!(part.offset, 0);
            Ok(Options::require(CodecId::STORE))
        } else {
            Ok(Options::require(CodecId::ZSTD).with_dictionary(d))
        }
    };
    let saved = lib
        .retain_with(REV, &source[..], blocks(100), &allow, chooser)
        .unwrap();
    assert_eq!(saved.dictionary_bytes, dict.len() as u64);
    let other = Revision {
        scope: Scope(46),
        ..REV
    };
    let copy = lib
        .retain_with(other, &source[..], blocks(100), &allow, chooser)
        .unwrap();
    assert_eq!(copy.added_bytes, saved.added_bytes);
    assert_ne!(copy.pin.manifest, saved.pin.manifest);
    let fresh = Library::new(Engine::default(), lib.into_store());
    assert_eq!(
        fresh
            .reader(saved.pin, &allow)
            .read_range(1..100)
            .unwrap()
            .dependency_bytes,
        0
    );
    assert_eq!(
        fresh
            .reader(saved.pin, &allow)
            .read_range(1..400)
            .unwrap()
            .dependency_bytes,
        dict.len() as u64
    );
    assert_eq!(
        fresh.reader(saved.pin, &allow).restore().unwrap().as_ref(),
        source
    );
    assert_eq!(
        fresh
            .reader(copy.pin, &allow)
            .read_range(80..145)
            .unwrap()
            .bytes,
        &source[80..145]
    );
}

#[test]
fn denied_requests_never_probe_storage_and_bad_claims_cannot_publish() {
    struct Trap;
    impl Store for Trap {
        fn get(&self, _: Key, _: usize) -> custom_compression::Result<Vec<u8>> {
            panic!("lookup")
        }
        fn create(&mut self, _: Key, _: &[u8]) -> custom_compression::Result<bool> {
            panic!("write")
        }
    }
    let pin = Pin {
        revision: REV,
        original: Identity::of(b"abc"),
        manifest: [0; 32],
    };
    let mut deny = Library::new(Engine::default(), Trap);
    assert!(matches!(
        deny.retain(REV, &b"abc"[..], blocks(4), &|_, _| false),
        Err(Error::Denied)
    ));
    assert!(matches!(
        deny.reader(pin, &|_, _| false).read_range(0..1),
        Err(Error::Denied)
    ));
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let result = lib.retain(
        REV,
        &b"def"[..],
        Retention {
            expected: Some(pin.original),
            ..blocks(4)
        },
        &allow,
    );
    assert!(matches!(result, Err(Error::Integrity)));
    assert!(matches!(
        lib.into_store().get(Key::Manifest(REV), 1024),
        Err(Error::Missing)
    ));
}

#[test]
fn failure_during_storage_does_not_admit_a_manifest() {
    #[derive(Default)]
    struct Fail(MemoryStore, usize);
    impl Store for Fail {
        fn get(&self, key: Key, cap: usize) -> custom_compression::Result<Vec<u8>> {
            self.0.get(key, cap)
        }
        fn create(&mut self, key: Key, b: &[u8]) -> custom_compression::Result<bool> {
            self.1 += 1;
            if self.1 == 2 {
                return Err(std::io::Error::other("injected failure").into());
            }
            self.0.create(key, b)
        }
    }
    let mut lib = Library::new(Engine::default(), Fail::default());
    assert!(matches!(
        lib.retain(REV, &b"12345678"[..], blocks(4), &allow),
        Err(Error::Io(_))
    ));
    let f = lib.into_store();
    assert!(matches!(
        f.get(Key::Manifest(REV), 1024),
        Err(Error::Missing)
    ));
    let mut lib = Library::new(Engine::default(), f);
    let saved = lib
        .retain(REV, &b"12345678"[..], blocks(4), &allow)
        .unwrap();
    assert_eq!(saved.reused_chunks, 1);
    let mut pin = saved.pin;
    pin.original = Identity::of(b"87654321");
    assert!(matches!(
        lib.reader(pin, &allow).restore(),
        Err(Error::Integrity)
    ));
    let mut pin = saved.pin;
    pin.manifest[0] ^= 1;
    assert!(matches!(
        lib.reader(pin, &allow).read_range(0..1),
        Err(Error::Integrity)
    ));
}

#[test]
fn admission_limits_cover_total_metadata_invalid_ends_empty_content_and_cancellation() {
    let input = b"12345678";
    let bad = Limits::default();
    for limits in [
        Limits {
            max_stored_bytes: 140,
            ..bad
        },
        Limits {
            max_total_bytes: 7,
            ..bad
        },
        Limits {
            max_manifest_bytes: 171,
            ..bad
        },
        Limits {
            max_chunks: 1,
            ..bad
        },
    ] {
        let mut lib = Library::new(Engine::new(limits), MemoryStore::default());
        assert!(lib.retain(REV, &input[..], blocks(4), &allow).is_err());
        assert!(matches!(
            lib.into_store().get(Key::Manifest(REV), 1000),
            Err(Error::Missing)
        ));
    }
    let mut small = Library::new(
        Engine::new(Limits {
            max_block: 7,
            ..bad
        }),
        MemoryStore::default(),
    );
    for m in [
        Boundary::Ends(&[0, 8]),
        Boundary::Ends(&[3, 3]),
        Boundary::Ends(&[4, 9]),
        Boundary::Ends(&[6]),
        Boundary::Ends(&[u64::MAX]),
        Boundary::Whole,
        Boundary::Fixed(0),
    ] {
        assert!(
            small
                .retain(
                    REV,
                    &input[..],
                    Retention {
                        boundary: m,
                        ..blocks(1)
                    },
                    &allow
                )
                .is_err()
        );
    }
    let empty = small.retain(REV, &[][..], blocks(4), &allow).unwrap();
    assert!(
        small
            .reader(empty.pin, &allow)
            .restore()
            .unwrap()
            .as_ref()
            .is_empty()
    );
    let flag = custom_compression::Control::default();
    let mut lib = Library::new(
        Engine::default().with_control(flag.clone()),
        MemoryStore::default(),
    );
    let saved = lib.retain_with(REV, &input[..], blocks(3), &allow, |c| {
        if c.index == 1 {
            flag.cancel()
        }
        Ok(Options::default())
    });
    assert!(matches!(saved, Err(Error::Cancelled)));
    assert!(matches!(
        lib.into_store().get(Key::Manifest(REV), 1024),
        Err(Error::Missing)
    ));
}

#[cfg(feature = "cdc")]
#[test]
fn invalid_cdc_settings_reject_and_short_reads_preserve_boundaries() {
    use std::io::{Read, Result};
    struct Short<R>(R);
    impl<R: Read> Read for Short<R> {
        fn read(&mut self, b: &mut [u8]) -> Result<usize> {
            let n = b.len().min(37);
            self.0.read(&mut b[..n])
        }
    }
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let data = b"mixed items in boxes".repeat(2048);
    let policy = |min, average, max| Retention {
        boundary: Boundary::ContentDefined { min, average, max },
        ..blocks(1)
    };
    for opt in [
        policy(1, 1024, 4096),
        policy(512, 1025, 4096),
        policy(512, 5000, 1024),
        policy(1500, 1024, 4096),
    ] {
        assert!(lib.retain(REV, &data[..], opt, &allow).is_err());
    }
    let setting = policy(256, 1024, 4096);
    let a = lib.retain(REV, Short(&data[..]), setting, &allow).unwrap();
    let b = lib.retain(REV, &data[..], setting, &allow).unwrap();
    assert_eq!(a.pin, b.pin);
    assert_eq!(b.added_bytes, 0);
}

#[cfg(feature = "zstd")]
#[test]
fn missing_dictionary_does_not_block_ranges_that_do_not_use_it() {
    struct Removed(MemoryStore);
    impl Store for Removed {
        fn get(&self, key: Key, cap: usize) -> custom_compression::Result<Vec<u8>> {
            if matches!(key, Key::Dictionary(..)) {
                return Err(Error::Missing);
            }
            self.0.get(key, cap)
        }
        fn create(&mut self, _: Key, _: &[u8]) -> custom_compression::Result<bool> {
            panic!("read only")
        }
    }
    let mut engine = Engine::default();
    let dict = engine
        .add_dictionary(&b"shared title and description".repeat(50))
        .unwrap();
    let mut lib = Library::new(engine, MemoryStore::default());
    let source = b"header!!payload!";
    let saved = lib
        .retain_with(REV, &source[..], blocks(8), &allow, |chunk| {
            if chunk.index == 0 {
                Ok(Options::default())
            } else {
                Ok(Options::require(CodecId::ZSTD).with_dictionary(dict))
            }
        })
        .unwrap();
    let fresh = Library::new(Engine::default(), Removed(lib.into_store()));
    let reader = fresh.reader(saved.pin, &allow);
    assert_eq!(reader.read_range(0..8).unwrap().bytes, b"header!!");
    assert!(matches!(reader.restore(), Err(Error::Missing)));
}

#[test]
fn a_reused_frame_cannot_be_shortened_by_a_second_length_claim() {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let mut pin = lib
        .retain(REV, &b"abcabc"[..], blocks(3), &allow)
        .unwrap()
        .pin;
    let mut store = lib.into_store();
    let key = Key::Manifest(REV);
    let mut metadata = store.get(key, 4096).unwrap();
    store.remove_matching(key, Identity::of(&metadata)).unwrap();
    pin.original = Identity::of(b"abcab");
    metadata[44..52].copy_from_slice(&pin.original.len.to_le_bytes());
    metadata[52..84].copy_from_slice(&pin.original.digest);
    metadata[136..140].copy_from_slice(&2u32.to_le_bytes());
    pin.manifest = custom_compression::digest(&metadata);
    store.create(key, &metadata).unwrap();
    let lib = Library::new(Engine::default(), store);
    let reader = lib.reader(pin, &allow);
    let mut session = Session::new(50, 8);
    let _ = reader.read_range_in(0..3, &mut session);
    assert!(reader.read_range_in(3..5, &mut session).is_err());
    assert!(reader.restore().is_err());
    assert!(reader.restore_to_staging(std::io::sink()).is_err());
    let catalog = [(Selection::Original(pin), Disposition::Retire)];
    assert!(
        lib.review_retention(RetentionPlan::new(REV.scope, &catalog), &|_, _| true)
            .is_err()
    );
}
