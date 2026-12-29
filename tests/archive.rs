use custom_compression::{Engine, Identity, StreamOptions};
use std::io::{self, Read};

struct Short<R>(R);
impl<R: Read> Read for Short<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = b.len().min(13);
        self.0.read(&mut b[..n])
    }
}

#[test]
fn a_nonseekable_source_and_sink_recover_even_when_reads_are_short() {
    let engine = Engine::default();
    let opt = StreamOptions {
        block_size: 1000,
        ..StreamOptions::default()
    };
    for data in [vec![], vec![4; 1000], b"part 6343\r\n".repeat(1001)] {
        let mut archive = Vec::new();
        let written = engine.pack(Short(&data[..]), &mut archive, opt).unwrap();
        assert_eq!(written.original, Identity::of(&data));
        assert_eq!(written.stored_len, archive.len() as u64);
        assert_eq!(written.blocks as usize, data.len().div_ceil(1000));
        let mut stage = Vec::new();
        let received = engine
            .unpack_to_staging(Short(&archive[..]), &mut stage, Some(written.original))
            .unwrap();
        assert_eq!(received, written);
        assert_eq!(stage, data);
    }
}

use custom_compression::{CodecId, Error, Limits, Options};
use std::io::{Cursor, Seek, SeekFrom};

struct Counted<R> {
    data: R,
    read: u64,
}
impl<R: Read> Read for Counted<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.data.read(b)?;
        self.read += n as u64;
        Ok(n)
    }
}
impl<R: Seek> Seek for Counted<R> {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        self.data.seek(p)
    }
}

#[test]
fn two_crossing_blocks_are_sufficient_even_if_a_distant_block_is_corrupt() {
    let engine = Engine::default();
    let data = (0..400_000).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    let mut archive = Vec::new();
    let opt = StreamOptions {
        block_size: 10_000,
        encoding: Options::require(CodecId::STORE),
    };
    let receipt = engine.pack(&data[..], &mut archive, opt).unwrap();
    archive[800] ^= 1;
    let mut storage = Counted {
        data: Cursor::new(archive.clone()),
        read: 0,
    };
    let mut reader = engine.open_archive(&mut storage, receipt.root).unwrap();
    assert_eq!(reader.receipt(), receipt);
    let section = reader.read_range(289_990..290_008).unwrap();
    assert_eq!(section.bytes, &data[289_990..290_008]);
    assert_eq!(section.chunks, 2);
    assert!(storage.read < 25_000);
    let mut reader = engine
        .open_archive(Cursor::new(&archive), receipt.root)
        .unwrap();
    assert!(matches!(reader.read_range(1..2), Err(Error::Integrity)));
    assert!(
        engine
            .unpack_to_staging(&archive[..], io::sink(), Some(receipt.original))
            .is_err()
    );
    assert!(engine.open_archive(Cursor::new(&archive), [0; 32]).is_err());
}

