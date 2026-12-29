use super::*;
use compression_formats::audio::{PCM_DELTA, PcmDelta, WaveOptions};
use custom_compression::{CodecId, Identity, Options};
use std::io::Cursor;

fn encoder(wav: &Wave<'_>) -> Engine {
    let mut engine = Engine::default();
    engine
        .register_transform(PCM_DELTA, PcmDelta::new(wav.format()).unwrap())
        .unwrap();
    engine
}
fn decoder() -> Engine {
    let mut engine = Engine::default();
    engine
        .register_transform(PCM_DELTA, PcmDelta::reader())
        .unwrap();
    engine
}
fn options(frames_per_block: u32) -> WaveOptions {
    WaveOptions {
        frames_per_block,
        samples: Options::require(CodecId::STORE).with_transform(PCM_DELTA),
        ..WaveOptions::default()
    }
}

#[test]
fn one_wave_archive_keeps_original_and_seekable_samples_even_with_odd_chunks() {
    let pcm = channel_fixture(24, 3, 333);
    let bytes = wave(24, 3, &pcm);
    let wave = Wave::open(&bytes, FormatLimits::default()).unwrap();
    let mut wire = Vec::new();
    let receipt = wave
        .pack_to_staging(&encoder(&wave), &mut wire, options(64))
        .unwrap();
    assert_eq!(receipt.original, Identity::of(&bytes));
    assert_eq!(receipt.blocks, 8);
    assert_eq!(receipt.stored_len, wire.len() as u64);
    let engine = decoder();
    let mut archive = engine
        .open_archive(Cursor::new(&wire), receipt.root)
        .unwrap();
    assert_eq!(archive.segment_span(1).unwrap(), 60..636);
    let read = archive
        .read_range(wave.sample_range(126..131).unwrap())
        .unwrap();
    assert_eq!(read.bytes, pcm[126 * 9..131 * 9]);
    assert_eq!(read.chunks, 2);
    let mut restored = Vec::new();
    assert_eq!(
        engine
            .unpack_to_staging(wire.as_slice(), &mut restored, Some(receipt.original))
            .unwrap(),
        receipt
    );
    assert_eq!(restored, bytes);
}

#[test]
fn archived_wave_opens_with_just_the_trusted_root_and_skips_unrelated_samples() {
    use compression_formats::audio::WaveArchive;
    let pcm = channel_fixture(16, 2, 4000);
    let bytes = wave(16, 2, &pcm);
    let wave = Wave::open(&bytes, FormatLimits::default()).unwrap();
    let mut wire = Vec::new();
    let receipt = wave
        .pack_to_staging(&encoder(&wave), &mut wire, options(1000))
        .unwrap();
    let first = 8 + u32::from_le_bytes(wire[4..8].try_into().unwrap()) as usize;
    wire[first + 4 + 56 + 20] ^= 4;
    let engine = decoder();
    let reader = engine
        .open_archive(Cursor::new(&wire), receipt.root)
        .unwrap();
    let mut opened = WaveArchive::open(reader, FormatLimits::default()).unwrap();
    assert_eq!(opened.format(), wave.format());
    assert_eq!(opened.frames(), 4000);
    assert_eq!(opened.inspection().chunks, 2);
    assert_eq!(
        opened.inspection().decoded_bytes,
        bytes.len() as u64 - 16000
    );
    let r = opened.read_frames(2001..2007).unwrap();
    assert_eq!(r.bytes, pcm[2001 * 4..2007 * 4]);
    assert_eq!(r.chunks, 1);
    assert!(matches!(
        opened.read_frames(950..1050),
        Err(Error::Integrity)
    ));
    assert!(opened.read_frames(0..0).is_err());
    assert!(opened.read_frames(2..u64::MAX).is_err());
    assert!(
        engine
            .unpack_to_staging(wire.as_slice(), std::io::sink(), Some(receipt.original))
            .is_err()
    );
}

