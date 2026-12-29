use super::{channel_fixture, wave};
use compression_formats::{
    FormatLimits,
    audio::{FileWave, PCM_DELTA, PcmDelta, Wave, WaveOptions},
};
use custom_compression::{Control, Engine, Error, Identity, Limits, Options};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

struct Sensor {
    file: Cursor<Vec<u8>>,
    reads: usize,
    largest: usize,
    mutable_at: Option<usize>,
    stop: Option<Control>,
}
impl Sensor {
    fn new(data: &[u8]) -> Self {
        Self {
            file: Cursor::new(data.to_vec()),
            reads: 0,
            largest: 0,
            mutable_at: None,
            stop: None,
        }
    }
}
impl Read for Sensor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.largest = self.largest.max(buf.len());
        let at = self.file.position() as usize;
        let n = buf.len().min(13);
        let actual = self.file.read(&mut buf[..n])?;
        self.reads += actual;
        if let Some(pos) = self.mutable_at
            && (at..at + actual).contains(&pos)
        {
            buf[pos - at] ^= 1;
        }
        if (100..500).contains(&at)
            && actual > 0
            && let Some(control) = &self.stop
        {
            control.cancel();
        }
        Ok(actual)
    }
}
impl Seek for Sensor {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.file.seek(from)
    }
}
fn setup() -> (Vec<u8>, Engine, WaveOptions) {
    let raw = wave(24, 3, &channel_fixture(24, 3, 1501));
    let parsed = Wave::open(&raw, FormatLimits::default()).unwrap();
    let mut engine = Engine::new(Limits {
        max_block: 1031,
        ..Default::default()
    });
    engine
        .register_transform(PCM_DELTA, PcmDelta::new(parsed.format()).unwrap())
        .unwrap();
    let options = WaveOptions {
        frames_per_block: 200,
        samples: Options::require(custom_compression::CodecId::STORE).with_transform(PCM_DELTA),
        ..Default::default()
    };
    (raw, engine, options)
}

#[test]
fn seekable_recordings_are_staged_in_frame_blocks_with_the_identical_receipt() {
    let (raw, engine, options) = setup();
    let pin = Identity::of(&raw);
    let limits = FormatLimits::default();
    let memory = Wave::open(&raw, limits).unwrap();
    let mut expected = Vec::new();
    let receipt = memory
        .pack_to_staging(&engine, &mut expected, options)
        .unwrap();
    let mut handle = Sensor::new(&raw);
    let mut stage = Vec::new();
    {
        let mut file = FileWave::open(&mut handle, pin, limits).unwrap();
        assert_eq!(file.format(), memory.format());
        assert_eq!(file.frames(), memory.frames());
        assert_eq!(
            file.pack_to_staging(&engine, &mut stage, options).unwrap(),
            receipt
        );
    }
    assert_eq!(stage, expected);
    assert_eq!(handle.reads, raw.len() + 12 + 4 * 8 + 16 + 4);
    assert_eq!(handle.largest, 1026);
}

#[test]
fn header_inspection_and_staging_have_distinct_checks() {
    let (raw, engine, options) = setup();
    let mut limits = FormatLimits::default();
    let pin = Identity::of(&raw);
    assert!(matches!(
        FileWave::open(
            Cursor::new(&raw),
            Identity {
                len: pin.len + 1,
                ..pin
            },
            limits
        ),
        Err(Error::Integrity)
    ));
    for pos in [38, 1300, raw.len() - 1] {
        let mut handle = Sensor::new(&raw);
        handle.mutable_at = Some(pos);
        let mut wrong = FileWave::open(handle, pin, limits).unwrap();
        let mut stage = Vec::new();
        assert!(matches!(
            wrong.pack_to_staging(&engine, &mut stage, options),
            Err(Error::Integrity)
        ));
        assert!(!stage.ends_with(b"CEND"));
    }
    limits.max_decoded_bytes = 63;
    assert!(matches!(
        FileWave::open(Cursor::new(&raw), pin, limits),
        Err(Error::Limit(_))
    ));
    limits.max_input_bytes = raw.len() - 1;
    let mut source = Sensor::new(&raw);
    assert!(matches!(
        FileWave::open(&mut source, pin, limits),
        Err(Error::Limit(_))
    ));
    assert_eq!(source.reads, 0);
}

