use custom_compression::{compress, decompress};

#[test]
fn ordinary_bytes_round_trip_including_empty_and_binary_inputs() {
    for input in [b"".as_slice(), b"line one\r\n\0\xff", &[3; 8192]] {
        let encoded = compress(input).unwrap();
        assert_eq!(decompress(&encoded).unwrap(), input);
    }
}

#[cfg(feature = "zstd")]
#[test]
fn a_repetitive_block_compresses_without_a_custom_configuration() {
    let input = b"repeated description 0349 and quantity 57.0000\r\n".repeat(1024);
    let encoded = compress(&input).unwrap();
    assert!(
        encoded.len() < input.len() / 4,
        "stored {} bytes",
        encoded.len()
    );
    assert_eq!(decompress(&encoded).unwrap(), input);
}

use custom_compression::{CodecId, Engine, Error, Limits, Options};

#[cfg(all(feature = "lz4", feature = "zstd"))]
#[test]
fn pinning_an_algorithm_controls_the_wire_and_a_limited_reader_can_refuse() {
    let input = vec![42; 8192];
    let engine = Engine::default();
    let small = Engine::new(Limits {
        max_block: 512,
        ..Limits::default()
    });
    for id in [CodecId::STORE, CodecId::ZSTD, CodecId::LZ4] {
        let block = engine.encode(&input, Options::require(id)).unwrap();
        assert_eq!(engine.inspect(&block).unwrap().codec, id);
        assert_eq!(engine.decode(&block).unwrap(), input);
        assert!(matches!(small.decode(&block), Err(Error::Limit(_))));
    }
}

use custom_compression::{Codec, Result as Outcome};

struct Reverse;

impl Codec for Reverse {
    fn encode_into(&self, input: &[u8], _: i32, output: &mut [u8]) -> Outcome<usize> {
        self.decode_into(input, output)
    }
    fn decode_into(&self, input: &[u8], output: &mut [u8]) -> Outcome<usize> {
        if input.len() != output.len() {
            return Err(Error::Invalid("reverse length"));
        }
        for (dst, src) in output.iter_mut().zip(input.iter().rev()) {
            *dst = *src
        }
        Ok(output.len())
    }
}

#[test]
fn a_site_can_register_an_immutable_codec_id_without_changing_other_readers() {
    let mut engine = Engine::default();
    let id = CodecId(0x8100);
    assert!(engine.register_codec(CodecId::STORE, Reverse).is_err());
    engine.register_codec(id, Reverse).unwrap();
    assert!(engine.register_codec(id, Reverse).is_err());
    let block = engine
        .encode(b"private-codec", Options::require(id))
        .unwrap();
    assert!(matches!(
        decompress(&block),
        Err(Error::UnknownCodec(CodecId(0x8100)))
    ));
    assert_eq!(engine.decode(&block).unwrap(), b"private-codec");
    let best = engine.encode(b"tiny", Options::prefer(id)).unwrap();
    assert_eq!(engine.inspect(&best).unwrap().codec, CodecId::STORE);
}

#[cfg(feature = "zstd")]
#[test]
fn a_block_needs_its_exact_external_dictionary() {
    let mut writer = Engine::default();
    let dictionary = b"Part code, serial, line, order, availability, picture count. ".repeat(32);
    let id = writer.add_dictionary(&dictionary).unwrap();
    let input = b"Part code, serial, line, order, availability, picture count. 1724";
    let b = writer
        .encode(input, Options::require(CodecId::ZSTD).with_dictionary(id))
        .unwrap();
    assert_eq!(writer.inspect(&b).unwrap().dictionary, Some(id));
    let mut reader = Engine::default();
    reader.add_dictionary(b"different scope").unwrap();
    assert!(matches!(
        reader.decode(&b),
        Err(Error::MissingDictionary(_))
    ));
    reader.add_dictionary(&dictionary).unwrap();
    assert_eq!(reader.decode(&b).unwrap(), input);
    assert!(
        reader
            .encode(input, Options::require(CodecId::STORE).with_dictionary(id))
            .is_err()
    );
}