#[test]
fn every_integer_layout_survives_short_blocks_and_both_sides_of_a_cut() {
    use compression_formats::audio::WaveArchive;
    use custom_compression::Limits;
    for bits in [8, 16, 24, 32] {
        for channels in 1..=8 {
            let pcm = channel_fixture(bits, channels, 59);
            let input = wave(bits, channels, &pcm);
            let wav = Wave::open(&input, FormatLimits::default()).unwrap();
            let stride = wav.format().frame_bytes();
            let mut engine = Engine::new(Limits {
                max_block: stride * 5 + stride - 1,
                ..Default::default()
            });
            engine
                .register_transform(PCM_DELTA, PcmDelta::new(wav.format()).unwrap())
                .unwrap();
            let mut file = Vec::new();
            let receipt = wav
                .pack_to_staging(&engine, &mut file, options(u32::MAX))
                .unwrap();
            let verify = decoder();
            let mut restored = Vec::new();
            assert_eq!(
                verify
                    .unpack_to_staging(&file[..], &mut restored, Some(receipt.original))
                    .unwrap(),
                receipt
            );
            assert_eq!(restored, input);
            let reader = verify
                .open_archive(Cursor::new(file), receipt.root)
                .unwrap();
            let mut archive = WaveArchive::open(reader, FormatLimits::default()).unwrap();
            assert_eq!(archive.frames(), 59);
            for (start, end, chunks) in [
                (0, 1, 1),
                (4, 5, 1),
                (5, 10, 1),
                (4, 11, 3),
                (54, 59, 2),
                (58, 59, 1),
                (0, 59, 12),
            ] {
                let actual = archive.read_frames(start..end).unwrap();
                assert_eq!(actual.chunks, chunks);
                assert_eq!(
                    actual.bytes,
                    &pcm[start as usize * stride..end as usize * stride]
                );
            }
        }
    }
}

#[test]
fn approval_of_a_clip_does_not_include_source_metadata_or_other_samples() {
    use compression_formats::audio::WaveArchive;
    let pcm = channel_fixture(8, 1, 1111);
    let file = wave(8, 1, &pcm);
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let stored = lib
        .retain(rev(3), file.as_slice(), Retention::default(), &allow)
        .unwrap();
    let limits = FormatLimits::default();
    let source = Wave::open(&file, limits).unwrap();
    let clip = source.clip(3..301).unwrap();
    let view = clip.prepare(&mut lib, stored.pin, &allow).unwrap();
    let permission = |pin, action| pin == rev(3) && action == Access::View(view.pin.recipe);
    let restricted = lib.reader(stored.pin, &permission);
    assert!(matches!(restricted.restore(), Err(Error::Denied)));
    let approved = restricted.view(view.pin).unwrap();
    let wav = Wave::open(approved.as_ref(), limits).unwrap();
    let mut wire = Vec::new();
    let receipt = wav
        .pack_to_staging(&encoder(&wav), &mut wire, options(100))
        .unwrap();
    assert_eq!(receipt.original, Identity::of(clip.bytes()));
    assert_eq!(receipt.blocks, 4);
    let engine = decoder();
    let reader = engine
        .open_archive(Cursor::new(&wire), receipt.root)
        .unwrap();
    let mut archived = WaveArchive::open(reader, limits).unwrap();
    assert_eq!(archived.inspection().decoded_bytes, 44);
    assert_eq!(archived.read_frames(0..298).unwrap().bytes, pcm[3..301]);
    assert!(archived.read_frames(0..299).is_err());
    let mut restored = Vec::new();
    engine
        .unpack_to_staging(&wire[..], &mut restored, Some(receipt.original))
        .unwrap();
    assert_eq!(restored, clip.bytes());
    assert!(!restored.windows(7).any(|b| b == b"private"));
    assert!(matches!(
        lib.reader(stored.pin, &|_, _| false).view(view.pin),
        Err(Error::Denied)
    ));
}