#[test]
fn cancellation_during_a_sample_read_never_completes_the_file() {
    let (raw, engine, options) = setup();
    let stop = Control::default();
    let mut reader = Sensor::new(&raw);
    reader.stop = Some(stop.clone());
    let mut file = FileWave::open(reader, Identity::of(&raw), FormatLimits::default()).unwrap();
    let mut output = Vec::new();
    assert!(matches!(
        file.pack_to_staging(&engine.with_control(stop), &mut output, options),
        Err(Error::Cancelled)
    ));
    assert!(output.starts_with(b"CCS1"));
    assert!(!output.ends_with(b"CEND"));
}

#[test]
fn a_provisional_format_cannot_determine_cuts_for_a_different_verified_layout() {
    struct Switch {
        first: Cursor<Vec<u8>>,
        second: Cursor<Vec<u8>>,
        length_checks: u8,
    }
    impl Switch {
        fn current(&mut self) -> &mut Cursor<Vec<u8>> {
            if self.length_checks < 2 {
                &mut self.first
            } else {
                &mut self.second
            }
        }
    }
    impl Read for Switch {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.current().read(b)
        }
    }
    impl Seek for Switch {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if matches!(pos, SeekFrom::End(_)) {
                self.length_checks += 1;
            }
            self.current().seek(pos)
        }
    }
    let pcm = channel_fixture(24, 3, 128);
    let verified = wave(24, 3, &pcm);
    let pin = Identity::of(&verified);
    let mut file = FileWave::open(
        Switch {
            first: Cursor::new(wave(24, 1, &pcm)),
            second: Cursor::new(verified),
            length_checks: 0,
        },
        pin,
        FormatLimits::default(),
    )
    .unwrap();
    assert_eq!(file.format().channels, 1);
    let mut stage = Vec::new();
    assert!(matches!(
        file.pack_to_staging(&Engine::default(), &mut stage, WaveOptions::default()),
        Err(Error::Integrity)
    ));
    assert!(!stage.ends_with(b"CEND"));
}

#[test]
fn an_inspection_can_be_cancelled_or_interrupted() {
    let (raw, _, _) = setup();
    let stop = Control::default();
    stop.cancel();
    let mut handle = Sensor::new(&raw);
    let limits = FormatLimits::default();
    let pin = Identity::of(&raw);
    assert!(matches!(
        FileWave::open_with_control(&mut handle, pin, limits, &stop),
        Err(Error::Cancelled)
    ));
    assert_eq!(handle.reads, 0);
    struct Retry(Cursor<Vec<u8>>, bool);
    impl Read for Retry {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            if std::mem::take(&mut self.1) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.0.read(b)
        }
    }
    impl Seek for Retry {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            self.0.seek(from)
        }
    }
    let mut file = FileWave::open(Retry(Cursor::new(raw), true), pin, limits).unwrap();
    assert_eq!(
        file.pack_to_staging(&Engine::default(), io::sink(), WaveOptions::default())
            .unwrap()
            .original,
        pin
    );
}

