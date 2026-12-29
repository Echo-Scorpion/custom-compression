use compression_formats::{
    FormatLimits,
    video::{FileMovie, Movie, MovieLimits},
};
use custom_compression::{Control, Identity};
use std::io::Cursor;

#[path = "file_movie/streams.rs"]
mod streams;

const TAIL: &[u8] = include_bytes!("../vectors/tail.mp4");
const FRONT: &[u8] = include_bytes!("../vectors/front.mp4");

#[test]
fn both_orders_produce_the_complete_approved_front_layout_in_small_steps() {
    for bytes in [TAIL, FRONT] {
        let mut source = Cursor::new(bytes);
        source.set_position(911);
        let mut staging = Vec::new();
        let limits = MovieLimits {
            step_bytes: 257,
            ..Default::default()
        };
        let movie = FileMovie::stage(
            &mut source,
            Identity::of(bytes),
            limits,
            &Control::default(),
            &mut staging,
        )
        .unwrap();
        assert_eq!(staging, FRONT);
        assert_eq!(movie.original(), Identity::of(bytes));
        assert_eq!(movie.playback(), Identity::of(FRONT));
        assert_eq!(movie.front_indexed(), bytes == FRONT);
        assert_eq!(movie.dimensions(), (96, 64));
        let reference = Movie::open(bytes, FormatLimits::default()).unwrap();
        assert_eq!(movie.video().samples(), reference.video().samples());
        assert_eq!(
            movie.audio().unwrap().samples(),
            reference.audio().unwrap().samples()
        );
    }
}

use std::time::Duration;

fn inspect(bytes: &[u8], limits: MovieLimits) -> custom_compression::Result<FileMovie> {
    FileMovie::open(
        &mut Cursor::new(bytes),
        Identity::of(bytes),
        limits,
        &Control::default(),
    )
}

#[test]
fn a_detached_index_charges_its_track_storage_but_drops_the_movie_bytes() {
    let index = inspect(TAIL, MovieLimits::default())
        .unwrap()
        .into_playback_index()
        .unwrap();
    let video = index.video().samples();
    let audio = index.audio().unwrap().samples();
    let minimum = size_of_val(&index)
        + size_of_val(video)
        + size_of_val(audio)
        + video.iter().filter(|s| s.sync).count() * size_of::<usize>();
    assert!(index.capacity_bytes() > minimum);
    assert!(index.capacity_bytes() < TAIL.len());
    let charge = index.capacity_bytes();
    index.seek(Duration::from_millis(123)).unwrap();
    assert_eq!(index.capacity_bytes(), charge);
}

