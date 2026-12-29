use custom_compression::{Codec, CodecId, Engine, Identity, Options, Result, library::*};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
const EXACT: CodecId = CodecId(0x8851);
const ITEM: u128 = 100;
const SCOPE: Scope = Scope(17);

struct Count(Arc<AtomicUsize>);
impl Codec for Count {
    fn encode_into(&self, input: &[u8], _: i32, out: &mut [u8]) -> Result<usize> {
        self.0.fetch_add(1, Ordering::Relaxed);
        out[..input.len()].copy_from_slice(input);
        Ok(input.len())
    }
    fn decode_into(&self, input: &[u8], out: &mut [u8]) -> Result<usize> {
        out.copy_from_slice(input);
        Ok(input.len())
    }
}

fn engine(calls: &Arc<AtomicUsize>) -> Engine {
    let mut e = Engine::default();
    e.register_codec(EXACT, Count(calls.clone())).unwrap();
    e
}
fn permit(id: Revision, action: Access) -> bool {
    id.scope == SCOPE && id.item == ITEM && matches!(action, Access::Original | Access::Retain)
}
fn config() -> SeriesOptions {
    SeriesOptions {
        scope: SCOPE,
        item: ITEM,
        encoding: Options::require(EXACT),
        max_bytes: 512,
        max_entries: 8,
    }
}

#[test]
fn retaining_an_edited_revision_skips_encodes_but_keeps_a_standalone_manifest() -> Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut lib = Library::new(engine(&calls), MemoryStore::default());
    let first = b"00112233";
    let second = b"00225511";
    let pin = {
        let mut series = lib.series(config(), &permit);
        let original = series.retain(1, &first[..], Identity::of(first), Boundary::Fixed(2))?;
        assert_eq!(original.created_chunks, 4);
        let latest = series.retain(3, &second[..], Identity::of(second), Boundary::Fixed(2))?;
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        assert_eq!(latest.reused_chunks, 3);
        assert_eq!(series.stats().reused_encodings, 3);
        assert_eq!(series.stats().skipped_bytes, 6);
        assert_eq!(series.stats().entries, 5);
        assert_eq!(series.stats().cache_bytes, 5 * 62);
        latest.pin
    };
    let mut store = lib.into_store();
    let old = Key::Manifest(Revision {
        scope: SCOPE,
        item: ITEM,
        version: 1,
    });
    store.remove_matching(old, Identity::of(&store.get(old, 1000)?))?;
    let reopened = Library::new(engine(&calls), store);
    assert_eq!(reopened.reader(pin, &permit).restore()?.as_ref(), second);
    Ok(())
}

#[test]
fn entry_and_encoded_byte_caps_bound_the_fifo_and_can_disable_it() -> Result<()> {
    for (max_bytes, max_entries, encodes, hits, entries) in [
        (124, 2, 4, 1, 2),
        (123, 2, 5, 0, 1),
        (512, 1, 5, 0, 1),
        (61, 8, 5, 0, 0),
        (0, 8, 5, 0, 0),
        (88, 0, 5, 0, 0),
        (usize::MAX, usize::MAX, 3, 2, 3),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut lib = Library::new(engine(&calls), MemoryStore::default());
        let mut writer = lib.series(
            SeriesOptions {
                max_bytes,
                max_entries,
                ..config()
            },
            &permit,
        );
        let data = b"aabbaaccaa";
        let result = writer.retain(1, &data[..], Identity::of(data), Boundary::Fixed(2))?;
        assert_eq!(
            calls.load(Ordering::Relaxed),
            encodes,
            "{max_bytes} bytes and {max_entries} entries"
        );
        assert_eq!(writer.stats().reused_encodings, hits);
        assert_eq!(writer.stats().cache_bytes, entries * 62);
        assert_eq!(writer.stats().entries, entries);
        assert_eq!(result.created_chunks, 3);
        writer.clear();
        assert_eq!(writer.stats(), SeriesStats::default());
    }
    Ok(())
}

