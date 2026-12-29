use compression_formats::{FormatLimits, video::Movie};
use custom_compression::digest;

const SOURCE: &[u8] = include_bytes!("../vectors/tail.mp4");
const FRONT: &[u8] = include_bytes!("../vectors/front.mp4");

#[test]
fn every_sample_matches_independent_demuxing_including_reordering_audio_and_lead_in() {
    let movie = Movie::open(FRONT, FormatLimits::default()).unwrap();
    assert!(movie.front_indexed());
    assert_eq!(movie.dimensions(), (96, 64));
    assert_eq!(movie.video().timescale(), 12_288);
    assert_eq!(movie.audio().unwrap().timescale(), 48_000);
    let tracks = [movie.video(), movie.audio().unwrap()];
    let mut seen = [0, 0];
    for line in include_str!("../vectors/samples.csv").lines() {
        let fields = line.split(',').collect::<Vec<_>>();
        let n = |i: usize| fields[i].parse::<i64>().unwrap();
        let i = n(0) as usize;
        let sample = &tracks[i].samples()[seen[i]];
        assert_eq!(sample.pts, n(1));
        assert_eq!(sample.dts, n(2));
        assert_eq!(i64::from(sample.duration), n(3));
        assert_eq!(sample.range, n(4) as usize..(n(4) + n(5)) as usize);
        assert_eq!(sample.sync, n(6) == 1);
        let hash = digest(&FRONT[sample.range.clone()])
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        assert_eq!(hash, fields[7]);
        seen[i] += 1;
    }
    assert_eq!(seen, [24, 95]);
    assert_eq!(tracks[0].samples().len(), seen[0]);
    assert_eq!(tracks[1].samples().len(), seen[1]);
    assert!(
        !Movie::open(SOURCE, FormatLimits::default())
            .unwrap()
            .front_indexed()
    );
}

use custom_compression::{Engine, Error, Identity, library::*};
fn allow(_: Revision, _: Access) -> bool {
    true
}
fn rev() -> Revision {
    Revision {
        scope: Scope(1),
        item: 71,
        version: 3,
    }
}

#[test]
fn relocating_chunk_offsets_reuses_interleaved_samples_in_a_fully_approved_playback() {
    let limits = FormatLimits::default();
    let movie = Movie::open(SOURCE, limits).unwrap();
    let view = movie.fast_start().unwrap();
    assert_eq!(view.bytes(), FRONT);
    let front = Movie::open(view.bytes(), limits).unwrap();
    let copied = front.fast_start().unwrap();
    assert_eq!(copied.bytes(), FRONT);
    assert_eq!(front.video().samples()[0].range.start, 2272);
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let ends = movie.boundaries(1024).unwrap();
    let stored = lib
        .retain(
            rev(),
            SOURCE,
            Retention {
                boundary: Boundary::Ends(&ends),
                expected: Some(Identity::of(SOURCE)),
                ..Default::default()
            },
            &allow,
        )
        .unwrap();
    let prepared = view.prepare(&mut lib, stored.pin, &allow).unwrap();
    assert_eq!(prepared.pin.spec.fidelity, Fidelity::OriginalStreams);
    assert_eq!(prepared.literal_output_bytes(), 2224);
    assert_eq!(prepared.source_bytes, 16010);
    let acl = |r, a| r == rev() && a == Access::View(prepared.pin.recipe);
    let reader = lib.reader(stored.pin, &acl);
    assert!(matches!(reader.restore(), Err(Error::Denied)));
    assert_eq!(reader.view(prepared.pin).unwrap().as_ref(), FRONT);
    let mut session = Session::new(8192, 128);
    for (start, end) in [
        (0, 1024),
        (32, 2790),
        (18233, 18234),
        (500, 18000),
        (5105, 6014),
    ] {
        let got = reader
            .view_range(prepared.pin, start..end, &mut session)
            .unwrap();
        assert_eq!(got.bytes, FRONT[start as usize..end as usize]);
    }
    let original = lib
        .reader(stored.pin, &allow)
        .complete(&mut session)
        .unwrap();
    assert_eq!(original.original.as_ref(), SOURCE);
    assert!(original.stats.reused_bytes > 0);
}

