use compression_formats::{FormatLimits, drawing::Mesh};
use custom_compression::{Engine, Error, library::*};

fn mesh(n: u32) -> Vec<u8> {
    let mut out = vec![b'M'; 80];
    out.extend_from_slice(&n.to_le_bytes());
    for i in 0..n {
        let a = i as f32;
        for v in [0., -0., 1., a, 0., 0., a + 1., 0., 0., a, 1., 0.] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out
}
fn allow(_: Revision, _: Access) -> bool {
    true
}
fn rev(version: u64) -> Revision {
    Revision {
        scope: Scope(3),
        item: 8,
        version,
    }
}

#[test]
fn a_triangle_group_shares_only_selected_records_and_leaves_the_native_file_exact() {
    let original = mesh(11);
    let m = Mesh::open(&original, FormatLimits::default()).unwrap();
    assert_eq!(m.count(), 11);
    let ends = m.boundaries(4, 512).unwrap();
    assert_eq!(ends, [84, 284, 484, 634]);
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let stored = lib
        .retain(
            rev(1),
            original.as_slice(),
            Retention {
                boundary: Boundary::Ends(&ends),
                ..Default::default()
            },
            &allow,
        )
        .unwrap();
    let selected = m.triangles(4..8).unwrap();
    assert_eq!(&selected.bytes()[84..], &original[284..484]);
    assert!(!selected.bytes().starts_with(&[b'M'; 16]));
    assert_eq!(
        Mesh::open(selected.bytes(), FormatLimits::default())
            .unwrap()
            .count(),
        4
    );
    let stored_view = selected.prepare(&mut lib, stored.pin, &allow).unwrap();
    assert_eq!(
        (stored_view.source_bytes, stored_view.literal_output_bytes()),
        (200, 84)
    );
    let limited = |_, a| a == Access::View(stored_view.pin.recipe);
    let reader = lib.reader(stored.pin, &limited);
    assert_eq!(
        reader.view(stored_view.pin).unwrap().as_ref(),
        selected.bytes()
    );
    assert!(matches!(reader.restore(), Err(Error::Denied)));
    assert_eq!(
        lib.reader(stored.pin, &allow).restore().unwrap().as_ref(),
        original
    );
    for r in [1..1, 4..12, 0..u32::MAX] {
        assert!(m.triangles(r).is_err());
    }
    assert!(Mesh::open(&original[1..], FormatLimits::default()).is_err());
    for i in [80, 84, 132] {
        let mut bad = original.clone();
        bad[i..i + 4].copy_from_slice(&f32::INFINITY.to_le_bytes());
        if i == 132 {
            bad[i] = 1;
        }
        assert!(Mesh::open(&bad, FormatLimits::default()).is_err());
    }
}

#[test]
fn delta_by_facet_component_is_reversible_for_every_bit_pattern() {
    use compression_formats::drawing::{FACETS, FacetDelta};
    use custom_compression::{CodecId, Options, Transform};
    let mut raw = mesh(4097).split_off(84);
    raw[8..12].copy_from_slice(&0xffc02345u32.to_le_bytes());
    raw[50 * 271..50 * 272].fill(255);
    let mut coded = vec![0; raw.len()];
    let mut exact = vec![0; raw.len()];
    assert_eq!(FacetDelta.forward(&raw, &mut coded).unwrap(), raw.len());
    assert_eq!(FacetDelta.reverse(&coded, &mut exact).unwrap(), raw.len());
    assert_eq!(exact, raw);
    assert!(FacetDelta.forward(&raw[1..], &mut coded).is_err());
    assert!(FacetDelta.reverse(&coded, &mut exact[1..]).is_err());
    let mut engine = Engine::default();
    engine.register_transform(FACETS, FacetDelta).unwrap();
    let b = engine
        .encode(
            &raw,
            Options::require(CodecId::STORE).with_transform(FACETS),
        )
        .unwrap();
    assert_eq!(engine.decode(&b).unwrap(), raw);
    assert!(Engine::default().decode(&b).is_err());
    #[cfg(feature = "zstd")]
    {
        let a = engine
            .encode(&raw, Options::require(CodecId::ZSTD))
            .unwrap();
        let b = engine
            .encode(&raw, Options::require(CodecId::ZSTD).with_transform(FACETS))
            .unwrap();
        assert!(b.len() < a.len());
    }
}

const DXF: &str = concat!(
    "  0\r\nSECTION\r\n2\r\nENTITIES\r\n",
    "0\r\nLINE\r\n8\r\nCUT\r\n10\r\n0\r\n20\r\n1.2300\r\n11\r\n10\r\n21\r\n12\r\n",
    "0\nCIRCLE\n8\nPRIVATE\n10\n-2\n20\n5\n40\n12\n",
    "0\nARC\n8\nCUT\n10\n2\n20\n5\n40\n1.7\n50\n5\n51\n161\n",
    "0\nENDSEC\n0\nEOF\n"
);
#[test]
fn drawing_layers_reuse_original_records_without_dependency_or_metadata_leakage() {
    use compression_formats::drawing::Dxf;
    let limits = FormatLimits::default();
    let file = Dxf::open(DXF.as_bytes(), limits).unwrap();
    assert_eq!(file.count(), 3);
    assert!(file.layer("missing").is_err());
    let cut = file.layer("CUT").unwrap();
    assert_eq!(Dxf::open(cut.bytes(), limits).unwrap().count(), 2);
    let plain = std::str::from_utf8(cut.bytes()).unwrap();
    assert!(plain.contains("1.2300\r\n"));
    assert!(!plain.contains("PRIVATE"));
    assert!(!plain.contains("CIRCLE"));
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let mut pins = Vec::new();
    for (idx, source) in [DXF.to_owned(), DXF.replace("1.2300", "1.2301")]
        .iter()
        .enumerate()
    {
        let file = Dxf::open(source.as_bytes(), limits).unwrap();
        let ends = file.boundaries(1, 2048).unwrap();
        let stored = lib
            .retain(
                rev(idx as u64 + 1),
                source.as_bytes(),
                Retention {
                    boundary: Boundary::Ends(&ends),
                    ..Default::default()
                },
                &allow,
            )
            .unwrap();
        if idx > 0 {
            assert_eq!(stored.created_chunks, 1);
            assert!(stored.reused_chunks >= 2);
        }
        pins.push(stored.pin);
    }
    assert!(matches!(
        cut.prepare(&mut lib, pins[1], &allow),
        Err(Error::Integrity)
    ));
    let prepared = cut.prepare(&mut lib, pins[0], &allow).unwrap();
    assert_eq!(prepared.literal_bytes, 0);
    let only = |_, a| a == Access::View(prepared.pin.recipe);
    assert_eq!(
        lib.reader(pins[0], &only)
            .view(prepared.pin)
            .unwrap()
            .as_ref(),
        cut.bytes()
    );
    for (from, to) in [
        ("LINE", "INSERT"),
        ("12\r\n", "NaN\r\n"),
        ("1.7", "-3"),
        ("8\nCUT", "8\nCUT\n8\nOTHER"),
        ("ENDSEC", "BLOCKS"),
        ("EOF", "EOF\n100\nBAD"),
        ("20\n5", "999\nMETA"),
        ("2\r\nENTITIES", "2\r\nHEADER"),
    ] {
        assert!(
            Dxf::open(DXF.replace(from, to).as_bytes(), limits).is_err(),
            "{to}"
        );
    }
    assert!(
        Dxf::open(
            DXF.as_bytes(),
            FormatLimits {
                max_parts: 2,
                ..limits
            }
        )
        .is_err()
    );
    let short = Dxf::open(
        DXF.as_bytes(),
        FormatLimits {
            max_output_bytes: 20,
            ..limits
        },
    )
    .unwrap();
    assert!(short.layer("CUT").is_err());
}