#[test]
fn a_cancelled_stream_never_reports_success_or_writes_a_second_block() {
    use custom_compression::Control;
    struct Stage(Vec<u8>, Control);
    impl io::Write for Stage {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.extend_from_slice(b);
            self.1.cancel();
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut raw = Vec::new();
    let engine = Engine::default();
    let data = b"abcd".repeat(400);
    let receipt = engine
        .pack(
            &data[..],
            &mut raw,
            StreamOptions {
                block_size: 400,
                ..StreamOptions::default()
            },
        )
        .unwrap();
    let control = Control::default();
    let mut stage = Stage(Vec::new(), control.clone());
    let scoped = engine.clone().with_control(control);
    assert!(matches!(
        scoped.unpack_to_staging(&raw[..], &mut stage, Some(receipt.original)),
        Err(Error::Cancelled)
    ));
    assert_eq!(stage.0, &data[..400]);
    assert!(matches!(
        scoped.open_archive(Cursor::new(&raw), receipt.root),
        Err(Error::Cancelled)
    ));
    let mut sink = Vec::new();
    assert!(matches!(
        scoped.pack(&data[..], &mut sink, StreamOptions::default()),
        Err(Error::Cancelled)
    ));
    assert!(sink.is_empty());
}

#[test]
fn budget_is_checked_while_reading_a_block() {
    use custom_compression::Control;
    let tiny = Engine::new(Limits {
        max_total_bytes: 5,
        ..Default::default()
    });
    let mut src = Cursor::new(vec![1; 1024]);
    let err = tiny
        .pack(&mut src, io::sink(), StreamOptions::default())
        .unwrap_err();
    assert!(matches!(err, Error::Limit("original bytes")));
    assert_eq!(src.position(), 6);
    struct Pause(Control, bool);
    impl Read for Pause {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            assert!(!self.1, "read after cancellation");
            self.1 = true;
            self.0.cancel();
            Err(io::ErrorKind::Interrupted.into())
        }
    }
    let token = Control::default();
    let engine = Engine::default().with_control(token.clone());
    assert!(matches!(
        engine.pack(
            Pause(token.clone(), false),
            io::sink(),
            StreamOptions::default()
        ),
        Err(Error::Cancelled)
    ));
    let token = Control::default();
    let engine = Engine::default().with_control(token.clone());
    assert!(matches!(
        engine.unpack_to_staging(Pause(token, false), io::sink(), None),
        Err(Error::Cancelled)
    ));
}

#[test]
fn a_standard_seekable_file_can_be_read_one_byte_at_a_time() {
    let engine = Engine::default();
    let bytes = b"DCBA3210".repeat(60);
    let mut encoded = vec![];
    let receipt = engine
        .pack(
            &bytes[..],
            &mut encoded,
            StreamOptions {
                block_size: 80,
                ..Default::default()
            },
        )
        .unwrap();
    let mut storage = Counted {
        data: Cursor::new(encoded),
        read: 0,
    };
    {
        let archive = engine.open_archive(&mut storage, receipt.root).unwrap();
        let mut file = archive.into_file();
        assert_eq!(file.seek(SeekFrom::End(-170)).unwrap(), 310);
        let mut buf = [0; 80];
        for b in &mut buf {
            file.read_exact(std::slice::from_mut(b)).unwrap();
        }
        assert_eq!(&buf[..], &bytes[310..390]);
        assert_eq!(file.stream_position().unwrap(), 390);
        assert!(file.seek(SeekFrom::Current(i64::MIN)).is_err());
        assert_eq!(file.seek(SeekFrom::Start(u64::MAX)).unwrap(), u64::MAX);
        assert_eq!(file.read(&mut buf).unwrap(), 0);
        assert!(file.seek(SeekFrom::Current(1)).is_err());
        file.seek(SeekFrom::End(-1)).unwrap();
        assert_eq!(file.read(&mut buf).unwrap(), 1);
        assert_eq!(buf[0], *bytes.last().unwrap());
    }
    assert!(storage.read <= 88 + 40 * 6 + 3 * (80 + 64));
}

const V: &[u8] = include_bytes!("../vectors/plain.ccs");
fn raw() -> StreamOptions {
    StreamOptions {
        block_size: 3,
        encoding: Options::require(CodecId::STORE),
    }
}
#[test]
fn a_reference_archive_rejects_every_truncation_single_byte_error_and_suffix() {
    let engine = Engine::default();
    let mut output = Vec::new();
    let r = engine.pack(&b"abc"[..], &mut output, raw()).unwrap();
    assert_eq!(V, output);
    let bad = |data: &[u8]| {
        assert!(engine.unpack_to_staging(data, io::sink(), None).is_err());
        if let Ok(mut reader) = engine.open_archive(Cursor::new(data), r.root) {
            assert!(reader.read_range(0..3).is_err());
        }
    };
    for i in 0..V.len() {
        bad(&V[..i]);
        let mut input = V.to_vec();
        input[i] ^= 1;
        bad(&input);
    }
    output.push(0);
    bad(&output);
    assert!(
        engine
            .unpack_to_staging(V, io::sink(), Some(Identity::of(b"xyz")))
            .is_err()
    );
    let mut reader = engine.open_archive(Cursor::new(V), r.root).unwrap();
    assert!(reader.read_range(3..3).unwrap().bytes.is_empty());
    assert!(reader.read_range(0..4).is_err());
    assert!(
        reader
            .read_range(std::ops::Range { start: 3, end: 2 })
            .is_err()
    );
}

