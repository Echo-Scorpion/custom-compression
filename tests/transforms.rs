use custom_compression::{CodecId, Engine, Error, Limits, Options, TransformId as T};
fn option(t: T) -> Options {
    Options::require(CodecId::STORE).with_transform(t)
}

#[test]
fn interleaved_fields_become_byte_lanes_and_can_be_restored_in_caller_memory() {
    let engine = Engine::default();
    let original = [1, 2, 3, 4, 5, 6, 7, 8];
    let v = engine.encode(&original, option(T::SHUFFLE32)).unwrap();
    let info = engine.inspect(&v).unwrap();
    assert_eq!(info.transform, T::SHUFFLE32);
    assert_eq!(&v[56..64], &[1, 5, 2, 6, 3, 7, 4, 8]);
    assert_eq!(engine.decode(&v).unwrap(), original);
    assert!(matches!(
        engine.decode_cow(&v).unwrap(),
        std::borrow::Cow::Owned(_)
    ));
    let mut dest = [0; 8];
    assert_eq!(engine.decode_into(&v, &mut dest).unwrap(), original);
    assert!(engine.encode(&original[..7], option(T::SHUFFLE32)).is_err());
    let plain = engine
        .encode(&original, Options::default().with_transform(T::SHUFFLE32))
        .unwrap();
    assert_eq!(engine.inspect(&plain).unwrap().transform, T::NONE);
    let tiny = Engine::new(Limits {
        max_intermediate: 7,
        ..Default::default()
    });
    assert!(matches!(tiny.decode(&v), Err(Error::Limit(_))));
}

#[test]
fn integer_predictors_use_wrapping_arithmetic_and_exact_widths() {
    let e = Engine::default();
    let words = [
        0u64,
        u64::MAX,
        1,
        0x8000_0000,
        65_535,
        65_536,
        1 << 63,
        12,
        12,
    ];
    for (width, shuffle, delta) in [
        (2, T::SHUFFLE16, T::DELTA16),
        (4, T::SHUFFLE32, T::DELTA32),
        (8, T::SHUFFLE64, T::DELTA64),
    ] {
        let data = words
            .iter()
            .flat_map(|w| w.to_le_bytes().into_iter().take(width))
            .collect::<Vec<_>>();
        for t in [shuffle, delta] {
            let b = e.encode(&data, option(t)).unwrap();
            assert_eq!(b.len(), data.len() + 60);
            assert_eq!(e.decode(&b).unwrap(), data);
            assert!(e.encode(&[0], option(t)).is_err());
        }
    }
    let data = [255, 255, 0, 0, 255, 255, 1, 0];
    let b = e.encode(&data, option(T::DELTA16)).unwrap();
    assert_eq!(&b[56..64], &[255, 1, 255, 2, 255, 0, 255, 0]);
    let input = (0..1050u32).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    for id in [T::PACK32, T::PACK64] {
        let b = e.encode(&input, option(id)).unwrap();
        assert!(b.len() < input.len() / 2);
        assert_eq!(e.decode(&b).unwrap(), input);
    }
}

#[test]
fn decimal_text_preserves_spelling_escapes_and_unknown_bytes() {
    let e = Engine::default();
    let mut data = b"-00012.3400500\t+00.0001e-09,12,345,678.999999\r\n".repeat(120);
    data.extend(0..=255u8);
    let b = e.encode(&data, option(T::DECIMAL_TEXT)).unwrap();
    assert!(b.len() < data.len() * 4 / 5);
    assert_eq!(e.decode(&b).unwrap(), data);
    let raw = vec![255; 200];
    let option = Options::prefer(CodecId::STORE).with_transform(T::DECIMAL_TEXT);
    let b = e.encode(&raw, option).unwrap();
    assert_eq!(e.inspect(&b).unwrap().transform, T::NONE);
    assert_eq!(e.decode(&b).unwrap(), raw);
}

#[test]
fn exact_quantity_tags_preserve_all_bits_and_missing_null_present() {
    let e = Engine::default();
    let mut data = (0..1000)
        .map(|i| f64::from(i) / 1_000_000.0)
        .collect::<Vec<_>>();
    data.extend([
        0.0,
        -0.0,
        f64::from_bits(1),
        f64::MIN_POSITIVE,
        247.,
        248.,
        -3.,
        1e7,
        0.1 + 0.2,
        1e200,
        f64::MIN,
        f64::MAX,
        f64::NAN,
        f64::from_bits(0xfff000000000000a),
        f64::INFINITY,
        f64::NEG_INFINITY,
    ]);
    let input = data
        .iter()
        .flat_map(|x| x.to_le_bytes())
        .collect::<Vec<_>>();
    let mut marked = vec![];
    for n in &data {
        marked.extend_from_slice(&[0, 1, 2]);
        marked.extend_from_slice(&n.to_le_bytes())
    }
    for (data, id) in [(&input, T::EXACT64), (&marked, T::PRESENT64)] {
        let b = e.encode(data, option(id)).unwrap();
        assert!(b.len() < data.len());
        assert_eq!(e.decode(&b).unwrap(), *data);
        assert!(e.encode(&data[..data.len() - 1], option(id)).is_err());
    }
    assert!(e.encode(&[3], option(T::PRESENT64)).is_err());
}

