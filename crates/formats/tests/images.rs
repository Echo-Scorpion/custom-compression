#![cfg(feature = "images")]
use compression_formats::{
    FormatLimits,
    images::{Raster, Rect},
};

#[test]
fn oriented_image_views_keep_visible_pixels_and_captioned_previews_separate() {
    let src = include_bytes!("../vectors/rotated.jpg");
    let limits = FormatLimits::default();
    let raster = Raster::decode(src, limits).unwrap();
    assert_eq!(raster.size(), (48, 80));
    let area = Rect::new(0, 0, 10, 20);
    let view = raster.region(area).unwrap();
    assert_eq!(view.size(), (10, 20));
    assert_eq!(
        view.spec().fidelity,
        custom_compression::library::Fidelity::ExactPixels
    );
    assert_eq!(raster.pixel(0, 0).unwrap(), [0, 0, 254, 255]);
    let cropped = Raster::decode(view.png(), limits).unwrap();
    for y in 0..20 {
        for x in 0..10 {
            assert_eq!(cropped.pixel(x, y).unwrap(), raster.pixel(x, y).unwrap());
        }
    }
    let thumb = raster.thumbnail(24, 32).unwrap();
    assert_eq!(
        thumb.spec().fidelity,
        custom_compression::library::Fidelity::Preview
    );
    assert_eq!(thumb.size(), (19, 32));
    assert_eq!(
        Raster::decode(thumb.png(), limits).unwrap().size(),
        thumb.size()
    );
    assert_eq!(raster.thumbnail(512, 1024).unwrap().size(), raster.size());
}

const ALPHA: &[u8] = include_bytes!("../vectors/alpha.png");
#[test]
fn a_restricted_visible_crop_flattens_alpha_and_removes_hidden_rgb() {
    let lim = FormatLimits::default();
    for src in [ALPHA, include_bytes!("../vectors/alpha.webp").as_slice()] {
        let raster = Raster::decode(src, lim).unwrap();
        let r = Rect::new(30, 0, 20, 3);
        let p = raster.region(r).unwrap();
        assert_eq!(
            Raster::decode(p.png(), lim).unwrap().pixel(0, 0),
            Some([30, 0, 30, 0])
        );
        let visible = raster.visible_region(r, [255; 3]).unwrap();
        let public = Raster::decode(visible.png(), lim).unwrap();
        assert_eq!(public.pixel(0, 0), Some([255; 4]));
        assert_eq!(public.pixel(0, 1), Some([229, 225, 229, 255]));
        assert_ne!(p.spec(), visible.spec());
        assert_ne!(p.spec().fidelity, visible.spec().fidelity);
        assert_ne!(
            visible.spec(),
            raster.visible_region(r, [0; 3]).unwrap().spec()
        );
    }
}

use custom_compression::{Engine, Error, library::*};
fn rev(version: u64) -> Revision {
    Revision {
        scope: Scope(20),
        item: 6,
        version,
    }
}
fn allow(_: Revision, _: Access) -> bool {
    true
}

#[test]
fn opaque_or_unsupported_files_remain_recoverable_and_budgets_are_enforced() {
    let defaults = FormatLimits::default();
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    for (i, data) in [
        include_bytes!("../vectors/wide.png").as_slice(),
        include_bytes!("../vectors/animated.png"),
        include_bytes!("../vectors/profile.png"),
        b"unrecognized HEIC or CAD",
        &ALPHA[..ALPHA.len() - 1],
    ]
    .into_iter()
    .enumerate()
    {
        let pin = lib
            .retain(rev(i as u64), data, Retention::default(), &allow)
            .unwrap()
            .pin;
        assert!(Raster::decode(data, defaults).is_err());
        assert_eq!(lib.reader(pin, &allow).restore().unwrap().as_ref(), data);
    }
    for cap in [
        FormatLimits {
            max_input_bytes: ALPHA.len() - 1,
            ..defaults
        },
        FormatLimits {
            max_pixels: 99 * 51 - 1,
            ..defaults
        },
        FormatLimits {
            max_decoded_bytes: 99 * 51 * 8 - 1,
            ..defaults
        },
    ] {
        assert!(Raster::decode(ALPHA, cap).is_err());
    }
    let raster = Raster::decode(
        ALPHA,
        FormatLimits {
            max_output_bytes: 10,
            ..defaults
        },
    )
    .unwrap();
    assert!(raster.region(Rect::new(0, 0, 2, 2)).is_err());
    assert!(raster.thumbnail(1, 1).is_err());
    let r = Raster::decode(ALPHA, defaults).unwrap();
    assert!(r.thumbnail(0, 1).is_err());
    for area in [
        Rect::new(99, 50, 1, 1),
        Rect::new(0, 0, 0, 1),
        Rect::new(1, 0, u32::MAX, 1),
        Rect::new(0, 51, 1, 1),
        Rect::new(u32::MAX, 0, 2, 2),
    ] {
        assert!(r.region(area).is_err());
    }
    let preview = r.thumbnail(32, 32).unwrap();
    let src = lib
        .retain(rev(12), ALPHA, Retention::default(), &allow)
        .unwrap()
        .pin;
    let other = lib
        .retain(rev(13), b"other".as_slice(), Retention::default(), &allow)
        .unwrap()
        .pin;
    assert!(matches!(
        preview.prepare(&mut lib, other, &allow),
        Err(Error::Integrity)
    ));
    let view = preview.prepare(&mut lib, src, &allow).unwrap().pin;
    let reader = lib.reader(src, &|_, a| matches!(a, Access::View(_)));
    assert_eq!(reader.view(view).unwrap().as_ref(), preview.png());
    assert!(reader.restore().is_err());
}