use std::time::Duration;
#[test]
fn seek_respects_presentation_order_and_a_closed_restart_point() {
    let d = FormatLimits::default();
    for source in [FRONT, SOURCE] {
        let index = Movie::open(source, d).unwrap().into_index();
        assert_eq!(index.identity(), Identity::of(source));
        for i in 0..24u64 {
            let t = Duration::from_millis((1000 * i).div_ceil(12));
            let seek = index.seek(t).unwrap();
            assert_eq!(seek.pts, 1024 * i as i64);
            assert_eq!(seek.restart, ((i / 6) * 6) as usize);
            let samples = index.video().samples();
            assert!(samples[seek.restart].sync);
            assert_eq!(samples[seek.target].pts, seek.pts);
            assert!(seek.restart <= seek.target);
            assert!(seek.data.start <= samples[seek.restart].range.start as u64);
            assert!(seek.data.end >= samples[seek.target].range.end as u64);
            assert_eq!(seek.index.is_none(), source == FRONT);
            assert_eq!(seek.prefix, 0..if source == FRONT { 2272 } else { 48 });
            assert!(seek.data.end - seek.data.start < source.len() as u64 / 2);
        }
        let b = index.seek(Duration::from_millis(84)).unwrap();
        assert_eq!((b.target, b.pts), (2, 1024));
        assert_eq!(index.seek(Duration::from_millis(83)).unwrap().target, 0);
        assert!(index.seek(Duration::from_secs(2)).is_err());
        assert!(index.seek(Duration::MAX).is_err());
    }
}

fn both_reject(bytes: &[u8]) -> bool {
    use compression_formats::video::{FileMovie, MovieLimits};
    use custom_compression::Control;
    Movie::open(bytes, FormatLimits::default()).is_err()
        && FileMovie::open(
            &mut std::io::Cursor::new(bytes),
            Identity::of(bytes),
            MovieLimits {
                step_bytes: 5,
                ..Default::default()
            },
            &Control::default(),
        )
        .is_err()
}

#[test]
fn unsupported_and_contradictory_containers_cannot_generate_a_special_view() {
    let d = FormatLimits::default();
    for n in 0..FRONT.len() {
        assert!(Movie::open(&FRONT[..n], d).is_err());
    }
    for n in [0, 1, 7, 8, 15, 16, 31, 32, 33, 2256, 2272, FRONT.len() - 1] {
        assert!(both_reject(&FRONT[..n]));
    }
    let pos = |id: &[u8; 4]| FRONT.windows(4).position(|w| w == id).unwrap() + 4;
    for (tag, k) in [
        (b"stco", 8),
        (b"stsc", 8),
        (b"stts", 8),
        (b"stsz", 8),
        (b"ctts", 8),
        (b"elst", 15),
        (b"stss", 8),
        (b"mdhd", 12),
        (b"stsd", 7),
        (b"url ", 3),
        (b"avcC", 4),
        (b"mdat", 0),
        (b"stco", 12),
    ] {
        let mut b = FRONT.to_vec();
        b[pos(tag) + k] ^= 0x7f;
        assert!(both_reject(&b), "{}", std::str::from_utf8(tag).unwrap());
    }
    for (tag, other) in [
        (b"mdia", b"moof"),
        (b"avc1", b"encv"),
        (b"mdat", b"free"),
        (b"stsz", b"stz2"),
        (b"moov", b"mvex"),
    ] {
        let mut b = FRONT.to_vec();
        let k = b.windows(4).rposition(|w| w == tag).unwrap();
        b[k..k + 4].copy_from_slice(other);
        assert!(both_reject(&b));
    }
    for cap in [
        FormatLimits {
            max_input_bytes: 100,
            ..d
        },
        FormatLimits {
            max_parts: 118,
            ..d
        },
        FormatLimits {
            max_decoded_bytes: 700,
            ..d
        },
        FormatLimits {
            max_pixels: 6143,
            ..d
        },
    ] {
        assert!(Movie::open(FRONT, cap).is_err());
    }
    assert!(
        Movie::open(
            SOURCE,
            FormatLimits {
                max_output_bytes: 100,
                ..d
            }
        )
        .unwrap()
        .fast_start()
        .is_err()
    );
    assert!(both_reject(b"webm"));
    let mut source = SOURCE.to_vec();
    source.extend_from_slice(b"\0\0\0\x08free");
    assert!(both_reject(&source));
}

