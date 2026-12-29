use compression_formats::{FormatLimits, audio::Wave};
use custom_compression::{Engine, Error, library::*};
use std::time::Duration;

fn chunk(buf: &mut Vec<u8>, id: &[u8; 4], data: &[u8]) {
    buf.extend_from_slice(id);
    buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
    buf.extend_from_slice(data);
    if !data.len().is_multiple_of(2) {
        buf.push(0xee);
    }
}
fn wave(bits: u16, channels: u16, pcm: &[u8]) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
    let mut fmt = 1u16.to_le_bytes().to_vec();
    let size = channels * (bits / 8);
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&8000u32.to_le_bytes());
    fmt.extend_from_slice(&(u32::from(size) * 8000).to_le_bytes());
    fmt.extend_from_slice(&size.to_le_bytes());
    fmt.extend_from_slice(&bits.to_le_bytes());
    chunk(&mut bytes, b"fmt ", &fmt);
    chunk(&mut bytes, b"JUNK", b"private");
    chunk(&mut bytes, b"data", pcm);
    chunk(&mut bytes, b"LIST", b"odd tail!");
    let n = bytes.len() as u32 - 8;
    bytes[4..8].copy_from_slice(&n.to_le_bytes());
    bytes
}
fn allow(_: Revision, _: Access) -> bool {
    true
}
fn rev(version: u64) -> Revision {
    Revision {
        scope: Scope(3),
        item: 17,
        version,
    }
}

#[test]
fn exact_pcm_seeks_reuse_only_the_permitted_samples_and_all_original_bytes_survive() {
    let lim = FormatLimits::default();
    let src = wave(8, 1, &(0..=200u8).collect::<Vec<_>>());
    let w = Wave::open(&src, lim).unwrap();
    assert_eq!(
        (
            w.frames(),
            w.format().bits,
            w.format().channels,
            w.format().rate
        ),
        (201, 8, 1, 8000)
    );
    assert_eq!(w.frame_at(Duration::from_micros(251)).unwrap(), 2);
    assert!(w.frame_at(Duration::MAX).is_err());
    assert_eq!(w.data_range(), 60..261);
    let ends = w.boundaries(50, 128).unwrap();
    assert_eq!(ends, [60, 110, 160, 210, 260, 261, src.len() as u64]);
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let stored = lib
        .retain(
            rev(2),
            src.as_slice(),
            Retention {
                boundary: Boundary::Ends(&ends),
                ..Default::default()
            },
            &allow,
        )
        .unwrap();
    let clip = w.clip(49..110).unwrap();
    let derived = Wave::open(clip.bytes(), lim).unwrap();
    assert_eq!(derived.frames(), 61);
    assert_eq!(derived.samples(), &w.samples()[49..110]);
    assert_eq!(clip.bytes().len(), 44 + 61 + 1);
    assert_eq!(clip.bytes().last(), Some(&0));
    let view = clip.prepare(&mut lib, stored.pin, &allow).unwrap();
    assert_eq!((view.source_bytes, view.literal_output_bytes()), (61, 45));
    assert_eq!(view.pin.spec.fidelity, Fidelity::ExactSamples);
    let read = lib.reader(stored.pin, &|_, a| matches!(a, Access::View(_)));
    assert_eq!(read.view(view.pin).unwrap().as_ref(), clip.bytes());
    assert!(matches!(read.restore(), Err(Error::Denied)));
    assert_eq!(
        lib.reader(stored.pin, &allow).restore().unwrap().as_ref(),
        src
    );
    for r in [0..0, 200..202, 0..u64::MAX] {
        assert!(w.clip(r).is_err());
    }
}

