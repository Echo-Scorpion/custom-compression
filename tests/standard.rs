use custom_compression::{Engine, Error, Identity, Result, standard::Coding};
use std::borrow::Cow;

#[test]
fn unchanged_content_is_borrowed_and_verified_without_a_private_header() -> Result<()> {
    let engine = Engine::default();
    assert!(Coding::Identity.available());
    for data in [&b"hello world"[..], &[]] {
        let body = engine.encode_body(data, Coding::Identity, 0)?;
        assert_eq!(body.original, Identity::of(data));
        assert_eq!(body.coding, Coding::Identity);
        assert!(matches!(body.bytes, Cow::Borrowed(_)));
        let verified = engine.decode_body(body.bytes.as_ref(), Coding::Identity, body.original)?;
        assert!(matches!(verified, Cow::Borrowed(_)));
        assert_eq!(verified.as_ref(), data);
        let mut wrong = body.original;
        wrong.digest[0] ^= 1;
        assert!(matches!(
            engine.decode_body(data, Coding::Identity, wrong),
            Err(Error::Integrity)
        ));
    }
    assert!(engine.encode_body(b"test", Coding::Identity, 1).is_err());
    Ok(())
}

#[test]
fn zstandard_payloads_cross_decode_with_ordinary_non_library_frames() -> Result<()> {
    let e = Engine::default();
    let method = Coding::Zstd;
    assert_eq!(method.available(), cfg!(feature = "zstd"));
    #[cfg(feature = "zstd")]
    {
        for data in [
            vec![],
            vec![9],
            b"M10-1.25 steel zinc cotter pin\r\n".repeat(1000),
            vec![0x41; 9 << 20],
        ] {
            let encoded = e.encode_body(&data, method, 1)?;
            assert_eq!(&encoded.bytes[..4], &[0x28, 0xb5, 0x2f, 0xfd]);
            assert_eq!(zstd::stream::decode_all(&encoded.bytes[..])?, data);
            assert_eq!(
                e.decode_body(&encoded.bytes, method, encoded.original)?
                    .as_ref(),
                data
            );
            let external = zstd::stream::encode_all(&data[..], 1)?;
            assert_eq!(
                e.decode_body(&external, method, Identity::of(&data))?
                    .as_ref(),
                data
            );
        }
        assert!(e.encode_body(b"data", method, i32::MAX).is_err());
    }
    #[cfg(not(feature = "zstd"))]
    {
        assert!(matches!(
            e.encode_body(b"data", method, 1),
            Err(Error::UnavailableCoding(Coding::Zstd))
        ));
        assert!(matches!(
            e.decode_body(b"body", method, Identity::of(b"data")),
            Err(Error::UnavailableCoding(Coding::Zstd))
        ));
    }
    Ok(())
}

#[test]
fn gzip_members_handle_ordinary_header_metadata_and_independent_decoders() -> Result<()> {
    let e = Engine::default();
    let method = Coding::Gzip;
    assert_eq!(method.available(), cfg!(feature = "gzip"));
    #[cfg(feature = "gzip")]
    {
        use flate2::{Compression, GzBuilder, read::GzDecoder};
        use std::io::{Read, Write};
        for data in [
            vec![],
            vec![0],
            b"minutes: daily meeting notes + drawings".repeat(2000),
        ] {
            let result = e.encode_body(&data, method, 6)?;
            let mut restored = vec![];
            GzDecoder::new(result.bytes.as_ref()).read_to_end(&mut restored)?;
            assert_eq!(restored, data);
            let mut ext = GzBuilder::new()
                .filename("part.dat")
                .comment("interoperability")
                .extra(b"1234".to_vec())
                .mtime(1)
                .write(vec![], Compression::fast());
            ext.write_all(&data)?;
            let member = ext.finish()?;
            assert_eq!(
                e.decode_body(&member, method, result.original)?.as_ref(),
                data
            );
            assert_eq!(
                e.decode_body(&result.bytes, method, result.original)?
                    .as_ref(),
                data
            );
        }
        for level in [-1, 10] {
            assert!(e.encode_body(b"abc", method, level).is_err())
        }
    }
    #[cfg(not(feature = "gzip"))]
    {
        assert!(matches!(
            e.encode_body(b"abc", method, 1),
            Err(Error::UnavailableCoding(Coding::Gzip))
        ));
        assert!(matches!(
            e.decode_body(b"encoded", method, Identity::of(b"abc")),
            Err(Error::UnavailableCoding(Coding::Gzip))
        ));
    }
    Ok(())
}

#[test]
fn strict_complete_bodies_reject_trailers_truncation_and_false_lengths() -> Result<()> {
    let e = Engine::default();
    let data = b"approved result with a complete trailer".repeat(12);
    for method in [Coding::Zstd, Coding::Gzip]
        .into_iter()
        .filter(|coding| coding.available())
    {
        let encoded = e.encode_body(&data, method, 1)?;
        let ok = encoded.original;
        let input = encoded.bytes.as_ref();
        for n in 0..input.len() {
            assert!(
                e.decode_body(&input[..n], method, ok).is_err(),
                "accepted prefix at {n}"
            );
        }
        for suffix in [&[0][..], &[1, 2, 3, 4], input] {
            let invalid = [input, suffix].concat();
            assert!(e.decode_body(&invalid, method, ok).is_err());
        }
        for len in [0, ok.len - 1, ok.len + 1, u64::MAX] {
            assert!(
                e.decode_body(input, method, Identity { len, ..ok })
                    .is_err()
            );
        }
        let mut wrong = ok;
        wrong.digest[13] ^= 1;
        assert!(matches!(
            e.decode_body(input, method, wrong),
            Err(Error::Integrity)
        ));
        let first = e.encode_body(&[], method, 1)?;
        let two = [first.bytes.as_ref(), input].concat();
        assert!(e.decode_body(&two, method, ok).is_err());
    }
    Ok(())
}