#[test]
fn a_sparse_warm_cache_only_touches_intersecting_tiles_and_does_not_widen_access() {
    use compression_formats::images::TileGrid;
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let lim = FormatLimits::default();
    let pin = lib
        .retain(rev(14), ALPHA, Retention::default(), &allow)
        .unwrap()
        .pin;
    let area = Rect::new(28, 31, 22, 15);
    let target = Raster::decode(ALPHA, lim).unwrap().region(area).unwrap();
    let mut tiles = TileGrid::new(pin, (99, 51), 32, lim).unwrap();
    assert!(matches!(
        tiles.read(&lib, area, &allow),
        Err(Error::Missing)
    ));
    let built = tiles.ensure(&mut lib, area, &allow).unwrap();
    assert_eq!((built.created, built.hits), (4, 0));
    assert!(built.added_bytes > 0);
    let warm = tiles.ensure(&mut lib, area, &allow).unwrap();
    assert_eq!((warm.created, warm.hits, warm.added_bytes), (0, 4, 0));
    let smaller = Rect::new(37, 35, 3, 3);
    let only_views = |_: Revision, a: Access| matches!(a, Access::View(_));
    assert!(matches!(
        tiles.ensure(&mut lib, area, &only_views),
        Err(Error::Denied)
    ));
    let approved = tiles.read(&lib, area, &only_views).unwrap();
    assert_eq!(approved.view.png(), target.png());
    assert_eq!(approved.tiles, 4);
    assert_eq!(tiles.read(&lib, smaller, &only_views).unwrap().tiles, 1);
    let visible = approved.view.prepare(&mut lib, pin, &allow).unwrap().pin;
    let crop_only = |r, a| r == pin.revision && a == Access::View(visible.recipe);
    assert!(matches!(
        tiles.read(&lib, area, &crop_only),
        Err(Error::Denied)
    ));
    assert_eq!(
        lib.reader(pin, &crop_only).view(visible).unwrap().as_ref(),
        target.png()
    );
    assert!(lib.reader(pin, &crop_only).restore().is_err());
    let entries: Vec<_> = tiles.entries().collect();
    assert_eq!(entries.len(), 4);
    let copied = TileGrid::open(pin, (99, 51), 32, lim, entries.clone()).unwrap();
    assert_eq!(
        copied.read(&lib, area, &only_views).unwrap().view.png(),
        target.png()
    );
    let mut bad = entries.clone();
    bad[0].1.source.revision.version += 1;
    assert!(TileGrid::open(pin, (99, 51), 32, lim, bad).is_err());
    let mut bad = entries.clone();
    bad[0].0.x += 1;
    assert!(TileGrid::open(pin, (99, 51), 32, lim, bad).is_err());
    assert!(TileGrid::open(pin, (99, 51), 32, lim, entries.into_iter().cycle().take(5)).is_err());
    assert_eq!(tiles.evict(smaller).unwrap().len(), 1);
    assert!(tiles.read(&lib, area, &only_views).is_err());
    let restored = tiles.ensure(&mut lib, area, &allow).unwrap();
    assert_eq!(
        (restored.created, restored.hits, restored.added_bytes),
        (1, 3, 0)
    );
}

