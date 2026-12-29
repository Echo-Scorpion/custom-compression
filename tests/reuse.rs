#![cfg(feature = "zstd")]
use custom_compression::{CodecId, Engine, Identity, Options, Result};

const CAP: usize = 8 << 20;

#[test]
fn ordinary_blocks_reuse_setup_but_have_no_predecessor() -> Result<()> {
    let cold = Engine::default();
    assert!(cold.zstd_reuse_stats().is_none());
    let encoder = cold.clone().with_zstd_reuse(CAP);
    let decoder = Engine::default().with_zstd_reuse(CAP);
    let options = Options::require(CodecId::ZSTD);
    let mut packets = vec![];
    for data in [
        b"one item".repeat(10),
        vec![],
        b"two other parts".repeat(4000),
    ] {
        let body = encoder.encode(&data, options)?;
        assert_eq!(body, cold.encode(&data, options)?);
        assert_eq!(Engine::default().decode(&body)?, data);
        packets.push((body, data));
    }
    let stats = encoder.zstd_reuse_stats().unwrap();
    assert_eq!(stats.encoder_hits, 2);
    assert!((1..=CAP).contains(&stats.encoder_bytes));
    assert_eq!(stats.decoder_bytes, 0);
    for (packet, source) in packets.into_iter().rev() {
        assert_eq!(
            decoder.decode_verified(&packet, Identity::of(&source))?,
            source
        );
    }
    let stats = decoder.zstd_reuse_stats().unwrap();
    assert_eq!(stats.decoder_hits, 2);
    assert!((1..=CAP).contains(&stats.decoder_bytes));
    assert_eq!(stats.encoder_bytes, 0);
    Ok(())
}

#[test]
fn standard_bodies_have_a_separate_profile_from_dictionary_blocks() -> Result<()> {
    use custom_compression::{Error, standard::Coding};
    let mut configured = Engine::default().with_zstd_reuse(CAP);
    let cold = Engine::default();
    let source = b"THIS ONE DICTIONARY TERM IS LONG 00014492.34400".repeat(201);
    let a = configured.add_dictionary(&source[..2200])?;
    let b = configured.add_dictionary(&source[50..1280])?;
    let encode = |id| Options::require(CodecId::ZSTD).with_dictionary(id);
    let mut old = Vec::new();
    for id in [a, a, b, b] {
        let frame = configured.encode(&source, encode(id))?;
        assert!(matches!(cold.decode(&frame),Err(Error::MissingDictionary(d)) if d==id));
        assert_eq!(configured.decode(&frame)?, source);
        old.push(frame);
    }
    let stats = configured.zstd_reuse_stats().unwrap();
    assert_eq!((stats.encoder_hits, stats.decoder_hits), (2, 2));
    let bytes = &source;
    for level in [1, 1, 6, 6] {
        let body = configured.encode_body(bytes, Coding::Zstd, level)?;
        assert_eq!(
            body.bytes,
            cold.encode_body(bytes, Coding::Zstd, level)?.bytes
        );
        assert_eq!(
            cold.decode_body(&body.bytes, body.coding, body.original)?
                .as_ref(),
            bytes
        );
        assert_eq!(
            configured
                .decode_body(&body.bytes, body.coding, body.original)?
                .as_ref(),
            bytes
        );
    }
    let stats = configured.zstd_reuse_stats().unwrap();
    assert_eq!((stats.encoder_hits, stats.decoder_hits), (4, 5));
    assert!(stats.encoder_bytes + stats.decoder_bytes <= CAP);
    for frame in old.into_iter().rev() {
        assert_eq!(configured.decode(&frame)?, source);
    }
    Ok(())
}

#[test]
fn budgets_are_shared_by_clones_and_can_be_reset() -> Result<()> {
    let source = b"description,inventory balance\n".repeat(200);
    let opt = Options::require(CodecId::ZSTD);
    let sample = Engine::default().with_zstd_reuse(CAP);
    let block = sample.encode(&source, opt)?;
    let encoder_bytes = sample.zstd_reuse_stats().unwrap().encoder_bytes;
    let other = sample.clone();
    other.decode(&block)?;
    let decoder_bytes = sample.zstd_reuse_stats().unwrap().decoder_bytes;
    assert!(encoder_bytes > 0 && decoder_bytes > 0);
    for cap in [
        1,
        encoder_bytes - 1,
        decoder_bytes - 1,
        encoder_bytes,
        decoder_bytes,
        encoder_bytes + decoder_bytes - 1,
        encoder_bytes + decoder_bytes,
    ] {
        let engine = sample.clone().with_zstd_reuse(cap);
        for _ in 0..3 {
            let frame = engine.encode(&source, opt)?;
            assert_eq!(engine.clone().decode(&frame)?, source);
            let stats = engine.zstd_reuse_stats().unwrap();
            assert_eq!(stats.max_idle_bytes, cap);
            assert!(stats.encoder_bytes + stats.decoder_bytes <= cap);
            if cap < encoder_bytes {
                assert_eq!(stats.encoder_bytes, 0)
            }
            if cap >= encoder_bytes + decoder_bytes {
                assert_eq!(
                    (stats.encoder_bytes, stats.decoder_bytes),
                    (encoder_bytes, decoder_bytes)
                )
            }
        }
        assert!(engine.with_zstd_reuse(0).zstd_reuse_stats().is_none());
    }
    assert_eq!(sample.zstd_reuse_stats().unwrap().max_idle_bytes, CAP);
    Ok(())
}