#[test]
fn verify_destinations_and_borrow_already_plain_bytes() {
    use std::borrow::Cow;
    let engine = Engine::default();
    let input = b"stock\0\xf0";
    let block = engine
        .encode(input, Options::require(CodecId::STORE))
        .unwrap();
    let output = engine.decode_cow(&block).unwrap();
    assert!(matches!(output,Cow::Borrowed(x) if x==input));
    let mut storage = [25; 8];
    assert_eq!(engine.decode_into(&block, &mut storage).unwrap(), input);
    assert_eq!(storage[7], 25);
    assert!(engine.decode_into(&block, &mut storage[..3]).is_err());
    let mut bad = block;
    *bad.last_mut().unwrap() ^= 1;
    assert!(engine.decode_cow(&bad).is_err());
}

#[cfg(feature = "train")]
#[test]
fn build_a_dictionary_once_and_read_unseen_messages() {
    let mut engine = Engine::default();
    let rows: Vec<_> = (0..400)
        .map(|i| {
            format!(
                "Record {i} | widget {:03} | section {} | status available\n",
                i % 263,
                i % 11
            )
        })
        .collect();
    let samples: Vec<&[u8]> = rows.iter().map(|s| s.as_bytes()).collect();
    let trained = engine.train_dictionary(&samples, 2048).unwrap();
    let id = engine.add_dictionary(&trained).unwrap();
    assert!(trained.len() <= 2048);
    let held = b"Record 600 | widget 106 | section 7 | status available\n";
    let encoded = engine
        .encode(held, Options::require(CodecId::ZSTD).with_dictionary(id))
        .unwrap();
    assert_eq!(engine.decode(&encoded).unwrap(), held);
    assert!(engine.train_dictionary(&samples, usize::MAX).is_err());
}

#[test]
fn a_faulty_registered_codec_cannot_emit_an_unrecoverable_block() {
    struct Faulty;
    impl Codec for Faulty {
        fn encode_into(&self, _: &[u8], _: i32, out: &mut [u8]) -> Outcome<usize> {
            *out.first_mut().ok_or(Error::Limit("destination"))? = 1;
            Ok(1)
        }
        fn decode_into(&self, _: &[u8], out: &mut [u8]) -> Outcome<usize> {
            out.fill(42);
            Ok(out.len())
        }
    }
    let mut engine = Engine::default();
    let id = CodecId(40005);
    engine.register_codec(id, Faulty).unwrap();
    assert!(matches!(
        engine.encode(b"different original", Options::require(id)),
        Err(Error::Integrity)
    ));
}

#[test]
fn a_trusted_block_identity_rejects_replacement_even_with_a_valid_inner_checksum() {
    use custom_compression::{Identity, digest};
    let engine = Engine::default();
    let b = engine
        .encode(b"abc", Options::require(CodecId::STORE))
        .unwrap();
    let bytes = include_bytes!("../vectors/plain.ccb");
    assert_eq!(&b, bytes);
    let expected = Identity::of(b"abc");
    assert_eq!(engine.decode_verified(&b, expected).unwrap(), b"abc");
    let changed = compress(b"xyz").unwrap();
    assert!(matches!(
        engine.decode_verified(&changed, expected),
        Err(Error::Integrity)
    ));
    for p in 0..bytes.len() {
        assert!(engine.decode(&bytes[..p]).is_err());
        let mut damaged = bytes.to_vec();
        damaged[p] ^= 0x80;
        assert!(
            engine.decode_verified(&damaged, expected).is_err(),
            "byte {p}"
        );
    }
    let mut surplus = b;
    surplus.push(0);
    assert!(engine.decode(&surplus).is_err());
    let strict = Engine::new(Limits {
        max_expansion: 0,
        ..Limits::default()
    });
    assert!(strict.decode(bytes).is_err());
    assert_eq!(expected.digest, digest(b"abc"));
}