#[test]
fn caps_hold_for_streaming_and_random_access() {
    let d = Limits::default();
    let r = Engine::default()
        .pack(&b"abc"[..], io::sink(), raw())
        .unwrap();
    for limits in [
        Limits {
            max_stored_bytes: 194,
            ..d
        },
        Limits {
            max_total_bytes: 2,
            ..d
        },
        Limits { max_chunks: 0, ..d },
        Limits {
            max_encoded_block: 62,
            ..d
        },
        Limits { max_block: 2, ..d },
    ] {
        let mut dest = Vec::new();
        let engine = Engine::new(limits);
        assert!(engine.pack(&b"abc"[..], io::sink(), raw()).is_err());
        assert!(engine.unpack_to_staging(V, &mut dest, None).is_err());
        assert!(dest.is_empty());
        assert!(engine.open_archive(Cursor::new(V), r.root).is_err());
    }
    let mut short = Cursor::new(b"CCS1\xff\xff\xff\xff");
    assert!(matches!(
        Engine::default().unpack_to_staging(&mut short, io::sink(), None),
        Err(Error::Limit(_))
    ));
    let engine = Engine::new(Limits {
        max_range_bytes: 2,
        ..d
    });
    let mut reader = engine.open_archive(Cursor::new(V), r.root).unwrap();
    assert!(matches!(reader.read_range(0..3), Err(Error::Limit(_))));
    assert_eq!(reader.read_range(1..3).unwrap().bytes, b"bc");
    let timed = engine.with_control(custom_compression::Control::until(std::time::Instant::now()));
    assert!(matches!(
        timed.unpack_to_staging(V, io::sink(), None),
        Err(Error::Limit("deadline"))
    ));
}

#[test]
fn budget_for_multiple_blocks_applies_before_the_next_block_can_escape() {
    let mut encoded = vec![];
    Engine::default()
        .pack(&b"abcdef"[..], &mut encoded, raw())
        .unwrap();
    let mut stage = vec![];
    let engine = Engine::new(Limits {
        max_total_bytes: 5,
        ..Default::default()
    });
    assert!(matches!(
        engine.unpack_to_staging(&encoded[..], &mut stage, None),
        Err(Error::Limit(_))
    ));
    assert_eq!(stage, b"abc");
}

#[test]
fn segments_are_independent_and_checked_by_the_callers_schema() {
    let e = Engine::default();
    let mut data = vec![];
    let mut writer = e.segment_writer(&mut data).unwrap();
    let a = b"part,qty\nA,15\n";
    let b = b"part,qty\nB,2\nC,3\n";
    writer.push(a, Options::default()).unwrap();
    writer.push(b, Options::default()).unwrap();
    let r = writer.finish().unwrap();
    let mut reader = e.open_archive(Cursor::new(&data), r.root).unwrap();
    assert_eq!(reader.segment_span(0).unwrap(), 0..a.len() as u64);
    let second = reader
        .read_segment(1, |bytes| {
            if !bytes.starts_with(b"part,qty\n") {
                return Err(Error::Invalid("column names"));
            }
            Ok(bytes.to_vec())
        })
        .unwrap();
    assert_eq!(second, b);
    assert!(
        reader
            .read_segment(0, |_| Err::<(), _>(Error::Invalid("schema")))
            .is_err()
    );
    assert!(reader.read_segment(2, |_| Ok(())).is_err());
    let mut writer = e.segment_writer(io::sink()).unwrap();
    writer.push(a, Options::default()).unwrap();
    assert!(writer.push(&[], Options::default()).is_err());
    assert!(writer.finish().is_err());
}