#[test]
fn failed_work_does_not_relax_caps_or_corrupt_later_results() -> Result<()> {
    use custom_compression::{Control, Error, Limits, standard::Coding};
    let control = Control::default();
    let engine = Engine::new(Limits {
        max_encoded_block: 170,
        ..Limits::default()
    })
    .with_zstd_reuse(CAP)
    .with_control(control.clone());
    let opt = Options::require(CodecId::ZSTD);
    let plain = b"AL-8x4,10,0.125000\r\n".repeat(501);
    let original = Identity::of(&plain);
    let packet = engine.encode(&plain, opt)?;
    assert_eq!(engine.decode_verified(&packet, original)?, plain);
    let other = (0..=255).collect::<Vec<u8>>();
    assert!(engine.encode(&other, opt).is_err());
    assert!(
        engine
            .encode(
                &plain,
                Options {
                    level: i32::MAX,
                    ..opt
                }
            )
            .is_err()
    );
    assert_eq!(engine.encode(&plain, opt)?, packet);
    assert!(matches!(
        engine.decode_verified(&packet, Identity::of(&other)),
        Err(Error::Integrity)
    ));
    let mut broken = packet.clone();
    let last = broken.len() - 4;
    // Restore the block checksum so that a damaged Zstandard payload is evaluated.
    broken[last - 1] ^= 0x80;
    let crc = crc32fast::hash(&broken[..last]);
    broken[last..].copy_from_slice(&crc.to_le_bytes());
    assert!(engine.decode(&broken).is_err());
    assert_eq!(engine.decode_verified(&packet, original)?, plain);
    let body = engine.encode_body(&plain, Coding::Zstd, 3)?;
    for invalid in [
        body.bytes[..body.bytes.len() - 1].to_vec(),
        [body.bytes.as_ref(), &[1]].concat(),
    ] {
        assert!(
            engine
                .decode_body(&invalid, Coding::Zstd, original)
                .is_err()
        );
        assert_eq!(
            engine
                .decode_body(&body.bytes, Coding::Zstd, original)?
                .as_ref(),
            plain
        );
    }
    let before = engine.zstd_reuse_stats();
    control.cancel();
    assert!(matches!(engine.decode(&packet), Err(Error::Cancelled)));
    assert!(matches!(engine.encode(&plain, opt), Err(Error::Cancelled)));
    assert!(matches!(
        engine.decode_body(&body.bytes, Coding::Zstd, original),
        Err(Error::Cancelled)
    ));
    assert_eq!(engine.zstd_reuse_stats(), before);
    Ok(())
}

#[test]
fn concurrent_clones_resolve_their_own_dictionaries_and_stay_bounded() -> Result<()> {
    use custom_compression::{Error, standard::Coding};
    const SMALL: usize = 1 << 20;
    let empty = Engine::default().with_zstd_reuse(SMALL);
    std::thread::scope(|scope| {
        for thread in 0..6u8 {
            let mut worker = empty.clone();
            let observer = &empty;
            scope.spawn(move || {
                let dictionary = (0..1000)
                    .map(|i| ((i * 13 + thread as usize) % 251) as u8)
                    .collect::<Vec<_>>();
                let id = worker.add_dictionary(&dictionary).unwrap();
                let options = Options::require(CodecId::ZSTD).with_dictionary(id);
                let mut fresh = Engine::default();
                fresh.add_dictionary(&dictionary).unwrap();
                for n in 0..24 {
                    let mut data = dictionary.repeat(1 + n % 7);
                    data.push(n as u8);
                    data.push(thread);
                    let packet = worker.encode(&data, options).unwrap();
                    assert!(
                        matches!(observer.decode(&packet),Err(Error::MissingDictionary(d)) if d==id)
                    );
                    assert_eq!(worker.decode(&packet).unwrap(), data);
                    assert_eq!(fresh.decode(&packet).unwrap(), data);
                    let body = worker
                        .encode_body(&data, Coding::Zstd, 1 + (n % 3) as i32)
                        .unwrap();
                    assert_eq!(
                        observer
                            .decode_body(&body.bytes, Coding::Zstd, body.original)
                            .unwrap()
                            .as_ref(),
                        data
                    );
                    let stats = worker.zstd_reuse_stats().unwrap();
                    assert!(stats.encoder_bytes + stats.decoder_bytes <= SMALL);
                }
            });
        }
    });
    Ok(())
}

#[test]
fn the_standard_body_capacity_diagnostic_is_preserved() {
    use custom_compression::{Error, Limits, standard::Coding};
    let cold = Engine::new(Limits {
        max_encoded_block: 2,
        ..Limits::default()
    });
    for engine in [cold.clone(), cold.with_zstd_reuse(CAP)] {
        assert!(matches!(
            engine.encode_body(b"a", Coding::Zstd, 1),
            Err(Error::Codec("Zstandard body encode or capacity"))
        ));
        assert!(matches!(
            engine.encode_body(b"a", Coding::Zstd, i32::MAX),
            Err(Error::Invalid("Zstandard level"))
        ));
    }
}