#[cfg(feature = "lz4")]
#[test]
fn even_an_ignored_lz4_token_bit_is_part_of_the_stored_representation() {
    let engine = Engine::default();
    let input = b"abc";
    let mut b = engine
        .encode(input, Options::require(CodecId::LZ4))
        .unwrap();
    assert_eq!(engine.decode(&b).unwrap(), input);
    b[56] ^= 1;
    assert!(
        engine
            .decode_verified(&b, custom_compression::Identity::of(input))
            .is_err()
    );
}

#[cfg(feature = "zstd")]
#[test]
fn a_new_dictionary_counts_against_savings_and_a_shared_one_is_reported() {
    let mut engine = Engine::default();
    let dict = b"model G-3920 line 17, awaiting delivery\n".repeat(64);
    let id = engine.add_dictionary(&dict).unwrap();
    assert!(engine.add_dictionary(&dict).is_err());
    let msg = &dict[..700];
    let opts = Options::prefer(CodecId::ZSTD).with_dictionary(id);
    assert_eq!(
        engine
            .inspect(&engine.encode(msg, opts).unwrap())
            .unwrap()
            .codec,
        CodecId::STORE
    );
    let encoded = engine
        .encode(msg, opts.dictionary_already_available())
        .unwrap();
    let info = engine.inspect(&encoded).unwrap();
    assert_eq!(info.codec, CodecId::ZSTD);
    assert_eq!(info.dictionary_bytes, Some(dict.len()));
    assert_eq!(info.framing_bytes() + info.payload_bytes, encoded.len());
    assert_eq!(info.total_bytes(), Some(encoded.len() + dict.len()));
    assert_eq!(
        Engine::default().inspect(&encoded).unwrap().total_bytes(),
        None
    );
}

#[test]
fn scratch_deadline_and_representation_caps_are_enforced_before_release() {
    use std::time::Duration;
    let plain = [88; 256];
    let raw = Options::require(CodecId::STORE);
    let b = Engine::default().encode(&plain, raw).unwrap();
    let small = Engine::new(Limits {
        max_encoded_block: b.len() - 1,
        ..Limits::default()
    });
    assert!(matches!(small.encode(&plain, raw), Err(Error::Limit(_))));
    assert!(matches!(small.decode(&b), Err(Error::Limit(_))));
    let mut tight = Engine::new(Limits {
        max_working_bytes: 256,
        max_dictionary: 3,
        ..Limits::default()
    });
    assert!(matches!(tight.encode(&plain, raw), Err(Error::Limit(_))));
    assert!(tight.add_dictionary(b"abcd").is_err());
    let expired = Engine::new(Limits {
        max_block_time: Some(Duration::ZERO),
        ..Limits::default()
    });
    assert!(matches!(expired.decode(&b), Err(Error::Limit(_))));
    assert!(matches!(expired.encode(&plain, raw), Err(Error::Limit(_))));
}

#[test]
fn enforcing_a_ratio_limit_can_require_more_space_than_an_extensions_bound() {
    struct One;
    impl Codec for One {
        fn encoded_bound(&self, _: usize) -> usize {
            1
        }
        fn encode_into(&self, _: &[u8], _: i32, b: &mut [u8]) -> Outcome<usize> {
            *b.first_mut().ok_or(Error::Limit("output"))? = 42;
            Ok(1)
        }
        fn decode_into(&self, _: &[u8], b: &mut [u8]) -> Outcome<usize> {
            b.fill(42);
            Ok(b.len())
        }
    }
    let mut engine = Engine::new(Limits {
        max_expansion: 2,
        ..Limits::default()
    });
    let id = CodecId(49000);
    engine.register_codec(id, One).unwrap();
    let b = engine.encode(&[42; 4], Options::prefer(id)).unwrap();
    assert_eq!(engine.inspect(&b).unwrap().codec, CodecId::STORE);
    assert_eq!(engine.decode(&b).unwrap(), [42; 4]);
}