#[test]
fn waveform_min_max_covers_signed_channels_without_truncation_or_averaging() {
    let d = FormatLimits::default();
    for bits in [8u16, 16, 24, 32] {
        let mut pcm = Vec::new();
        let low = i32::MIN >> (32 - bits);
        let high = i32::MAX >> (32 - bits);
        for sample in [low, high, -1, 2, 0, -5, high, low, -2, 0] {
            let raw = if bits == 8 { sample + 128 } else { sample };
            pcm.extend_from_slice(&raw.to_le_bytes()[..usize::from(bits / 8)]);
        }
        let src = wave(bits, 2, &pcm);
        let w = Wave::open(&src, d).unwrap();
        let peaks = w.waveform(0..5, 2).unwrap();
        assert_eq!(peaks.spec().kind, ViewKind::WAVEFORM);
        assert_eq!(peaks.spec().fidelity, Fidelity::Derived);
        let words = peaks.bytes()[36..]
            .chunks_exact(4)
            .map(|b| i32::from_le_bytes(b.try_into().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(words, [low, -1, 2, high, -2, high, low, 0]);
        assert!(w.waveform(0..5, 0).is_err());
        assert!(w.waveform(0..5, 6).is_err());
        assert!(w.waveform(1..6, 1).is_err());
        assert!(w.waveform(0..5, 5).is_ok());
        let mut lib = Library::new(Engine::default(), MemoryStore::default());
        let pin = lib
            .retain(rev(3), src.as_slice(), Retention::default(), &allow)
            .unwrap()
            .pin;
        let view = peaks.prepare(&mut lib, pin, &allow).unwrap();
        assert_eq!(view.source_bytes, 0);
        assert_eq!(
            lib.reader(pin, &allow).view(view.pin).unwrap().as_ref(),
            peaks.bytes()
        );
        let tiny = Wave::open(
            &src,
            FormatLimits {
                max_output_bytes: 40,
                ..d
            },
        )
        .unwrap();
        assert!(tiny.waveform(0..5, 2).is_err());
        assert!(tiny.clip(0..5).is_err());
    }
}

#[test]
fn ambiguous_or_damaged_wave_headers_cannot_authorize_sample_access() {
    let d = FormatLimits::default();
    let src = wave(16, 2, &[0u8; 48]);
    for n in 0..src.len() {
        assert!(Wave::open(&src[..n], d).is_err());
    }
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
        (60 + 48 + 4, 222),
    ] {
        let mut v = src.clone();
        v[pos] = value;
        assert!(Wave::open(&v, d).is_err(), "{pos}");
    }
    for id in [b"data", b"fmt ", b"slnt", b"ds64"] {
        let mut v = src.clone();
        v[36..40].copy_from_slice(id);
        assert!(Wave::open(&v, d).is_err());
    }
    for n in [0, 1, 2, 5] {
        assert!(Wave::open(&wave(16, 2, &vec![0; n]), d).is_err());
    }
    assert!(Wave::open(&src, FormatLimits { max_parts: 3, ..d }).is_err());
    let w = Wave::open(&src, d).unwrap();
    assert!(w.boundaries(1, 3).is_err());
    assert!(w.boundaries(0, 500).is_err());
    let mut ext = src;
    let guid = [1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113];
    ext.splice(36..36, [22, 0, 16, 0, 3, 0, 0, 0].into_iter().chain(guid));
    ext[20..22].copy_from_slice(&0xfffeu16.to_le_bytes());
    ext[16] = 40;
    ext[4] += 24;
    let w = Wave::open(&ext, d).unwrap();
    assert_eq!(w.frames(), 12);
    assert_eq!(
        Wave::open(w.clip(0..8).unwrap().bytes(), d)
            .unwrap()
            .frames(),
        8
    );
    for i in [36, 38, 40, 44, 55] {
        let mut bad = ext.clone();
        bad[i] ^= 1;
        assert!(Wave::open(&bad, d).is_err());
    }
}

fn channel_fixture(bits: u16, channels: u16, frames: i32) -> Vec<u8> {
    let mut data = Vec::new();
    for i in 0..frames {
        for c in 0..channels {
            let value = match c {
                0 => i.wrapping_mul(43).wrapping_sub(16000),
                1 => i.wrapping_mul(i).wrapping_mul(5),
                _ => i.wrapping_mul(-10957).rotate_left(c.into()),
            };
            data.extend_from_slice(&value.to_le_bytes()[..(bits / 8) as usize]);
        }
    }
    data
}

#[test]
fn pcm_prediction_is_bit_exact_for_all_integer_widths_and_channel_extremes() {
    use compression_formats::audio::{PCM_DELTA, Pcm, PcmDelta};
    use custom_compression::{CodecId, Options, Transform};
    let mut decoder = Engine::default();
    decoder
        .register_transform(PCM_DELTA, PcmDelta::reader())
        .unwrap();
    for bits in [8, 16, 24, 32] {
        for channels in [1, 2, 5, 8] {
            let fmt = Pcm {
                bits,
                channels,
                rate: 48000,
            };
            let pcm = channel_fixture(bits, channels, 1025);
            let delta = PcmDelta::new(fmt).unwrap();
            let mut encoder = Engine::default();
            encoder.register_transform(PCM_DELTA, delta).unwrap();
            let b = encoder
                .encode(
                    &pcm,
                    Options::require(CodecId::STORE).with_transform(PCM_DELTA),
                )
                .unwrap();
            assert_eq!(decoder.decode(&b).unwrap(), pcm);
            let mut out = vec![0; delta.bound(pcm.len())];
            let n = delta.forward(&pcm, &mut out).unwrap();
            assert_eq!(n, pcm.len() + 16);
            let mut dest = vec![0; pcm.len()];
            for offset in [0, 4, 5, 6, 8] {
                let mut bad = out.clone();
                bad[offset] = 255;
                assert!(delta.reverse(&bad, &mut dest).is_err());
            }
            assert!(delta.reverse(&out[..n - 1], &mut dest).is_err());
            assert!(delta.reverse(&out, &mut dest[1..]).is_err());
            if fmt.frame_bytes() > 1 {
                assert!(delta.forward(&pcm[1..], &mut out).is_err());
            }
        }
    }
    assert!(
        PcmDelta::new(Pcm {
            channels: 0,
            bits: 24,
            rate: 8000
        })
        .is_err()
    );
}

#[cfg(feature = "flac")]
#[test]
fn flac_chunks_are_independent_and_the_wav_container_is_recovered_exactly() {
    use compression_formats::audio::{FLAC, Flac};
    use custom_compression::{Codec, Options};
    let d = FormatLimits::default();
    for (bits, channels) in [(8, 1), (16, 2), (24, 2)] {
        let samples = channel_fixture(bits, channels, 19031);
        let src = wave(bits, channels, &samples);
        let w = Wave::open(&src, d).unwrap();
        let codec = Flac::new(w.format(), d).unwrap();
        let mut packed = vec![0; codec.encoded_bound(samples.len())];
        let n = codec.encode_into(&samples, 1, &mut packed).unwrap();
        assert_eq!(&packed[..4], b"fLaC");
        packed.truncate(n);
        let mut recovered = vec![0u8; samples.len()];
        let decoder = Flac::reader(d);
        assert_eq!(
            decoder.decode_into(&packed, &mut recovered).unwrap(),
            samples.len()
        );
        assert_eq!(recovered, samples);
        for short in [0, 16, 42, n - 1] {
            assert!(
                decoder
                    .decode_into(&packed[..short], &mut recovered)
                    .is_err()
            );
        }
        let mut extra = packed.clone();
        extra.push(0);
        assert!(decoder.decode_into(&extra, &mut recovered).is_err());
        assert!(decoder.decode_into(&packed, &mut recovered[1..]).is_err());
        let capped = Flac::reader(FormatLimits {
            max_decoded_bytes: 1024,
            ..d
        });
        assert!(capped.decode_into(&packed, &mut recovered).is_err());
        let mut engine = Engine::default();
        engine.register_codec(FLAC, codec).unwrap();
        let mut lib = Library::new(engine, MemoryStore::default());
        let ends = w.boundaries(8000, 65536).unwrap();
        let data = w.data_range();
        let stored = lib
            .retain_with(
                rev(3),
                src.as_slice(),
                Retention {
                    boundary: Boundary::Ends(&ends),
                    ..Default::default()
                },
                &allow,
                |c| {
                    Ok(if data.contains(&(c.offset as usize)) {
                        Options::require(FLAC)
                    } else {
                        Options::default()
                    })
                },
            )
            .unwrap();
        let mut reader = Engine::default();
        reader.register_codec(FLAC, decoder).unwrap();
        let lib = Library::new(reader, lib.into_store());
        assert_eq!(
            lib.reader(stored.pin, &allow).restore().unwrap().as_ref(),
            src
        );
        let start = data.start as u64 + 2;
        assert_eq!(
            lib.reader(stored.pin, &allow)
                .read_range(start..start + 32)
                .unwrap()
                .bytes,
            samples[2..34]
        );
    }
    assert!(Flac::new(Wave::open(&wave(32, 2, &[1; 128]), d).unwrap().format(), d).is_err());
}

#[cfg(feature = "flac")]
#[test]
fn flac_selects_compact_smooth_24_bit_blocks_and_rejects_tiny_or_over_budget_work() {
    use compression_formats::audio::{Flac, Pcm};
    use custom_compression::Codec;
    let limits = FormatLimits::default();
    let format = Pcm {
        bits: 24,
        channels: 1,
        rate: 48000,
    };
    let codec = Flac::new(format, limits).unwrap();
    let mut data = Vec::new();
    for n in 0..8192i32 {
        data.extend_from_slice(&(3 * n - 456).to_le_bytes()[..3]);
    }
    let mut out = vec![0; codec.encoded_bound(data.len())];
    let n = codec.encode_into(&data, 1, &mut out).unwrap();
    assert!(n < data.len() / 2, "{n} bytes on a ramp");
    let mut copy = vec![0; data.len()];
    assert_eq!(codec.decode_into(&out[..n], &mut copy).unwrap(), data.len());
    assert_eq!(copy, data);
    assert!(codec.encode_into(&data[..6], 1, &mut out).is_err());
    assert!(codec.encode_into(&data, 1, &mut out[..40]).is_err());
}

#[path = "audio/archive.rs"]
mod archive;

#[path = "audio/prediction.rs"]
mod prediction;

#[path = "audio/file.rs"]
mod file;