#[test]
fn denial_integrity_conflict_or_cancellation_forget_cached_frames() -> Result<()> {
    use custom_compression::{Control, Error};
    use std::cell::Cell;
    let calls = Arc::new(AtomicUsize::new(0));
    let control = Control::default();
    let mut lib = Library::new(
        engine(&calls).with_control(control.clone()),
        MemoryStore::default(),
    );
    let permitted = Cell::new(true);
    let auth = |id, access| permitted.get() && permit(id, access);
    let mut writer = lib.series(config(), &auth);
    let data = b"00112233";
    let retain = |w: &mut RevisionSeries<'_, MemoryStore>, rev| {
        w.retain(rev, &data[..], Identity::of(data), Boundary::Fixed(2))
    };
    retain(&mut writer, 1)?;
    permitted.set(false);
    assert!(matches!(retain(&mut writer, 2), Err(Error::Denied)));
    assert_eq!(writer.stats(), SeriesStats::default());
    permitted.set(true);
    retain(&mut writer, 2)?;
    assert_eq!(calls.load(Ordering::Relaxed), 8);
    assert!(matches!(
        writer.retain(3, &data[..], Identity::of(b"00112244"), Boundary::Fixed(2)),
        Err(Error::Integrity)
    ));
    assert_eq!(writer.stats(), SeriesStats::default());
    retain(&mut writer, 3)?;
    let other = b"33221100";
    assert!(matches!(
        writer.retain(3, &other[..], Identity::of(other), Boundary::Fixed(2)),
        Err(Error::Conflict)
    ));
    assert_eq!(writer.stats(), SeriesStats::default());
    retain(&mut writer, 4)?;
    control.cancel();
    assert!(matches!(retain(&mut writer, 5), Err(Error::Cancelled)));
    assert_eq!(writer.stats(), SeriesStats::default());
    Ok(())
}

#[cfg(feature = "zstd")]
#[test]
fn an_encoder_hit_still_checks_dictionary_and_block_objects_before_publication() -> Result<()> {
    use custom_compression::Error;
    use std::{cell::Cell, rc::Rc};
    #[derive(Clone, Copy, Default)]
    enum Fault {
        #[default]
        None,
        Block,
        Dictionary,
    }
    #[derive(Default)]
    struct Compare {
        inner: MemoryStore,
        fail: Rc<Cell<Fault>>,
    }
    impl Store for Compare {
        fn create(&mut self, key: Key, data: &[u8]) -> Result<bool> {
            if matches!(
                (key, self.fail.get()),
                (Key::Dictionary(..), Fault::Dictionary) | (Key::Block(..), Fault::Block)
            ) {
                return Err(Error::Conflict);
            }
            self.inner.create(key, data)
        }
        fn get(&self, key: Key, cap: usize) -> Result<Vec<u8>> {
            self.inner.get(key, cap)
        }
    }
    let store = Compare::default();
    let fail = store.fail.clone();
    let mut e = Engine::default();
    let dict = b"customer authorized repeated note ".repeat(16);
    let id = e.add_dictionary(&dict)?;
    let mut lib = Library::new(e, store);
    let bytes = b"repeated note for customer 29, authorized ".repeat(1024);
    let latest = {
        let mut series = lib.series(
            SeriesOptions {
                encoding: Options::require(CodecId::ZSTD).with_dictionary(id),
                max_bytes: 1 << 20,
                ..config()
            },
            &permit,
        );
        let write = |writer: &mut RevisionSeries<'_, Compare>, i| {
            writer.retain(i, &bytes[..], Identity::of(&bytes), Boundary::Whole)
        };
        write(&mut series, 1)?;
        for (fault, unpublished, success) in [(Fault::Dictionary, 9, 2), (Fault::Block, 10, 3)] {
            fail.set(fault);
            assert!(matches!(
                write(&mut series, unpublished),
                Err(Error::Conflict)
            ));
            assert_eq!(series.stats(), SeriesStats::default());
            fail.set(Fault::None);
            write(&mut series, success)?;
        }
        let saved = write(&mut series, 4)?;
        assert_eq!(series.stats().reused_encodings, 1);
        saved.pin
    };
    let store = lib.into_store();
    for version in [9, 10] {
        assert!(matches!(
            store.get(
                Key::Manifest(Revision {
                    scope: SCOPE,
                    item: ITEM,
                    version
                }),
                2000
            ),
            Err(Error::Missing)
        ));
    }
    let reader = Library::new(Engine::default(), store);
    assert_eq!(reader.reader(latest, &permit).restore()?.as_ref(), bytes);
    Ok(())
}