#[cfg(any(feature = "zstd", feature = "lz4"))]
fn assert_codec_strict(id: CodecId) {
    let engine = Engine::default();
    for msg in [b"".as_slice(), b"abc", &[8; 9000]] {
        let b = engine.encode(msg, Options::require(id)).unwrap();
        assert_eq!(engine.decode(&b).unwrap(), msg);
        let mut extra = b[..b.len() - 4].to_vec();
        extra.extend_from_slice(&[0u8; 17]);
        let len = (extra.len() - 56) as u32;
        extra[20..24].copy_from_slice(&len.to_le_bytes());
        extra.extend(crc32fast::hash(&extra).to_le_bytes());
        assert!(engine.inspect(&extra).is_ok());
        assert!(engine.decode(&extra).is_err(), "{id:?} ignored a trailer");
        let mut bad = b[..b.len() - 4].to_vec();
        bad[56..].fill(0xff);
        bad.extend(crc32fast::hash(&bad).to_le_bytes());
        assert!(
            engine.decode(&bad).is_err(),
            "{id:?} accepted a malformed payload"
        );
    }
}

#[cfg(feature = "zstd")]
#[test]
fn strict_zstd() {
    assert_codec_strict(CodecId::ZSTD)
}

#[cfg(feature = "lz4")]
#[test]
fn strict_lz4() {
    assert_codec_strict(CodecId::LZ4)
}

#[test]
fn registering_many_individually_small_dictionaries_obeys_the_cumulative_cap() {
    use custom_compression::{Engine, Error, Limits};
    let mut engine = Engine::new(Limits {
        max_dictionary: 6,
        max_dictionary_set: 9,
        ..Default::default()
    });
    engine.add_dictionary(b"abcdef").unwrap();
    assert!(engine.add_dictionary(b"abcdef").is_err());
    assert!(matches!(
        engine.add_dictionary(b"1234"),
        Err(Error::Limit(_))
    ));
    assert!(engine.add_dictionary(b"xyz").is_ok());
    assert!(engine.add_dictionary(b"1").is_err());
}

#[test]
fn trusted_decode_into_returns_only_the_verified_bytes_and_checks_the_expected_identity_first() {
    use custom_compression::Identity;
    let mut engine = Engine::default();
    let method = CodecId(0x8411);
    engine.register_codec(method, Reverse).unwrap();
    for input in [b"".as_slice(), b"arc\0\x80"] {
        for codec in [CodecId::STORE, method] {
            let block = engine.encode(input, Options::require(codec)).unwrap();
            let expected = Identity::of(input);
            let mut dst = [0x9f; 16];
            for other in [
                Identity {
                    len: expected.len + 1,
                    ..expected
                },
                Identity {
                    digest: [0; 32],
                    ..expected
                },
            ] {
                assert!(matches!(
                    engine.decode_verified_into(&block, other, &mut dst),
                    Err(Error::Integrity)
                ));
                assert_eq!(dst, [0x9f; 16]);
            }
            let saved = dst.as_ptr();
            let decoded = engine
                .decode_verified_into(&block, expected, &mut dst)
                .unwrap();
            assert_eq!(decoded, input);
            assert_eq!(decoded.as_ptr(), saved);
            assert!(dst[input.len()..].iter().all(|&b| b == 0x9f));
            if !input.is_empty() {
                assert!(matches!(
                    engine.decode_verified_into(&block, expected, &mut dst[..input.len() - 1]),
                    Err(Error::Limit(_))
                ));
            }
        }
    }
}

#[test]
fn trusted_borrow_is_only_for_untransformed_stored_bytes() {
    use custom_compression::{Identity, TransformId};
    use std::borrow::Cow;
    let reader = Engine::default();
    let input = b"\x01\0\x02\0\x03\0";
    let id = Identity::of(input);
    for transform in [TransformId::NONE, TransformId::SHUFFLE16] {
        let options = Options::require(CodecId::STORE).with_transform(transform);
        let block = reader.encode(input, options).unwrap();
        let result = reader.decode_verified_cow(&block, id).unwrap();
        assert_eq!(&*result, input);
        if transform == TransformId::NONE {
            assert!(matches!(result, Cow::Borrowed(_)));
            assert_eq!(result.as_ptr(), block[56..].as_ptr());
        } else {
            assert!(matches!(result, Cow::Owned(_)));
        }
        assert!(matches!(
            reader.decode_verified_cow(&block, Identity::of(b"\0\0\0\0\0\0")),
            Err(Error::Integrity)
        ));
    }
}