#[test]
fn work_caps_charge_whole_segments_and_headers_even_when_only_one_byte_is_needed() {
    use compression_formats::audio::WaveArchive;
    use custom_compression::{Control, StreamOptions};
    let bytes = wave(8, 1, &[128; 601]);
    let limits = FormatLimits::default();
    let wav = Wave::open(&bytes, limits).unwrap();
    let mut file = Vec::new();
    let receipt = wav
        .pack_to_staging(&encoder(&wav), &mut file, options(200))
        .unwrap();
    let control = Control::default();
    let engine = decoder().with_control(control.clone());
    let open = |l| {
        WaveArchive::open(
            engine
                .open_archive(Cursor::new(&file), receipt.root)
                .unwrap(),
            l,
        )
    };
    for small in [
        FormatLimits {
            max_parts: receipt.blocks as usize - 1,
            ..limits
        },
        FormatLimits {
            max_input_bytes: bytes.len() - 1,
            ..limits
        },
        FormatLimits {
            max_decoded_bytes: 78,
            ..limits
        },
    ] {
        assert!(matches!(open(small), Err(Error::Limit(_))));
    }
    let mut w = open(FormatLimits {
        max_decoded_bytes: 200,
        max_output_bytes: 2,
        ..limits
    })
    .unwrap();
    assert_eq!(w.inspection().decoded_bytes, 79);
    assert_eq!(w.inspection().chunks, 2);
    assert!(w.inspection().stored_bytes > 128);
    assert_eq!(w.read_frames(0..2).unwrap().bytes, [128, 128]);
    assert!(matches!(
        w.read_frames(0..3),
        Err(Error::Limit("format output"))
    ));
    assert!(matches!(
        w.read_frames(199..201),
        Err(Error::Limit("WAVE read work"))
    ));
    let mut split = Vec::new();
    let one = engine
        .pack(&bytes[..], &mut split, StreamOptions::default())
        .unwrap();
    let opened = engine.open_archive(Cursor::new(split), one.root).unwrap();
    assert!(matches!(
        WaveArchive::open(
            opened,
            FormatLimits {
                max_decoded_bytes: 79,
                ..limits
            }
        ),
        Err(Error::Limit("WAVE inspection"))
    ));
    control.cancel();
    assert!(matches!(w.read_frames(0..1), Err(Error::Cancelled)));
}

#[test]
fn unaligned_archives_use_the_same_format_checks_and_reject_bad_headers() {
    use compression_formats::audio::WaveArchive;
    use custom_compression::StreamOptions;
    let good = wave(16, 2, &[0; 24]);
    let limits = FormatLimits::default();
    let engine = Engine::default();
    for (pos, value) in [
        (0, 0),
        (4, 0),
        (8, 0),
        (16, 0),
        (20, 3),
        (22, 0),
        (24, 0),
        (28, 1),
        (32, 3),
        (34, 33),
        (40, 255),
        (56, 45),
        (88, 222),
        (60, 6),
    ] {
        let mut raw = good.clone();
        raw[pos] = value;
        let mut wire = Vec::new();
        let receipt = engine
            .pack(
                &raw[..],
                &mut wire,
                StreamOptions {
                    block_size: 3,
                    ..Default::default()
                },
            )
            .unwrap();
        let r = engine
            .open_archive(Cursor::new(&wire), receipt.root)
            .unwrap();
        let archive = WaveArchive::open(r, limits);
        assert_eq!(archive.is_ok(), Wave::open(&raw, limits).is_ok());
        if pos == 60 {
            assert_eq!(
                archive.unwrap().read_frames(0..1).unwrap().bytes,
                [6, 0, 0, 0]
            );
            wire[15] ^= 8;
            let r = engine
                .open_archive(Cursor::new(&wire), receipt.root)
                .unwrap();
            assert!(matches!(
                WaveArchive::open(r, limits),
                Err(Error::Integrity)
            ));
        } else {
            assert!(archive.is_err());
        }
    }
}