const PREVIEW: &[u8] = include_bytes!("../vectors/preview.mp4");
#[test]
fn a_proxy_is_a_separate_approved_view_with_verified_clock_and_audio_packets() {
    let d = FormatLimits::default();
    let original = Movie::open(SOURCE, d).unwrap();
    let accepted = Identity::of(PREVIEW);
    let proxy = original
        .preview(PREVIEW, accepted, b"test-encoder-v1")
        .unwrap();
    assert_eq!(proxy.bytes(), PREVIEW);
    assert_eq!(proxy.spec().quality, 32);
    assert_eq!(proxy.spec().fidelity, Fidelity::Preview);
    assert_ne!(proxy.spec(), original.fast_start().unwrap().spec());
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(rev(), SOURCE, Retention::default(), &allow)
        .unwrap()
        .pin;
    let approved = proxy.prepare(&mut lib, pin, &allow).unwrap();
    let mut custom = lib.view_options();
    custom.block_size = 512;
    let parts = proxy.prepare_with(&mut lib, pin, custom, &allow).unwrap();
    assert_eq!(approved.pin.output, parts.pin.output);
    assert_ne!(approved.pin.recipe, parts.pin.recipe);
    let narrow = |r, a| r == pin.revision && a == Access::View(parts.pin.recipe);
    let reader = lib.reader(pin, &narrow);
    assert!(reader.view(approved.pin).is_err());
    let part = reader
        .view_range(parts.pin, 520..535, &mut Session::default())
        .unwrap();
    assert_eq!(part.stats.decoded_bytes, 512);
    assert_eq!(part.bytes, &PREVIEW[520..535]);
    assert_eq!(approved.source_bytes, 0);
    let acl = |_: Revision, a| a == Access::View(approved.pin.recipe);
    assert_eq!(
        lib.reader(pin, &acl).view(approved.pin).unwrap().as_ref(),
        PREVIEW
    );
    assert!(
        original
            .preview(PREVIEW, Identity::of(FRONT), b"fake")
            .is_err()
    );
    assert!(original.preview(PREVIEW, accepted, b"").is_err());
    assert!(
        original
            .preview(SOURCE, Identity::of(SOURCE), b"tail")
            .is_err()
    );
    assert!(
        Movie::open(PREVIEW, d)
            .unwrap()
            .preview(FRONT, Identity::of(FRONT), b"larger")
            .is_err()
    );
    let audio = Movie::open(PREVIEW, d).unwrap().audio().unwrap().samples()[3]
        .range
        .clone();
    let mut changed = PREVIEW.to_vec();
    changed[audio.start] ^= 0x10;
    assert!(
        original
            .preview(&changed, Identity::of(&changed), b"changed-audio")
            .is_err()
    );
}

#[cfg(feature = "images")]
#[test]
fn approved_poster_is_a_timed_view_and_cannot_grant_playback() {
    let d = FormatLimits::default();
    let movie = Movie::open(SOURCE, d).unwrap();
    let bytes = include_bytes!("../vectors/poster.png");
    let poster = movie
        .poster(
            Duration::from_secs(1),
            bytes,
            Identity::of(bytes),
            b"original-video-v1",
        )
        .unwrap();
    assert_eq!(poster.spec().kind, ViewKind::POSTER);
    assert_eq!(poster.spec().fidelity, Fidelity::Preview);
    assert_eq!(poster.bytes(), bytes);
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let p = lib
        .retain(rev(), SOURCE, Retention::default(), &allow)
        .unwrap()
        .pin;
    let small = poster.prepare(&mut lib, p, &allow).unwrap();
    let playback = movie
        .fast_start()
        .unwrap()
        .prepare(&mut lib, p, &allow)
        .unwrap();
    let acl = |r, a| r == rev() && a == Access::View(small.pin.recipe);
    assert_eq!(lib.reader(p, &acl).view(small.pin).unwrap().as_ref(), bytes);
    assert!(lib.reader(p, &acl).view(playback.pin).is_err());
    assert!(
        movie
            .poster(
                Duration::from_secs(2),
                bytes,
                Identity::of(bytes),
                b"bad time"
            )
            .is_err()
    );
    assert!(
        movie
            .poster(Duration::ZERO, bytes, Identity::of(SOURCE), b"bad digest")
            .is_err()
    );
    let other = include_bytes!("../vectors/alpha.png");
    assert!(
        movie
            .poster(Duration::ZERO, other, Identity::of(other), b"bad image")
            .is_err()
    );
}