#[test]
fn the_sender_and_receiver_budget_the_body_independently() -> Result<()> {
    use custom_compression::{Control, Limits};
    use std::time::Duration;
    let data = b"electrolytic capacitor 63 V ".repeat(512);
    let e = Engine::default();
    for coding in [Coding::Identity, Coding::Zstd, Coding::Gzip]
        .into_iter()
        .filter(|c| c.available())
    {
        let level = if coding == Coding::Identity { 0 } else { 1 };
        let ok = e.encode_body(&data, coding, level)?;
        let mut bounds = vec![
            Limits {
                max_block: data.len() - 1,
                ..Default::default()
            },
            Limits {
                max_range_bytes: data.len() - 1,
                ..Default::default()
            },
            Limits {
                max_total_bytes: data.len() as u64 - 1,
                ..Default::default()
            },
            Limits {
                max_read_work: data.len() as u64 - 1,
                ..Default::default()
            },
            Limits {
                max_encoded_block: ok.bytes.len() - 1,
                ..Default::default()
            },
            Limits {
                max_stored_bytes: ok.bytes.len() as u64 - 1,
                ..Default::default()
            },
            Limits {
                max_expansion: 0,
                ..Default::default()
            },
            Limits {
                max_block_time: Some(Duration::ZERO),
                ..Default::default()
            },
        ];
        if coding != Coding::Identity {
            bounds.push(Limits {
                max_working_bytes: data.len() - 1,
                ..Default::default()
            });
            bounds.push(Limits {
                max_expansion: 1,
                ..Default::default()
            });
        }
        for limits in bounds {
            let tight = Engine::new(limits);
            assert!(
                tight.encode_body(&data, coding, level).is_err(),
                "{coding:?} encoder {limits:?}"
            );
            assert!(
                tight.decode_body(&ok.bytes, coding, ok.original).is_err(),
                "{coding:?} decoder {limits:?}"
            );
        }
        let cancel = Control::default();
        let off = Engine::default().with_control(cancel.clone());
        cancel.cancel();
        assert!(matches!(
            off.encode_body(&data, coding, level),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            off.decode_body(&ok.bytes, coding, ok.original),
            Err(Error::Cancelled)
        ));
    }
    Ok(())
}

#[cfg(feature = "zstd")]
#[test]
fn eight_mib_window_is_accepted_but_large_or_dictionary_windows_are_rejected() -> Result<()> {
    let engine = Engine::default();
    let tiny = [0x28, 0xb5, 0x2f, 0xfd, 0, 255, 1, 0, 0];
    assert!(matches!(
        engine.decode_body(&tiny, Coding::Zstd, Identity::of(b"")),
        Err(Error::Limit("Zstandard window"))
    ));
    let raw = b"one ordinary frame, no inline length";
    let expected = Identity::of(raw);
    let mut no_size = zstd::stream::encode_all(&raw[..], 1)?;
    assert_eq!(no_size[4] & 32, 0);
    no_size[5] = 104;
    assert_eq!(
        engine
            .decode_body(&no_size, Coding::Zstd, expected)?
            .as_ref(),
        raw
    );
    for flag in [105, 255] {
        no_size[5] = flag;
        assert!(matches!(
            engine.decode_body(&no_size, Coding::Zstd, expected),
            Err(Error::Limit("Zstandard window"))
        ))
    }
    no_size[5] = 104;
    no_size[4] |= 1;
    no_size.insert(6, 10);
    assert!(
        engine
            .decode_body(&no_size, Coding::Zstd, expected)
            .is_err()
    );
    let mut single = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa0];
    single.extend_from_slice(&8388609u32.to_le_bytes());
    single.extend_from_slice(&[1, 0, 0]);
    assert!(matches!(
        engine.decode_body(
            &single,
            Coding::Zstd,
            Identity {
                len: 8388609,
                digest: [0; 32]
            }
        ),
        Err(Error::Limit("Zstandard window"))
    ));
    Ok(())
}

#[cfg(feature = "gzip")]
#[test]
fn gzip_checks_optional_header_crc_and_compressed_data_coverage() -> Result<()> {
    let engine = Engine::default();
    let plain = b"ordinary notes";
    let id = Identity::of(plain);
    let body = engine
        .encode_body(plain, Coding::Gzip, 1)?
        .bytes
        .into_owned();
    let mut extended = body[..10].to_vec();
    extended[3] |= 2;
    extended.extend_from_slice(&(crc32fast::hash(&extended) as u16).to_le_bytes());
    extended.extend_from_slice(&body[10..]);
    assert_eq!(
        engine.decode_body(&extended, Coding::Gzip, id)?.as_ref(),
        plain
    );
    for i in [0, 2, 3, 7, 10, 11, extended.len() - 8, extended.len() - 1] {
        let mut corrupt = extended.clone();
        corrupt[i] ^= 1;
        assert!(engine.decode_body(&corrupt, Coding::Gzip, id).is_err());
    }
    for n in [65536, 65537] {
        let mut with_extra = body[..10].to_vec();
        with_extra[3] = 4;
        with_extra.extend_from_slice(&((n - 12) as u16).to_le_bytes());
        with_extra.resize(n, 0);
        with_extra.extend_from_slice(&body[10..]);
        let output = engine.decode_body(&with_extra, Coding::Gzip, id);
        if n == 65536 {
            assert_eq!(output?.as_ref(), plain)
        } else {
            assert!(output.is_err())
        }
    }
    Ok(())
}