#[test]
fn wave_staging_accounts_for_index_and_can_stop_cleanly_during_io() {
    use custom_compression::{Control, Limits};
    let bytes = wave(24, 2, &channel_fixture(24, 2, 183));
    let limits = FormatLimits::default();
    let wav = Wave::open(&bytes, limits).unwrap();
    let codec = encoder(&wav);
    let mut file = Vec::new();
    let receipt = wav.pack_to_staging(&codec, &mut file, options(51)).unwrap();
    let cap = file.len();
    let mut empty = Vec::new();
    for engine_limit in [
        Limits {
            max_block: 5,
            ..Default::default()
        },
        Limits {
            max_total_bytes: bytes.len() as u64 - 1,
            ..Default::default()
        },
        Limits {
            max_chunks: receipt.blocks - 1,
            ..Default::default()
        },
        Limits {
            max_stored_bytes: 88 + 104 * u64::from(receipt.blocks) - 1,
            ..Default::default()
        },
    ] {
        assert!(
            wav.pack_to_staging(&Engine::new(engine_limit), &mut empty, options(51))
                .is_err()
        );
        assert!(empty.is_empty());
    }
    assert!(wav.pack_to_staging(&codec, &mut empty, options(0)).is_err());
    assert!(empty.is_empty());
    let bounded = |max_output_bytes| {
        Wave::open(
            &bytes,
            FormatLimits {
                max_output_bytes,
                ..limits
            },
        )
        .unwrap()
    };
    assert!(matches!(
        bounded(cap - 1).pack_to_staging(&codec, &mut empty, options(51)),
        Err(Error::Limit(_))
    ));
    assert!(empty.len() < cap);
    let mut exact = vec![0; cap];
    let stored = bounded(cap)
        .pack_to_staging(&codec, &mut exact[..], options(51))
        .unwrap();
    assert_eq!((stored, exact), (receipt, file));
    assert!(matches!(
        wav.pack_to_staging(&codec, &mut [0; 100][..], options(51)),
        Err(Error::Io(_))
    ));
    struct Interrupt(Control, usize);
    impl std::io::Write for Interrupt {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let n = b.len().min(3);
            self.1 += n;
            if self.1 >= 90 {
                self.0.cancel();
            }
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let control = Control::default();
    let mut stop = Interrupt(control.clone(), 0);
    let cancelled = codec.with_control(control);
    assert!(matches!(
        wav.pack_to_staging(&cancelled, &mut stop, options(51)),
        Err(Error::Cancelled)
    ));
    assert!((90..=92).contains(&stop.1));
    let mut dest = Vec::new();
    assert!(matches!(
        wav.pack_to_staging(&cancelled, &mut dest, options(51)),
        Err(Error::Cancelled)
    ));
    assert!(dest.is_empty());
}

#[test]
fn engine_work_cap_is_shared_by_all_blocks_of_one_header_inspection() {
    use compression_formats::audio::WaveArchive;
    use custom_compression::Limits;
    let bytes = wave(8, 1, &[128; 601]);
    let limits = FormatLimits::default();
    let wav = Wave::open(&bytes, limits).unwrap();
    let mut file = Vec::new();
    let receipt = wav
        .pack_to_staging(&encoder(&wav), &mut file, options(200))
        .unwrap();
    for max_read_work in [60, 78, 79] {
        let engine = Engine::new(Limits {
            max_read_work,
            ..Default::default()
        });
        let raw = engine
            .open_archive(Cursor::new(&file), receipt.root)
            .unwrap();
        let inspected = WaveArchive::open(raw, limits);
        if max_read_work < 79 {
            assert!(matches!(inspected, Err(Error::Limit("WAVE inspection"))));
        } else {
            assert_eq!(inspected.unwrap().inspection().decoded_bytes, 79);
        }
    }
}