#[test]
fn only_equal_plain_blocks_share_a_frame_and_results_match_one_off_retention() -> Result<()> {
    let mut bytes = Vec::new();
    let mut rng = 987654u32;
    for _ in 0..902 {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        let choice = rng % 33;
        let chunk = (0..32u32)
            .map(|i| choice.wrapping_add(i * 3) as u8)
            .collect::<Vec<_>>();
        bytes.extend_from_slice(&chunk);
    }
    let expected = Identity::of(&bytes);
    for encoding in [Options::default(), Options::require(CodecId::STORE)] {
        let mut control = Library::new(Engine::default(), MemoryStore::default());
        let mut cached = Library::new(Engine::default(), MemoryStore::default());
        let mut series = cached.series(
            SeriesOptions {
                encoding,
                max_bytes: 21 << 10,
                max_entries: 44,
                ..config()
            },
            &permit,
        );
        for (index, width) in [32, 64, 32, 12, 128, 2048, 32].into_iter().enumerate() {
            let version = index as u64 + 1;
            let id = Revision {
                scope: SCOPE,
                item: ITEM,
                version,
            };
            let settings = Retention {
                expected: Some(expected),
                boundary: Boundary::Fixed(width),
                encoding,
            };
            let a = control.retain(id, &bytes[..], settings, &permit)?;
            let b = series.retain(version, &bytes[..], expected, settings.boundary)?;
            assert_eq!(a.pin, b.pin);
            assert_eq!(
                (a.added_bytes, a.referenced_bytes, a.reused_chunks),
                (b.added_bytes, b.referenced_bytes, b.reused_chunks)
            );
            assert!(series.stats().entries <= 44 && series.stats().cache_bytes <= 21 << 10);
        }
        assert!(series.stats().reused_encodings > 1000);
    }
    Ok(())
}

#[test]
fn a_revocation_during_reread_denies_the_pending_version_and_clears_the_writer() -> Result<()> {
    use std::{cell::Cell, io::Read};
    struct Input<'a> {
        bytes: &'a [u8],
        live: &'a Cell<bool>,
    }
    impl Read for Input<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            self.live.set(false);
            self.bytes.read(out)
        }
    }
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let active = Cell::new(true);
    let token = |r: Revision, a| active.get() && permit(r, a);
    let data = b"please authorize every write".repeat(12);
    let id = Identity::of(&data);
    let settings = SeriesOptions {
        encoding: Options::default(),
        ..config()
    };
    let confirmed = {
        let mut series = lib.series(settings, &token);
        let first = series.retain(1, &data[..], id, Boundary::Whole)?;
        assert_eq!(series.stats().entries, 1);
        let input = Input {
            bytes: &data,
            live: &active,
        };
        assert!(matches!(
            series.retain(2, input, id, Boundary::Whole),
            Err(custom_compression::Error::Denied)
        ));
        assert_eq!(series.stats(), SeriesStats::default());
        first.pin
    };
    assert_eq!(lib.reader(confirmed, &permit).restore()?.as_ref(), data);
    let store = lib.into_store();
    let next = Revision {
        version: 2,
        ..confirmed.revision
    };
    assert!(matches!(
        store.get(Key::Manifest(next), 999),
        Err(custom_compression::Error::Missing)
    ));
    Ok(())
}