#[cfg(feature = "zstd")]
#[test]
fn a_file_above_the_memory_input_default_uses_only_one_chunk_at_a_time() {
    use compression_formats::audio::WaveArchive;
    use sha2::{Digest, Sha256};
    use std::io::Write;

    const BLOCK: usize = 64 << 10;
    const COUNT: usize = 1025;
    const BYTES: usize = BLOCK * COUNT;
    let mut source = tempfile::tempfile().unwrap();
    let mut header = b"RIFF".to_vec();
    header.extend_from_slice(&((BYTES + 36) as u32).to_le_bytes());
    header.extend_from_slice(
        b"WAVEfmt \x10\0\0\0\x01\0\x02\0\x80\xbb\0\0\0\xee\x02\0\x04\0\x10\0data",
    );
    header.extend_from_slice(&(BYTES as u32).to_le_bytes());
    assert_eq!(header.len(), 44);
    let mut hash = Sha256::new();
    hash.update(&header);
    source.write_all(&header).unwrap();
    let mut plane = vec![0; BLOCK];
    for i in 0..COUNT {
        plane[..4].copy_from_slice(&(i as u32).to_le_bytes());
        hash.update(&plane);
        source.write_all(&plane).unwrap();
    }
    source.flush().unwrap();
    let pin = Identity {
        len: (BYTES + 44) as u64,
        digest: hash.finalize().into(),
    };
    let defaults = FormatLimits::default();
    assert!(matches!(
        FileWave::open(&mut source, pin, defaults),
        Err(Error::Limit(_))
    ));
    let limits = FormatLimits {
        max_input_bytes: pin.len as usize,
        max_output_bytes: 1 << 20,
        ..defaults
    };
    struct Meter {
        source: std::fs::File,
        largest: usize,
    }
    impl Read for Meter {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.largest = self.largest.max(b.len());
            self.source.read(b)
        }
    }
    impl Seek for Meter {
        fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
            self.source.seek(at)
        }
    }
    let mut source = Meter { source, largest: 0 };
    let mut file = FileWave::open(&mut source, pin, limits).unwrap();
    let mut engine = Engine::new(Limits {
        max_block: BLOCK,
        ..Default::default()
    });
    engine
        .register_transform(PCM_DELTA, PcmDelta::new(file.format()).unwrap())
        .unwrap();
    let mut stage = tempfile::tempfile().unwrap();
    let receipt = file
        .pack_to_staging(
            &engine,
            &mut stage,
            WaveOptions {
                frames_per_block: (BLOCK / 4) as u32,
                samples: Options::require(custom_compression::CodecId::ZSTD)
                    .with_transform(PCM_DELTA),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(source.largest, BLOCK);
    assert_eq!(receipt.blocks as usize, COUNT + 1);
    assert_eq!(receipt.original, pin);
    assert!(receipt.stored_len < 1 << 20);
    let mut reader = Engine::default();
    reader
        .register_transform(PCM_DELTA, PcmDelta::reader())
        .unwrap();
    let archive = reader.open_archive(&mut stage, receipt.root).unwrap();
    let mut wav = WaveArchive::open(archive, limits).unwrap();
    assert_eq!(wav.inspection().decoded_bytes, 44);
    let at = ((COUNT - 1) * BLOCK / 4) as u64;
    let read = wav.read_frames(at - 1..at + 1).unwrap();
    assert_eq!(read.chunks, 2);
    assert_eq!(read.bytes, [0, 0, 0, 0, 0, 4, 0, 0]);
    stage.rewind().unwrap();
    assert_eq!(
        reader
            .unpack_to_staging(stage, io::sink(), Some(pin))
            .unwrap(),
        receipt
    );
}

#[test]
fn known_store_costs_are_checked_before_staging_or_reading_any_samples() {
    use custom_compression::CodecId;
    let raw = wave(8, 1, &vec![42; 1 << 20]);
    let exact = raw.len() + 88 + 104 * 3;
    let pin = Identity::of(&raw);
    for mode in [
        Options::require(CodecId::STORE),
        Options::prefer(CodecId::STORE),
    ] {
        let options = WaveOptions {
            samples: mode,
            metadata: mode,
            frames_per_block: 1 << 20,
        };
        for (max_output_bytes, max_stored_bytes, max_encoded_block) in [
            (exact - 1, u64::MAX, usize::MAX),
            (exact, exact as u64 - 1, usize::MAX),
            (exact, exact as u64, (1 << 20) + 59),
            (exact, exact as u64, (1 << 20) + 60),
        ] {
            let limits = FormatLimits {
                max_output_bytes,
                ..Default::default()
            };
            let engine = Engine::new(Limits {
                max_stored_bytes,
                max_encoded_block,
                ..Default::default()
            });
            let mut handle = Sensor::new(&raw);
            let mut stage = Vec::new();
            let mut file = FileWave::open(&mut handle, pin, limits).unwrap();
            let result = file.pack_to_staging(&engine, &mut stage, options);
            if max_output_bytes == exact
                && max_stored_bytes == exact as u64
                && max_encoded_block == (1 << 20) + 60
            {
                assert_eq!(result.unwrap().stored_len, exact as u64);
                assert_eq!(stage.len(), exact);
            } else {
                assert!(matches!(result, Err(Error::Limit(_))));
                assert_eq!(handle.reads, 12 + 4 * 8 + 16 + 4);
                assert!(stage.is_empty());
                let result = Wave::open(&raw, limits)
                    .unwrap()
                    .pack_to_staging(&engine, &mut stage, options);
                assert!(matches!(result, Err(Error::Limit(_))));
                assert!(stage.is_empty());
            }
        }
    }
}