#[test]
fn a_tiny_crossing_read_still_counts_decoded_work() {
    let mut bytes = vec![];
    let r = Engine::default()
        .pack(&b"abcdef"[..], &mut bytes, raw())
        .unwrap();
    let e = Engine::new(Limits {
        max_read_work: 5,
        ..Default::default()
    });
    let mut reader = e.open_archive(Cursor::new(&bytes), r.root).unwrap();
    assert_eq!(reader.read_range(0..1).unwrap().bytes, b"a");
    assert!(matches!(
        reader.read_range(2..4),
        Err(Error::Limit("read work"))
    ));
    let e = Engine::new(Limits {
        max_read_work: 2,
        ..Default::default()
    });
    let mut reader = e.open_archive(Cursor::new(&bytes), r.root).unwrap();
    assert!(reader.read_segment(0, |_| Ok(())).is_err());
    assert!(reader.into_file().read(&mut [0]).is_err());
}

#[test]
fn a_cancelling_interrupted_or_short_writer_is_not_retried() {
    use custom_compression::Control;
    struct Stop(Control, bool, usize);
    impl io::Write for Stop {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.2 += 1;
            if self.2 > 1 {
                return Err(io::Error::other("write after cancellation"));
            }
            self.0.cancel();
            if self.1 {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(b.len().min(1))
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    for interrupted in [false, true] {
        let control = Control::default();
        let engine = Engine::default().with_control(control.clone());
        let mut sink = Stop(control, interrupted, 0);
        assert!(matches!(
            engine.pack(&b"abc"[..], &mut sink, raw()),
            Err(Error::Cancelled)
        ));
        assert_eq!(sink.2, 1);
        let control = Control::default();
        let engine = Engine::default().with_control(control.clone());
        let mut sink = Stop(control, interrupted, 0);
        assert!(matches!(
            engine.unpack_to_staging(V, &mut sink, None),
            Err(Error::Cancelled)
        ));
        assert_eq!(sink.2, 1);
    }
}

#[test]
fn even_a_consistently_pinned_index_cannot_describe_an_impossible_block() {
    use sha2::{Digest as _, Sha256};
    let mut v = Vec::from(b"CCS1".as_slice());
    v.extend(1u32.to_le_bytes());
    v.push(7);
    v.extend(0u32.to_le_bytes());
    let mut entry = 1u32.to_le_bytes().to_vec();
    entry.extend(1u32.to_le_bytes());
    entry.extend(custom_compression::digest(&[7]));
    v.extend(&entry);
    let mut footer = 1u32.to_le_bytes().to_vec();
    footer.extend(1u64.to_le_bytes());
    footer.extend(custom_compression::digest(&[7]));
    let root = Sha256::new()
        .chain_update(b"CCS1")
        .chain_update(&entry)
        .chain_update(&footer)
        .chain_update(b"CEND")
        .finalize();
    v.extend(&footer);
    v.extend(root);
    v.extend(b"CEND");
    assert!(
        Engine::default()
            .open_archive(Cursor::new(v), root.into())
            .is_err()
    );
}

#[cfg(any(feature = "file-store", feature = "cli"))]
#[test]
fn a_measured_disk_file_uses_the_directory_and_only_intersecting_blocks() {
    let data = (0..400_000u32).map(|n| (n % 251) as u8).collect::<Vec<_>>();
    let mut file = tempfile::tempfile().unwrap();
    let engine = Engine::default();
    let receipt = engine
        .pack(
            &data[..],
            &mut file,
            StreamOptions {
                block_size: 10_000,
                encoding: Options::require(CodecId::STORE),
            },
        )
        .unwrap();
    file.sync_all().unwrap();
    let mut input = Counted {
        data: file,
        read: 0,
    };
    let mut reader = engine.open_archive(&mut input, receipt.root).unwrap();
    let result = reader.read_range(289_990..290_008).unwrap();
    assert_eq!(result.bytes, &data[289_990..290_008]);
    assert_eq!(result.chunks, 2);
    assert_eq!(input.read, 88 + 40 * 40 + 2 * 10_064);
    assert_eq!(input.read, 21_816);
}

#[test]
fn partial_read_reports_amplification_and_checks_the_entire_budget_before_io() {
    let original = b"0123456789abc";
    let mut file = Vec::new();
    let receipt = Engine::default()
        .pack(
            &original[..],
            &mut file,
            StreamOptions {
                block_size: 5,
                ..Default::default()
            },
        )
        .unwrap();
    let full = Engine::default();
    let archive = full.open_archive(Cursor::new(&file), receipt.root).unwrap();
    for (request, expected) in [
        (0..1, 0..5),
        (4..6, 0..10),
        (5..10, 5..10),
        (7..12, 5..13),
        (12..13, 10..13),
        (13..13, 13..13),
    ] {
        assert_eq!(archive.decoded_span(request).unwrap(), expected);
    }
    assert!(archive.decoded_span(3..14).is_err());
    assert!(
        archive
            .decoded_span(std::ops::Range { start: 4, end: 3 })
            .is_err()
    );
    let mut empty = Vec::new();
    let none = full
        .pack(&b""[..], &mut empty, StreamOptions::default())
        .unwrap();
    let reader = full.open_archive(Cursor::new(empty), none.root).unwrap();
    assert_eq!(reader.decoded_span(0..0).unwrap(), 0..0);
    assert!(reader.decoded_span(0..1).is_err());
    let limited = Engine::new(Limits {
        max_read_work: 9,
        ..Limits::default()
    });
    let mut storage = Counted {
        data: Cursor::new(file),
        read: 0,
    };
    {
        let mut reader = limited.open_archive(&mut storage, receipt.root).unwrap();
        assert!(matches!(
            reader.read_range(4..6),
            Err(Error::Limit("read work"))
        ));
    }
    let opened = storage.read;
    limited.open_archive(&mut storage, receipt.root).unwrap();
    assert_eq!(storage.read, 2 * opened);
}

#[test]
fn individual_archive_caps_reserve_the_footer_and_never_weaken_engine_limits() {
    let engine = Engine::default();
    let options = Options::require(CodecId::STORE);
    let mut dest = Vec::new();
    assert!(matches!(
        engine.segment_writer_bounded(&mut dest, 87),
        Err(Error::Limit(_))
    ));
    assert!(dest.is_empty());
    let mut writer = engine
        .segment_writer_bounded(&mut dest, 88 + 104 + 2)
        .unwrap();
    writer.push(b"ok", options).unwrap();
    assert_eq!(writer.finish().unwrap().stored_len, 194);
    let mut out = Vec::new();
    let mut writer = engine.segment_writer_bounded(&mut out, 193).unwrap();
    assert!(matches!(
        writer.push(b"ok", options),
        Err(Error::Limit("stored bytes"))
    ));
    assert!(writer.finish().is_err());
    assert_eq!(out, b"CCS1");
    let engine = Engine::new(Limits {
        max_stored_bytes: 193,
        ..Default::default()
    });
    let mut writer = engine.segment_writer_bounded(io::sink(), u64::MAX).unwrap();
    assert!(matches!(
        writer.push(b"ok", options),
        Err(Error::Limit("stored bytes"))
    ));
}

#[test]
fn verifying_staged_segments_before_the_footer_rejects_a_changed_source() {
    let engine = Engine::default();
    let mut good = Vec::new();
    let expected = Identity::of(b"approved signal");
    let mut writer = engine.segment_writer(&mut good).unwrap();
    writer.push(b"approved ", Options::default()).unwrap();
    writer.push(b"signal", Options::default()).unwrap();
    let receipt = writer.finish_verified(expected).unwrap();
    assert_eq!(receipt.original, expected);
    assert!(good.ends_with(b"CEND"));
    for other in [
        Identity::of(b"approved Signal"),
        Identity { len: 1, ..expected },
    ] {
        let mut bad = Vec::new();
        let mut writer = engine.segment_writer(&mut bad).unwrap();
        writer.push(b"approved ", Options::default()).unwrap();
        writer.push(b"signal", Options::default()).unwrap();
        assert!(matches!(
            writer.finish_verified(other),
            Err(Error::Integrity)
        ));
        assert_eq!(&good[..bad.len()], bad);
        assert_eq!(bad.len() + 4 + 2 * 40 + 80, good.len());
        assert!(
            engine
                .open_archive(Cursor::new(&bad), receipt.root)
                .is_err()
        );
    }
}