#[test]
fn detached_index_points_at_playback_ranges_for_every_millisecond() {
    let expected = Movie::open(FRONT, FormatLimits::default())
        .unwrap()
        .into_index();
    for bytes in [FRONT, TAIL] {
        let original = Movie::open(bytes, FormatLimits::default()).unwrap();
        let plan = inspect(
            bytes,
            MovieLimits {
                step_bytes: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            plan.boundaries(1024, 256).unwrap(),
            original.boundaries(1024).unwrap()
        );
        assert!(plan.boundaries(1024, 2).is_err());
        let actual = plan.into_playback_index().unwrap();
        assert_eq!(actual.identity(), Identity::of(FRONT));
        assert_eq!(actual.video().samples(), expected.video().samples());
        assert_eq!(
            actual.audio().unwrap().samples(),
            expected.audio().unwrap().samples()
        );
        for ms in 0..2000 {
            let at = Duration::from_millis(ms);
            assert_eq!(actual.seek(at).unwrap(), expected.seek(at).unwrap());
        }
        assert!(actual.seek(Duration::from_secs(2)).is_err());
    }
}

use custom_compression::{Engine, Error, library::*};

#[test]
fn pinned_playback_preserves_original_recovery_and_has_no_grant_to_other_bytes() {
    let rev = Revision {
        scope: Scope(1),
        item: 4,
        version: 1,
    };
    let allow = |r, _| r == rev;
    for bytes in [TAIL, FRONT] {
        let plan = inspect(bytes, MovieLimits::default()).unwrap();
        let mut lib = Library::new(Engine::default(), MemoryStore::default());
        let ends = plan.boundaries(1024, 256).unwrap();
        let pin = lib
            .retain(
                rev,
                bytes,
                Retention {
                    boundary: Boundary::Ends(&ends),
                    expected: Some(plan.original()),
                    ..Default::default()
                },
                &allow,
            )
            .unwrap()
            .pin;
        let approved = Identity::of(FRONT);
        let wrong = Pin {
            original: Identity::of(b"other"),
            ..pin
        };
        assert!(matches!(
            plan.prepare(&mut lib, wrong, approved, &allow),
            Err(Error::Integrity)
        ));
        assert!(matches!(
            plan.prepare(&mut lib, pin, Identity::of(b"unknown"), &allow),
            Err(Error::Integrity)
        ));
        assert!(matches!(
            plan.prepare(&mut lib, pin, approved, &|_, a| a == Access::Prepare),
            Err(Error::Denied)
        ));
        let prepared = plan.prepare(&mut lib, pin, approved, &allow).unwrap();
        let view = prepared.pin;
        assert_eq!(view.output, approved);
        let expected = Movie::open(bytes, FormatLimits::default())
            .unwrap()
            .fast_start()
            .unwrap()
            .prepare(&mut lib, pin, &allow)
            .unwrap();
        assert_eq!(expected.pin, view);
        assert_eq!(expected.added_bytes, 0);
        assert_eq!(
            prepared.source_bytes,
            if bytes == TAIL { 16010 } else { 18234 }
        );
        let live = std::cell::Cell::new(true);
        let grant = |r, a| live.get() && r == rev && a == Access::View(view.recipe);
        assert!(matches!(
            lib.reader(pin, &grant).restore(),
            Err(Error::Denied)
        ));
        let index = plan.into_playback_index().unwrap();
        assert_eq!(index.identity(), view.output);
        let mut file = lib
            .reader(pin, &grant)
            .into_view_file(view, Session::default(), FRONT.len())
            .unwrap();
        let target = index.seek(Duration::from_millis(1799)).unwrap();
        for range in target.ranges(true) {
            let got = file.read_range(range.clone()).unwrap();
            assert_eq!(got.bytes, FRONT[range.start as usize..range.end as usize]);
        }
        live.set(false);
        assert!(matches!(file.read_range(target.data), Err(Error::Denied)));
        assert_eq!(lib.reader(pin, &allow).restore().unwrap().as_ref(), bytes);
    }
}

#[test]
fn report_covers_actual_work_and_each_budget_has_an_inclusive_edge() {
    let initial = MovieLimits {
        step_bytes: 127,
        ..Default::default()
    };
    let movie = inspect(TAIL, initial).unwrap();
    let stats = movie.stats();
    assert_eq!(stats.read_bytes, TAIL.len() as u64 + 32 + 2224);
    assert_eq!(stats.output_bytes, TAIL.len() as u64);
    assert_eq!(stats.buffer_bytes, 127);
    assert_eq!(stats.movie_bytes, 2224);
    assert_eq!(stats.samples, 119);
    assert!(stats.boxes >= 30 && stats.nal_units >= 24);
    assert!(stats.video_packet_bytes > stats.buffer_bytes);
    assert!(stats.work_bytes > stats.read_bytes / 3);
    let exact = MovieLimits {
        max_file_bytes: TAIL.len() as u64,
        max_movie_bytes: stats.movie_bytes,
        max_samples: stats.samples,
        max_boxes: stats.boxes,
        max_nal_units: stats.nal_units,
        max_video_packet_bytes: stats.video_packet_bytes,
        max_pixels: 96 * 64,
        max_work_bytes: stats.work_bytes,
        max_read_bytes: stats.read_bytes,
        max_operations: stats.operations,
        ..initial
    };
    inspect(TAIL, exact).unwrap();
    for limits in [
        MovieLimits {
            max_file_bytes: exact.max_file_bytes - 1,
            ..exact
        },
        MovieLimits {
            max_movie_bytes: exact.max_movie_bytes - 1,
            ..exact
        },
        MovieLimits {
            max_boxes: exact.max_boxes - 1,
            ..exact
        },
        MovieLimits {
            max_samples: exact.max_samples - 1,
            ..exact
        },
        MovieLimits {
            max_pixels: exact.max_pixels - 1,
            ..exact
        },
        MovieLimits {
            max_video_packet_bytes: exact.max_video_packet_bytes - 1,
            ..exact
        },
        MovieLimits {
            max_nal_units: exact.max_nal_units - 1,
            ..exact
        },
        MovieLimits {
            max_work_bytes: exact.max_work_bytes - 1,
            ..exact
        },
        MovieLimits {
            max_read_bytes: exact.max_read_bytes - 1,
            ..exact
        },
        MovieLimits {
            max_operations: exact.max_operations - 1,
            ..exact
        },
        MovieLimits {
            step_bytes: 0,
            ..exact
        },
    ] {
        assert!(
            matches!(inspect(TAIL, limits), Err(Error::Limit(_))),
            "{limits:?}"
        );
    }
}

#[test]
fn extended_movie_header_is_relocated_and_all_samples_remain_exact() {
    let mut bigger = TAIL[..16010].to_vec();
    bigger.extend_from_slice(b"\0\0\0\x01moov");
    bigger.extend_from_slice(&2232u64.to_be_bytes());
    bigger.extend_from_slice(&TAIL[16018..]);
    let reference = Movie::open(&bigger, FormatLimits::default())
        .unwrap()
        .fast_start()
        .unwrap();
    let mut bytes = Vec::new();
    let plan = FileMovie::stage(
        &mut Cursor::new(&bigger),
        Identity::of(&bigger),
        MovieLimits {
            step_bytes: 3,
            ..Default::default()
        },
        &Control::default(),
        &mut bytes,
    )
    .unwrap();
    assert_eq!(reference.bytes(), bytes);
    let expected = Movie::open(&bytes, FormatLimits::default())
        .unwrap()
        .into_index();
    let checked = plan.into_playback_index().unwrap();
    assert_eq!(expected.video().samples(), checked.video().samples());
    assert_eq!(
        expected.audio().unwrap().samples(),
        checked.audio().unwrap().samples()
    );
}

#[test]
fn alignment_isolates_the_coded_media_from_movable_metadata() {
    for (bytes, expected) in [(TAIL, 48..16010), (FRONT, 2272..18234)] {
        let plan = inspect(bytes, MovieLimits::default()).unwrap();
        assert_eq!(plan.media_range(), expected);
        let mut start = 0;
        let mut covered = 0;
        for end in plan.boundaries(3072, 128).unwrap() {
            assert!((1..=3072).contains(&(end - start)));
            if start < expected.end && expected.start < end {
                assert!(start >= expected.start && end <= expected.end);
                covered += end - start;
            }
            start = end;
        }
        assert_eq!(covered, expected.end - expected.start);
        assert_eq!(start, bytes.len() as u64);
    }
}

#[test]
fn only_shifted_chunk_offsets_need_literal_storage_in_a_split_index() {
    use compression_formats::video::IndexStorage;
    use custom_compression::TransformId;
    let rev = Revision {
        scope: Scope(12),
        item: 42,
        version: 3,
    };
    let allow = |r, _| r == rev;
    for bytes in [FRONT, TAIL] {
        let plan = inspect(bytes, MovieLimits::default())
            .unwrap()
            .with_index_storage(IndexStorage::OffsetTables);
        let mut lib = Library::new(Engine::default(), MemoryStore::default());
        let ends = plan.boundaries(1024, 256).unwrap();
        let tables = plan.offset_tables().collect::<Vec<_>>();
        assert_eq!(tables.len(), 2);
        assert!(tables[0].end < tables[1].start);
        let mut total = 0;
        for t in &tables {
            assert!(ends.contains(&t.start) && ends.contains(&t.end));
            assert!((t.end - t.start).is_multiple_of(4));
            total += t.end - t.start;
        }
        assert!(total > 0 && total < 2224);
        let pin = lib
            .retain(
                rev,
                bytes,
                Retention {
                    boundary: Boundary::Ends(&ends),
                    ..Default::default()
                },
                &allow,
            )
            .unwrap()
            .pin;
        let mut options = lib.view_options();
        options.block_size = 48;
        options.encoding = options.encoding.with_transform(TransformId::DELTA32);
        let p = plan
            .prepare_with(&mut lib, pin, Identity::of(FRONT), options, &allow)
            .unwrap();
        assert_eq!(
            p.literal_output_bytes(),
            if bytes == TAIL { total } else { 0 }
        );
        let prepared = Movie::open(bytes, FormatLimits::default())
            .unwrap()
            .fast_start()
            .unwrap()
            .prepare(&mut lib, pin, &allow)
            .unwrap();
        assert_eq!(p.pin.spec, prepared.pin.spec);
        assert_eq!(p.pin.output, prepared.pin.output);
        if bytes == TAIL {
            assert_ne!(p.pin.recipe, prepared.pin.recipe);
        }
        let grant = |r, a| r == rev && a == Access::View(p.pin.recipe);
        assert_eq!(lib.reader(pin, &grant).view(p.pin).unwrap().as_ref(), FRONT);
        assert!(matches!(
            lib.reader(pin, &grant).restore(),
            Err(Error::Denied)
        ));
        if bytes == TAIL {
            assert!(matches!(
                lib.reader(pin, &grant).view(prepared.pin),
                Err(Error::Denied)
            ));
        }
    }
}

#[test]
fn first_frame_windows_including_audio_can_be_bounded_independently() {
    use compression_formats::video::IndexStorage;
    for bytes in [TAIL, FRONT] {
        for layout in [IndexStorage::Whole, IndexStorage::OffsetTables] {
            let plan = inspect(bytes, MovieLimits::default())
                .unwrap()
                .with_index_storage(layout);
            let reference = Movie::open(bytes, FormatLimits::default())
                .unwrap()
                .into_index();
            let ends = plan.restart_boundaries(1 << 20, 100).unwrap();
            assert_eq!(ends.last().copied(), Some(bytes.len() as u64));
            assert!(ends.windows(2).all(|v| v[0] < v[1]));
            for ms in [0, 500, 1000, 1500] {
                let window = reference.seek(Duration::from_millis(ms)).unwrap();
                assert_eq!(window.target, window.restart);
                assert!(ends.contains(&window.data.start));
                assert!(ends.contains(&window.data.end));
            }
            if layout == IndexStorage::OffsetTables {
                for t in plan.offset_tables() {
                    assert!(ends.contains(&t.start) && ends.contains(&t.end));
                }
            }
            let mut start = 0;
            for end in plan.restart_boundaries(199, 200).unwrap() {
                assert!((1..=199).contains(&(end - start)));
                start = end;
            }
            assert!(plan.restart_boundaries(1 << 20, ends.len() - 1).is_err());
            assert!(plan.restart_boundaries(0, 100).is_err());
        }
    }
}

const INTRO: &[u8] = include_bytes!("../vectors/intro.mp4");

#[test]
fn expired_audio_does_not_extend_a_late_video_seek() {
    let reference = Movie::open(INTRO, FormatLimits::default())
        .unwrap()
        .into_index();
    let plan = inspect(INTRO, MovieLimits::default()).unwrap();
    let audio = reference.audio().unwrap();
    let last = audio.samples().last().unwrap();
    assert_eq!(
        (last.pts + i64::from(last.duration)) * 2,
        i64::from(audio.timescale())
    );
    let cuts = plan.restart_boundaries(1 << 20, 64).unwrap();
    let actual = plan.into_playback_index().unwrap();
    for ms in [500, 1000, 1500, 1999] {
        let time = Duration::from_millis(ms);
        let got = actual.seek(time).unwrap();
        assert_eq!(got, reference.seek(time).unwrap());
        let first = &actual.video().samples()[got.restart].range;
        let last = &actual.video().samples()[got.target].range;
        assert_eq!(got.data, first.start as u64..last.end as u64);
        assert!(cuts.contains(&(first.start as u64)));
        assert!(cuts.contains(&(first.end as u64)));
    }
}

#[test]
fn short_audio_after_all_the_video_does_not_reverse_restart_cuts() {
    // Interleave by track instead of time. Keep the old packets and
    // references except for the checked stco offsets in this fixture.
    let original = inspect(INTRO, MovieLimits::default()).unwrap();
    let mut moved = INTRO.to_vec();
    let mut cursor = original.media_range().start as usize;
    let mut table = std::collections::BTreeMap::new();
    for track in [original.video(), original.audio().unwrap()] {
        for packet in track.samples() {
            let data = &INTRO[packet.range.clone()];
            table.insert(packet.range.start as u32, cursor as u32);
            moved[cursor..cursor + data.len()].copy_from_slice(data);
            cursor += data.len();
        }
    }
    assert_eq!(cursor as u64, original.media_range().end);
    for offsets in original.offset_tables() {
        for address in moved[offsets.start as usize..offsets.end as usize].chunks_exact_mut(4) {
            let prior = u32::from_be_bytes(address[..].try_into().unwrap());
            address.copy_from_slice(&table[&prior].to_be_bytes());
        }
    }
    let file = inspect(&moved, MovieLimits::default()).unwrap();
    let ends = file.restart_boundaries(1 << 20, 64).unwrap();
    let index = file.into_playback_index().unwrap();
    let early = index.seek(Duration::ZERO).unwrap();
    let late = index.seek(Duration::from_millis(500)).unwrap();
    assert!(early.data.end > late.data.end);
    for value in [
        early.data.start,
        early.data.end,
        late.data.start,
        late.data.end,
    ] {
        assert!(ends.contains(&value));
    }
    assert!(ends.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn the_same_field_map_covers_original_and_shifted_tables_across_odd_cuts() {
    use compression_formats::video::{IndexStorage, IndexTransforms};
    use custom_compression::{CodecId, Options, TransformId as T};
    let revision = Revision {
        scope: Scope(1),
        item: 8,
        version: 1,
    };
    let producer =
        |r, a| r == revision && matches!(a, Access::Original | Access::Prepare | Access::Retain);
    let transforms = IndexTransforms {
        offsets: T::DELTA32,
        sizes: T::SHUFFLE32,
        runs: T::SHUFFLE32,
    };
    for bytes in [TAIL, FRONT] {
        for storage in [IndexStorage::Whole, IndexStorage::OffsetTables] {
            let movie = inspect(bytes, MovieLimits::default())
                .unwrap()
                .with_index_storage(storage);
            let fields = movie.original_regions(transforms).unwrap();
            let options = Options::require(CodecId::STORE);
            let whole = Chunk {
                index: 0,
                offset: 0,
                bytes,
            };
            let ChunkPlan::Sections { sections, .. } = fields.plan(&whole, options).unwrap() else {
                panic!("missing fields")
            };
            let mut at = 0;
            let mut found = Vec::new();
            for section in sections {
                let end = at + section.len as u64;
                if section.transform == T::DELTA32 {
                    found.push(at..end)
                }
                at = end;
            }
            assert_eq!(at, bytes.len() as u64);
            assert_eq!(found, movie.offset_tables().collect::<Vec<_>>());
            let mut lib = Library::new(Engine::default(), MemoryStore::default());
            let pin = lib
                .retain_planned(
                    revision,
                    bytes,
                    Retention {
                        boundary: Boundary::Fixed(513),
                        expected: Some(movie.original()),
                        ..Default::default()
                    },
                    &producer,
                    |chunk| fields.plan(&chunk, options),
                )
                .unwrap()
                .pin;
            let mut stream = lib.view_options();
            stream.block_size = 241;
            stream.encoding = options;
            let saved = movie
                .prepare_grouped(
                    &mut lib,
                    pin,
                    Identity::of(FRONT),
                    stream,
                    transforms,
                    &producer,
                )
                .unwrap();
            assert_eq!(saved.literal_bytes == 0, bytes == FRONT);
            let allowed = |r, a| r == revision && a == Access::View(saved.pin.recipe);
            assert_eq!(
                lib.reader(pin, &allowed).view(saved.pin).unwrap().as_ref(),
                FRONT
            );
            assert_eq!(
                lib.reader(pin, &producer).restore().unwrap().as_ref(),
                bytes
            );
            assert!(matches!(
                movie.prepare_grouped(
                    &mut lib,
                    pin,
                    Identity::of(b"wrong"),
                    stream,
                    transforms,
                    &producer
                ),
                Err(Error::Integrity)
            ));
            let bad = IndexTransforms {
                offsets: T::SECTIONS,
                ..transforms
            };
            assert!(movie.original_regions(bad).is_err());
            assert!(
                movie
                    .prepare_grouped(&mut lib, pin, Identity::of(FRONT), stream, bad, &producer)
                    .is_err()
            );
        }
    }
}