#[test]
fn transforms_are_local_to_the_engine_and_the_inverse_is_checked_before_publication() {
    use custom_compression::{Result, Transform};
    struct Rotate(bool);
    impl Transform for Rotate {
        fn forward(&self, input: &[u8], out: &mut [u8]) -> Result<usize> {
            for (x, y) in input.iter().zip(out) {
                *y = x.rotate_left(1);
            }
            Ok(input.len())
        }
        fn reverse(&self, input: &[u8], out: &mut [u8]) -> Result<usize> {
            for (x, y) in input.iter().zip(out) {
                *y = x.rotate_right(u32::from(self.0));
            }
            Ok(input.len())
        }
    }
    let mut e = Engine::default();
    let id = T(0x9000);
    assert!(e.register_transform(T::NONE, Rotate(true)).is_err());
    e.register_transform(id, Rotate(true)).unwrap();
    assert!(e.register_transform(id, Rotate(false)).is_err());
    let b = e.encode(b"opaque field", option(id)).unwrap();
    assert_eq!(e.decode(&b).unwrap(), b"opaque field");
    assert!(
        matches!(Engine::default().decode(&b),Err(Error::UnknownTransform(found)) if found==id)
    );
    let mut faulty = Engine::default();
    faulty.register_transform(id, Rotate(false)).unwrap();
    assert!(matches!(
        faulty.encode(b"opaque field", option(id)),
        Err(Error::Integrity)
    ));
}

#[test]
fn mixed_fields_share_one_codec_and_one_identity_with_no_serializer_dependency() {
    use custom_compression::Section;
    let e = Engine::default();
    let mut source = b"Generic0123".to_vec();
    source.extend((1..=800u32).flat_map(u32::to_le_bytes));
    source.extend([0u8, 1, 2]);
    source.extend(13.25f64.to_le_bytes());
    let sections = [
        Section::new(11, T::NONE),
        Section::new(3200, T::PACK32),
        Section::new(11, T::PRESENT64),
    ];
    let b = e
        .encode_sections(&source, &sections, Options::default())
        .unwrap();
    assert_eq!(e.inspect(&b).unwrap().transform, T::SECTIONS);
    assert!(b.len() < 240);
    assert_eq!(Engine::default().decode(&b).unwrap(), source);
    assert!(
        e.encode_sections(&source, &sections[..2], Options::default())
            .is_err()
    );
    let recursive = Section::new(source.len(), T::SECTIONS);
    assert!(
        e.encode_sections(&source, &[recursive], Options::default())
            .is_err()
    );
    assert!(
        e.encode_sections(&source, &sections, option(T::DELTA64))
            .is_err()
    );
}

#[test]
fn random_words_and_bit_patterns_survive_boundaries() {
    let e = Engine::default();
    let mut seed = 9876543u64;
    let data = (0..8193)
        .flat_map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed.to_le_bytes()
        })
        .collect::<Vec<_>>();
    for n in [0, 1, 2, 7, 127, 128, 129, 255, 257, 8193] {
        for (width, t) in [
            (8, T::EXACT64),
            (4, T::PACK32),
            (8, T::PACK64),
            (2, T::DELTA16),
            (8, T::SHUFFLE64),
            (1, T::DECIMAL_TEXT),
        ] {
            let input = &data[..n * width];
            let b = e.encode(input, option(t)).unwrap();
            assert_eq!(e.decode(&b).unwrap(), input);
        }
    }
}

#[test]
fn bad_filter_data_with_repaired_crc_fails_cleanly() {
    use custom_compression::Section;
    let e = Engine::default();
    let input = [0u8; 32];
    let mut examples = vec![];
    for (t, b) in [
        (T::PACK64, 65),
        (T::DECIMAL_TEXT, 255),
        (T::EXACT64, 255),
        (T::PRESENT64, 253),
    ] {
        let mut frame = e.encode(&input, option(t)).unwrap();
        frame[56] = b;
        examples.push(frame);
    }
    let mixed = e
        .encode_sections(&input, &[Section::new(32, T::DELTA32)], option(T::NONE))
        .unwrap();
    for offset in [56, 58, 60, 64] {
        let mut v = mixed.clone();
        v[offset] = if offset == 58 {
            T::SECTIONS.0 as u8
        } else {
            255
        };
        examples.push(v)
    }
    for mut b in examples {
        let n = b.len() - 4;
        let crc = crc32fast::hash(&b[..n]);
        b[n..].copy_from_slice(&crc.to_le_bytes());
        assert!(e.inspect(&b).is_ok());
        assert!(e.decode(&b).is_err());
    }
}

#[test]
fn a_successful_transform_that_grows_past_the_cap_can_fall_back_to_plain_storage() {
    let e = Engine::new(Limits {
        max_encoded_block: 61,
        ..Default::default()
    });
    let opt = Options::prefer(CodecId::STORE).with_transform(T::DECIMAL_TEXT);
    let out = e.encode(&[255], opt).unwrap();
    assert_eq!(e.inspect(&out).unwrap().transform, T::NONE);
    assert_eq!(e.decode(&out).unwrap(), [255]);
    assert!(e.encode(&[255], option(T::DECIMAL_TEXT)).is_err());
}

#[cfg(feature = "zstd")]
#[test]
fn an_accepted_frame_must_fit_the_same_engines_decode_budget() {
    let e = Engine::new(Limits {
        max_working_bytes: 1536,
        ..Default::default()
    });
    let source = [0; 1024];
    let required = Options::require(CodecId::ZSTD).with_transform(T::SHUFFLE32);
    assert!(matches!(e.encode(&source, required), Err(Error::Limit(_))));
    let preferred = Options::prefer(CodecId::ZSTD).with_transform(T::SHUFFLE32);
    let b = e.encode(&source, preferred).unwrap();
    assert_eq!(e.decode(&b).unwrap(), source);
    assert_eq!(e.inspect(&b).unwrap().transform, T::NONE);
}
