use super::*;
use std::io::{Read, Seek, SeekFrom};

#[test]
fn revisiting_job_blocks_uses_only_the_handles_verified_cache() {
    let (bytes, receipt) = pack_one();
    let engine = Engine::default();
    let mut reader = engine
        .open_job(Cursor::new(bytes), receipt.root, gate())
        .unwrap();
    for (size, blocks, reads) in [(10, 2, 2), (9, 2, 4), (10, 1, 4), (10, 0, 4), (0, 2, 4)] {
        let mut file = reader
            .entry_file(0, 2)
            .unwrap()
            .with_cache_limits(size, blocks);
        for at in [0, 10, 5, 11] {
            file.seek(SeekFrom::Start(at)).unwrap();
            let mut dst = [0; 2];
            file.read_exact(&mut dst).unwrap();
            assert_eq!(&dst, &b"planeplanechart"[at as usize..at as usize + 2]);
            let state = file.cache_stats();
            assert!(state.bytes <= size && state.blocks <= blocks);
            assert!(state.peak_bytes <= size && state.peak_blocks <= blocks);
        }
        assert_eq!(file.stats().chunks, reads);
        assert_eq!(file.stats().stored_bytes, 65 * reads);
        assert_eq!(file.cache_stats().hits, 4 - reads);
        if reads == 2 {
            let cache = file.cache_stats();
            assert_eq!((cache.blocks, cache.bytes, cache.evictions), (2, 10, 0));
        }
    }
    assert_eq!(reader.verify().unwrap(), receipt);
}

fn varied() -> (Vec<u8>, JobReceipt) {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(
            R,
            &b"ABCDEabcde12345!@#$%"[..],
            Retention::default(),
            &allow,
        )
        .unwrap()
        .pin;
    let mut packed = Vec::new();
    let receipt = lib
        .export_to_staging(JOB, &[Selection::Original(pin)], raw(), gate(), &mut packed)
        .unwrap();
    (packed, receipt)
}

#[test]
fn fifo_does_not_promote_hits_or_cross_file_handles() {
    let (bytes, receipt) = varied();
    let engine = Engine::default();
    let mut reader = engine
        .open_job(Cursor::new(&bytes), receipt.root, gate())
        .unwrap();
    for _ in 0..2 {
        let mut file = reader
            .entry_file(0, 3)
            .unwrap()
            .with_cache_limits(usize::MAX, 2);
        for (start, expected, misses) in [
            (0, b'A', 1),
            (5, b'a', 2),
            (0, b'A', 2),
            (10, b'1', 3),
            (5, b'a', 3),
            (0, b'A', 4),
        ] {
            file.seek(SeekFrom::Start(start)).unwrap();
            let mut out = [0];
            file.read_exact(&mut out).unwrap();
            assert_eq!(out, [expected]);
            assert_eq!(file.stats().chunks, misses);
        }
        let stats = file.cache_stats();
        assert_eq!(
            (stats.blocks, stats.bytes, stats.evictions, stats.hits),
            (2, 10, 2, 2)
        );
        let file = file.with_cache_limits(usize::MAX, usize::MAX);
        assert_eq!(file.cache_stats(), JobCacheStats::default());
        assert_eq!(file.stats().chunks, 4);
    }
}

#[test]
fn retained_blocks_are_discarded_on_failure_at_read_or_seek() {
    use custom_compression::Control;
    let (bytes, receipt) = varied();
    let control = Control::default();
    let engine = Engine::default().with_control(control.clone());
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Status {
        Active,
        Expired,
        Superseded,
        Withdrawn,
        InvalidSeek,
        Cancelled,
    }
    use Status::*;
    let state = Cell::new(Active);
    let gate = JobGate {
        current: &|job| {
            (job == JOB).then_some(Current {
                now: if state.get() == Expired {
                    JOB.expires
                } else {
                    JOB.issued
                },
                generation: JOB.generation + u64::from(state.get() == Superseded),
            })
        },
        authorize: &|r, a| {
            state.get() != Withdrawn && r == R && a == Access::OfflineOriginal { job: JOB.id }
        },
    };
    let mut reader = engine
        .open_job(Cursor::new(bytes), receipt.root, gate)
        .unwrap();
    let mut file = reader
        .entry_file(0, 10)
        .unwrap()
        .with_cache_limits(1024, 16);
    for failure in [Expired, Superseded, Withdrawn, InvalidSeek, Cancelled] {
        file.rewind().unwrap();
        let mut original = [0; 10];
        file.read_exact(&mut original).unwrap();
        assert_eq!(&original, b"ABCDEabcde");
        assert_eq!(file.cache_stats().blocks, 2);
        file.rewind().unwrap();
        state.set(failure);
        let mut buf = [99; 10];
        if failure == InvalidSeek {
            assert!(file.seek(SeekFrom::Current(-1)).is_err());
        } else {
            if failure == Cancelled {
                control.cancel()
            }
            assert!(file.read(&mut buf).is_err());
        }
        assert_eq!(buf, [99; 10]);
        assert_eq!(
            (file.cache_stats().blocks, file.cache_stats().bytes),
            (0, 0)
        );
        state.set(Active);
    }
    assert_eq!(file.stats().chunks, 10);
}

