#![cfg(feature = "packages")]
use compression_formats::{
    FormatLimits,
    package::{Method, Package},
};
const SIMPLE: &[u8] = include_bytes!("../vectors/simple.zip");
const DESCRIPTOR: &[u8] = include_bytes!("../vectors/descriptor.zip");

#[test]
fn an_independent_zip_with_or_without_descriptors_exposes_exact_member_offsets() {
    for data in [SIMPLE, DESCRIPTOR] {
        let p = Package::open(data, FormatLimits::default()).unwrap();
        assert_eq!(p.members().len(), 2);
        let first = p.member("word/document.xml").unwrap();
        assert_eq!(first.method(), Method::Deflated);
        assert_eq!(
            first.read().unwrap(),
            b"<p>quantity 001.000</p>".repeat(100)
        );
        let second = p.member("word/media/asset.bin").unwrap();
        assert_eq!(second.method(), Method::Stored);
        assert_eq!(second.read().unwrap(), (0..240).collect::<Vec<u8>>());
        assert_eq!(second.read().unwrap(), &data[second.payload_range()]);
        assert!(p.member("word/missing.xml").is_none());
        let ends = p.boundaries(4096).unwrap();
        assert!(ends.contains(&(first.payload_range().start as u64)));
        assert!(ends.contains(&(first.payload_range().end as u64)));
        assert_eq!(ends.last(), Some(&(data.len() as u64)));
    }
}

#[test]
fn a_page_only_member_reader_needs_its_stream_and_no_duplicate_content() {
    use custom_compression::Engine;
    use custom_compression::library::*;
    let revision = Revision {
        scope: Scope(1),
        item: 2,
        version: 1,
    };
    let p = Package::open(SIMPLE, FormatLimits::default()).unwrap();
    let mut library = Library::new(Engine::default(), MemoryStore::default());
    let ends = p.boundaries(4096).unwrap();
    let source = library
        .retain(
            revision,
            SIMPLE,
            Retention {
                boundary: Boundary::Ends(&ends),
                ..Default::default()
            },
            &|_, _| true,
        )
        .unwrap();
    let member = p
        .prepare_member(&mut library, source.pin, "word/document.xml", &|_, _| true)
        .unwrap();
    assert_eq!(member.storage.literal_bytes, 0);
    let view_pin = member.storage.pin;
    let auth = |r, a| r == revision && a == Access::View(view_pin.recipe);
    let reader = library.reader(source.pin, &auth);
    assert!(reader.restore().is_err());
    let stream = reader.view(view_pin).unwrap();
    assert_eq!(stream.stats.chunks, 1);
    assert_eq!(
        member
            .ticket
            .extract(&stream, FormatLimits::default())
            .unwrap(),
        b"<p>quantity 001.000</p>".repeat(100)
    );
    let mut changed = member.ticket;
    changed.original.len -= 1;
    assert!(changed.extract(&stream, FormatLimits::default()).is_err());
    assert!(
        member
            .ticket
            .extract(
                &stream,
                FormatLimits {
                    max_output_bytes: 10,
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert!(
        p.prepare_member(&mut library, source.pin, "word/media/asset.bin", &auth)
            .is_err()
    );
}

#[test]
fn malformed_and_oversized_zip_inputs_stay_out_of_the_specialized_path() {
    let reject = |data: &[u8]| assert!(Package::open(data, FormatLimits::default()).is_err());
    for n in 0..SIMPLE.len() {
        reject(&SIMPLE[..n])
    }
    let mut surplus = SIMPLE.to_vec();
    surplus.push(0);
    reject(&surplus);
    let header = SIMPLE.windows(4).position(|v| v == b"PK\x01\x02").unwrap();
    for (pos, b) in [
        (header + 8, 1),
        (header + 10, 99),
        (header + 42, 1),
        (header + 46, b'/'),
        (header + 41, 0xa0),
        (header + 28, 255),
        (6, 1),
        (14, 37),
    ] {
        let mut changed = SIMPLE.to_vec();
        changed[pos] = b;
        reject(&changed);
    }
    for fragment in [b"../x", b"X:\\x", b"././", b"/dev", b"a//b", b"w\0rd"] {
        let mut v = SIMPLE.to_vec();
        v[30..34].copy_from_slice(fragment);
        v[header + 46..header + 50].copy_from_slice(fragment);
        reject(&v);
    }
    let mut bad_desc = DESCRIPTOR.to_vec();
    let descriptor = bad_desc
        .windows(4)
        .position(|v| v == b"PK\x07\x08")
        .unwrap();
    bad_desc[descriptor + 5] ^= 1;
    reject(&bad_desc);
    let d = FormatLimits::default();
    for limits in [
        FormatLimits {
            max_input_bytes: SIMPLE.len() - 1,
            ..d
        },
        FormatLimits { max_parts: 1, ..d },
        FormatLimits {
            max_decoded_bytes: 2400,
            ..d
        },
        FormatLimits {
            max_expansion: 2,
            ..d
        },
        FormatLimits {
            max_output_bytes: 20,
            ..d
        },
    ] {
        assert!(Package::open(SIMPLE, limits).is_err())
    }
    for member in Package::open(SIMPLE, d).unwrap().members() {
        let mut v = SIMPLE.to_vec();
        v[member.payload_range().start] ^= 0x40;
        assert!(
            Package::open(&v, d)
                .unwrap()
                .member(member.name())
                .unwrap()
                .read()
                .is_err()
        );
    }
}

#[test]
fn rejected_packages_and_absent_page_workers_do_not_block_exact_retention() {
    use compression_formats::pdf::PreparedPdf;
    use custom_compression::{Engine, Identity, library::*};
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let mut zip = SIMPLE.to_vec();
    let central = zip.windows(4).position(|p| p == b"PK\x01\x02").unwrap();
    zip[6] |= 1;
    zip[central + 8] |= 1;
    let pdf = include_bytes!("../vectors/manual.pdf");
    let allow = |_, _| true;
    let mut pins = Vec::new();
    for (idx, bytes) in [zip.as_slice(), pdf.as_slice()].into_iter().enumerate() {
        let r = Revision {
            scope: Scope(5),
            item: idx as u128,
            version: 1,
        };
        let stored = lib
            .retain(
                r,
                bytes,
                Retention {
                    expected: Some(Identity::of(bytes)),
                    ..Default::default()
                },
                &allow,
            )
            .unwrap();
        let limits = FormatLimits::default();
        match idx {
            0 => assert!(Package::open(bytes, limits).is_err()),
            _ => assert!(PreparedPdf::open(bytes, &[], &[], limits).is_err()),
        }
        pins.push((stored.pin, bytes));
    }
    let reopened = Library::new(Engine::default(), lib.into_store());
    for (pin, bytes) in pins {
        assert_eq!(
            reopened.reader(pin, &allow).restore().unwrap().as_ref(),
            bytes
        );
    }
}