#[test]
fn tile_budget_applies_to_the_batch_and_revocation_invalidates_current_read() {
    use compression_formats::images::TileGrid;
    use std::cell::Cell;
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(rev(50), ALPHA, Retention::default(), &allow)
        .unwrap()
        .pin;
    let whole = Rect::new(0, 0, 99, 51);
    let single = Rect::new(0, 0, 20, 20);
    let d = FormatLimits::default();
    for limits in [
        FormatLimits { max_parts: 3, ..d },
        FormatLimits {
            max_input_bytes: 4800,
            ..d
        },
        FormatLimits {
            max_output_bytes: 4800,
            ..d
        },
    ] {
        let mut grid = TileGrid::new(pin, (99, 51), 32, limits).unwrap();
        assert!(grid.ensure(&mut lib, whole, &allow).is_err());
        assert_eq!(grid.entries().len(), 0);
        grid.ensure(&mut lib, single, &allow).unwrap();
    }
    let mut grid = TileGrid::new(pin, (99, 51), 32, d).unwrap();
    grid.ensure(&mut lib, whole, &allow).unwrap();
    let count = Cell::new(0u32);
    let acl = |_: Revision, _: Access| {
        count.set(count.get() + 1);
        count.get() <= 2
    };
    assert!(matches!(grid.read(&lib, single, &acl), Err(Error::Denied)));
}

#[cfg(feature = "jpeg-recovery")]
#[test]
fn exact_jpeg_candidate_recovers_exif_and_progressive_data_or_rejects_unsupported_input() {
    use compression_formats::images::{ExactJpeg, JPEG};
    use custom_compression::{Codec, Identity, Options};
    let mut engine = Engine::default();
    let limits = FormatLimits::default();
    let codec = ExactJpeg::new(limits);
    engine.register_codec(JPEG, codec).unwrap();
    for jpeg in [
        include_bytes!("../vectors/rotated.jpg").as_slice(),
        include_bytes!("../vectors/progressive.jpg"),
    ] {
        let b = engine.encode(jpeg, Options::require(JPEG)).unwrap();
        assert_eq!(
            engine.decode_verified(&b, Identity::of(jpeg)).unwrap(),
            jpeg
        );
        assert!(matches!(
            Engine::default().decode(&b),
            Err(Error::UnknownCodec(_))
        ));
        let mut other = Engine::default();
        other
            .register_codec(
                JPEG,
                ExactJpeg::new(FormatLimits {
                    max_pixels: 10,
                    ..limits
                }),
            )
            .unwrap();
        assert!(other.decode(&b).is_err());
        assert!(other.encode(jpeg, Options::require(JPEG)).is_err());
        let mut buf = vec![0u8; codec.encoded_bound(jpeg.len())];
        let n = codec.encode_into(jpeg, 0, &mut buf).unwrap();
        buf.truncate(n);
        let mut restored = vec![0u8; jpeg.len()];
        for i in [0, 4, 8, 12, buf.len() - 1] {
            assert!(codec.decode_into(&buf[..i], &mut restored).is_err());
        }
        buf.push(0);
        assert!(codec.decode_into(&buf, &mut restored).is_err());
    }
    for bad in [ALPHA, b"bad JPEG", b"\xff\xd8\xff\xd9"] {
        assert!(engine.encode(bad, Options::require(JPEG)).is_err());
        let fallback = engine.encode(bad, Options::default()).unwrap();
        assert_eq!(engine.decode(&fallback).unwrap(), bad);
    }
}

#[test]
fn webp_frame_area_is_checked_independently_of_the_advertised_canvas() {
    let small = FormatLimits {
        max_pixels: 16,
        ..Default::default()
    };
    let mut input = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec();
    // 1x1 canvas. An independent 99 x 51 lossy frame header must fail before entropy decoding.
    let header = b"VP8 \x0a\0\0\0\x10\0\0\x9d\x01\x2a\x63\0\x33\0";
    let lossless = include_bytes!("../vectors/alpha.webp");
    for raw in [header.as_slice(), &lossless[12..]] {
        input.truncate(30);
        input.extend_from_slice(raw);
        let n = (input.len() - 8) as u32;
        input[4..8].copy_from_slice(&n.to_le_bytes());
        assert!(matches!(
            Raster::decode(&input, small),
            Err(Error::Limit("decoded image area"))
        ));
        assert!(Raster::decode(&input, FormatLimits::default()).is_err());
    }
}