#[test]
fn an_oversized_block_remains_transient_and_a_failed_multiblock_read_releases_nothing() {
    let (lib, pin) = setup();
    let mut data = Vec::new();
    let list = [JobItem::new(
        Selection::Original(pin),
        StreamOptions {
            block_size: 15,
            ..raw()
        },
    )
    .with_ends(&[2, 12, 15])];
    let receipt = lib
        .export_plan_to_staging(JOB, &list, gate(), &mut data)
        .unwrap();
    let engine = Engine::default();
    let mut reader = engine
        .open_job(Cursor::new(&data), receipt.root, gate())
        .unwrap();
    let mut file = reader.entry_file(0, 15).unwrap().with_cache_limits(5, 4);
    let mut buf = [0u8; 15];
    file.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"planeplanechart");
    assert_eq!(
        (file.cache_stats().bytes, file.cache_stats().blocks),
        (5, 2)
    );
    file.rewind().unwrap();
    file.read_exact(&mut buf).unwrap();
    assert_eq!(file.stats().chunks, 4);
    assert_eq!(file.cache_stats().hits, 2);

    let limit = Engine::new(Limits {
        max_read_work: 11,
        ..Limits::default()
    });
    let mut reader = limit
        .open_job(Cursor::new(&data), receipt.root, gate())
        .unwrap();
    let mut file = reader.entry_file(0, 15).unwrap().with_cache_limits(15, 3);
    file.read_exact(&mut buf[..2]).unwrap();
    file.rewind().unwrap();
    buf.fill(99);
    assert!(file.read(&mut buf).is_err());
    assert_eq!(buf, [99; 15]);
    assert_eq!(file.stream_position().unwrap(), 0);
    assert_eq!(file.cache_stats().blocks, 0);
    assert_eq!(file.stats().output_bytes, 2);
}

#[test]
fn cached_bytes_are_immutable_and_full_verification_rereads_the_pack() {
    struct MutableSource<'a> {
        data: Cursor<Vec<u8>>,
        damage: &'a Cell<bool>,
    }
    impl Seek for MutableSource<'_> {
        fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
            self.data.seek(from)
        }
    }
    impl Read for MutableSource<'_> {
        fn read(&mut self, dst: &mut [u8]) -> std::io::Result<usize> {
            if self.damage.replace(false) {
                self.data.get_mut()[4 + 56] ^= 1;
            }
            self.data.read(dst)
        }
    }
    let (bytes, receipt) = pack_one();
    let engine = Engine::default();
    let damage = Cell::new(false);
    let src = MutableSource {
        data: Cursor::new(bytes),
        damage: &damage,
    };
    let mut pack = engine.open_job(src, receipt.root, gate()).unwrap();
    {
        let mut file = pack.entry_file(0, 15).unwrap().with_cache_limits(10, 2);
        let mut buf = [0; 5];
        file.read_exact(&mut buf).unwrap();
        damage.set(true);
        file.seek(SeekFrom::Start(10)).unwrap();
        file.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"chart");
        assert!(!damage.get());
        file.rewind().unwrap();
        file.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"plane");
        assert_eq!(file.cache_stats().hits, 1);
    }
    assert!(pack.verify().is_err());
    assert!(pack.read_range(0, 0..5).is_err());
}

#[test]
fn standard_helpers_release_verified_blocks_on_short_input_and_invalid_text() {
    let (bytes, receipt) = pack_one();
    let engine = Engine::default();
    let mut pack = engine
        .open_job(Cursor::new(bytes), receipt.root, gate())
        .unwrap();
    let mut file = pack.entry_file(0, 7).unwrap().with_cache_limits(10, 2);
    let mut out = [0; 16];
    let err = file.read_exact(&mut out).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    assert_eq!(file.cache_stats().peak_blocks, 2);
    assert_eq!(file.cache_stats().blocks, 0);

    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(R, &b"abcde\xff"[..], Retention::default(), &allow)
        .unwrap()
        .pin;
    let mut target = Vec::new();
    let receipt = lib
        .export_to_staging(JOB, &[Selection::Original(pin)], raw(), gate(), &mut target)
        .unwrap();
    let mut reader = engine
        .open_job(Cursor::new(target), receipt.root, gate())
        .unwrap();
    let mut file = reader.entry_file(0, 4).unwrap().with_cache_limits(6, 2);
    let mut text = String::from("kept");
    let err = file.read_to_string(&mut text).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(text, "kept");
    assert_eq!(
        (file.cache_stats().blocks, file.cache_stats().peak_blocks),
        (0, 2)
    );
    file.rewind().unwrap();
    let mut data = Vec::new();
    assert_eq!(file.read_to_end(&mut data).unwrap(), 6);
    assert_eq!(data, b"abcde\xff");
    assert_eq!(file.cache_stats().blocks, 2);
}