#[test]
fn trusted_decoders_check_content_after_framing_and_respect_the_same_limits() {
    use custom_compression::{Control, Identity};
    let input = b"fixed selection";
    let engine = Engine::default();
    let opts = Options::require(CodecId::STORE);
    let expected = Identity::of(input);
    let block = engine.encode(input, opts).unwrap();
    let mut dst = vec![0; input.len()];

    let verify = |reader: &Engine, data: &[u8], scratch: &mut [u8]| {
        assert!(reader.decode_verified(data, expected).is_err());
        assert!(reader.decode_verified_cow(data, expected).is_err());
        assert!(
            reader
                .decode_verified_into(data, expected, scratch)
                .is_err()
        );
    };
    verify(&engine, &block[..block.len() - 1], &mut dst);
    let mut extra = block.clone();
    extra.push(0);
    verify(&engine, &extra, &mut dst);
    let mut changed = engine.encode(b"fixed selectioN", opts).unwrap();
    changed[24..56].copy_from_slice(&expected.digest);
    let end = changed.len() - 4;
    let crc = crc32fast::hash(&changed[..end]);
    changed[end..].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(engine.inspect(&changed).unwrap().original, expected);
    verify(&engine, &changed, &mut dst);
    let cancelled = Control::default();
    cancelled.cancel();
    for reader in [
        Engine::default().with_control(cancelled),
        Engine::new(Limits {
            max_block: input.len() - 1,
            ..Default::default()
        }),
        Engine::new(Limits {
            max_block_time: Some(std::time::Duration::ZERO),
            ..Default::default()
        }),
    ] {
        verify(&reader, &block, &mut dst);
    }
    let zero = Engine::new(Limits {
        max_working_bytes: 0,
        ..Default::default()
    });
    assert!(matches!(
        zero.decode_verified(&block, expected),
        Err(Error::Limit(_))
    ));
    assert_eq!(
        zero.decode_verified_into(&block, expected, &mut dst)
            .unwrap(),
        input
    );
    assert_eq!(&*zero.decode_verified_cow(&block, expected).unwrap(), input);
}

#[cfg(feature = "zstd")]
#[test]
fn trusted_dictionary_reads_charge_transform_scratch_even_with_caller_memory() {
    use custom_compression::{Identity, TransformId};
    let mut writer = Engine::default();
    let dict = b"serial number 12345 part quantity 927.30, price 0.004".repeat(30);
    let id = writer.add_dictionary(&dict).unwrap();
    let input: Vec<u8> = (1..2049u32).flat_map(u32::to_le_bytes).collect();
    let expected = Identity::of(&input);
    let options = Options::require(CodecId::ZSTD)
        .with_dictionary(id)
        .with_transform(TransformId::SHUFFLE32);
    let frame = writer.encode(&input, options).unwrap();
    let mut out = vec![0; input.len()];
    let reader = Engine::default();
    assert!(
        matches!(reader.decode_verified_cow(&frame,expected),Err(Error::MissingDictionary(key)) if key==id)
    );
    assert!(
        matches!(reader.decode_verified_into(&frame,expected,&mut out),Err(Error::MissingDictionary(key)) if key==id)
    );
    let size = writer.inspect(&frame).unwrap().intermediate_len;
    assert!(size > 0);
    for (work, success) in [(size - 1, false), (size, true)] {
        let mut reader = Engine::new(Limits {
            max_working_bytes: work,
            ..Default::default()
        });
        reader.add_dictionary(&dict).unwrap();
        let result = reader.decode_verified_into(&frame, expected, &mut out);
        if success {
            assert_eq!(result.unwrap(), input);
        } else {
            assert!(matches!(result, Err(Error::Limit(_))));
        }
        assert!(matches!(
            reader.decode_verified_cow(&frame, expected),
            Err(Error::Limit(_))
        ));
    }
    assert!(
        matches!(writer.decode_verified_cow(&frame,expected).unwrap(),std::borrow::Cow::Owned(data) if data==input)
    );
}