#[test]
fn an_audio_configuration_change_cannot_masquerade_as_identical_access_units() {
    let d = FormatLimits::default();
    let original = Movie::open(SOURCE, d).unwrap();
    let mut b = PREVIEW.to_vec();
    let esds = b.windows(4).position(|p| p == b"esds").unwrap();
    let asc = esds
        + b[esds..]
            .windows(2)
            .position(|p| p == [0x11, 0x90])
            .unwrap();
    b[asc + 1] = 0x98;
    assert!(both_reject(&b));
    assert!(
        original
            .preview(&b, Identity::of(&b), b"changed-config")
            .is_err()
    );
    let mut b = PREVIEW.to_vec();
    b[asc + 1] = 0x88;
    assert!(
        original
            .preview(&b, Identity::of(&b), b"changed-channels")
            .is_err()
    );
}

#[test]
fn reject_non_square_display_pixels_and_keep_all_accepted_padding_layouts_seekable() {
    let d = FormatLimits::default();
    let mut b = PREVIEW.to_vec();
    let at = b.windows(4).position(|p| p == b"pasp").unwrap();
    b[at + 7] = 2;
    assert!(both_reject(&b));
    let mut padded = SOURCE.to_vec();
    let start = padded.windows(4).position(|p| p == b"moov").unwrap() - 4;
    padded.splice(start..start, *b"\0\0\0\x08free");
    let source = Movie::open(&padded, d).unwrap();
    let target = source.fast_start().unwrap();
    let result = Movie::open(target.bytes(), d).unwrap().into_index();
    assert_eq!(result.seek(Duration::from_millis(84)).unwrap().target, 2);
}

#[test]
fn movie_duration_agrees_with_the_longest_track() {
    let mut bad = FRONT.to_vec();
    let at = bad.windows(4).position(|s| s == b"mvhd").unwrap() + 20;
    assert_eq!(bad[at..at + 4], 96000u32.to_be_bytes());
    bad[at..at + 4].copy_from_slice(&480000u32.to_be_bytes());
    assert!(both_reject(&bad));
}

#[test]
fn every_avc_sample_needs_a_picture_and_a_supported_unit_header() {
    let mut bytes = FRONT.to_vec();
    assert_eq!(&bytes[4399..4404], &[0, 0, 2, 175, 0x41]);
    for header in [0x06, 0x00, 0x02, 0x07, 0x09, 0x0c, 0x15, 0x1f, 0x81] {
        bytes[4403] = header;
        assert!(both_reject(&bytes), "sample header {header:#04x}");
    }
}

#[test]
fn avc_parameter_sets_are_bounded_inside_the_configuration_record() {
    let start = FRONT.windows(4).position(|w| w == b"avcC").unwrap() + 4;
    assert_eq!(start, 551);
    for (at, value) in [
        (1, 255),
        (4, 3),
        (5, 0xe0),
        (5, 0xe2),
        (6, 0xff),
        (7, 0),
        (8, 0x68),
        (9, 66),
        (32, 0),
        (32, 2),
        (33, 0xff),
        (34, 0),
        (35, 0x67),
        (39, 1),
        (40, 0xff),
        (42, 1),
    ] {
        let mut bad = FRONT.to_vec();
        bad[start + at] = value;
        assert!(both_reject(&bad), "configuration offset {at}");
    }
}

#[test]
fn movie_and_track_headers_agree_on_supported_geometry_and_identifiers() {
    for (at, value) in [
        (68, 32768u32),  // playback rate
        (84, 131072),    // movie-level scale
        (112, u32::MAX), // translation
        (176, 0),        // missing video ID
        (1138, 0),       // missing audio ID
        (1138, 1),       // duplicate ID
        (164, 0),        // disabled video track
    ] {
        let mut bad = FRONT.to_vec();
        bad[at..at + 4].copy_from_slice(&value.to_be_bytes());
        assert!(both_reject(&bad), "movie or track offset {at}");
    }
}
