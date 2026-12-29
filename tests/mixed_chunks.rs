use custom_compression::{
    CodecId, Engine, Identity, Options, Section, TransformId as T, digest, library::*,
};

const REV: Revision = Revision {
    scope: Scope(7),
    item: 3,
    version: 1,
};
fn grant(r: Revision, _: Access) -> bool {
    r == REV
}
fn sample() -> Vec<u8> {
    let mut bytes = b"data=".to_vec();
    bytes.extend((1..=1200u32).flat_map(u32::to_le_bytes));
    bytes
}
fn regions() -> Vec<Section> {
    vec![Section::new(5, T::NONE), Section::new(4800, T::PACK32)]
}

#[test]
fn a_mixed_chunk_and_a_plain_chunk_keep_separate_identities_and_reads() {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let head = sample();
    let mut data = head.clone();
    data.extend_from_slice(b"tail");
    let opts = Retention {
        boundary: Boundary::Fixed(head.len()),
        expected: Some(Identity::of(&data)),
        ..Default::default()
    };
    let mut seen = Vec::new();
    let retained = lib
        .retain_planned(REV, data.as_slice(), opts, &grant, |c| {
            seen.push((c.index, c.offset, c.bytes.len()));
            Ok(if c.index == 0 {
                ChunkPlan::Sections {
                    options: Options::default(),
                    sections: regions(),
                }
            } else {
                ChunkPlan::Block(Options::require(CodecId::STORE))
            })
        })
        .unwrap();
    assert_eq!(seen, [(0, 0, head.len()), (1, head.len() as u64, 4)]);
    assert_eq!(retained.created_chunks, 2);
    assert!(retained.added_bytes < 800);
    let reader = lib.reader(retained.pin, &grant);
    let part = reader.read_range(2..20).unwrap();
    assert_eq!(part.chunks, 1);
    assert_eq!(part.bytes, &data[2..20]);
    assert_eq!(reader.restore().unwrap().as_ref(), data);
    let block = Engine::default()
        .encode_sections(&head, &regions(), Options::default())
        .unwrap();
    assert_eq!(
        Engine::default().inspect(&block).unwrap().transform,
        T::SECTIONS
    );
    assert_eq!(
        lib.into_store()
            .get(Key::Block(REV.scope, digest(&block)), block.len())
            .unwrap(),
        block
    );
}

fn view_spec() -> ViewSpec {
    ViewSpec::new(ViewKind::PAGE, Fidelity::Derived, b"chart", b"worker-v1")
}

#[test]
fn literal_choices_see_exact_output_offsets_including_reused_original_spans() {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(REV, &b"from original"[..], Retention::default(), &grant)
        .unwrap()
        .pin;
    let data = sample();
    let mut literal = data.clone();
    literal.extend_from_slice(b"!");
    let parts = [
        Piece::Source(0..5),
        Piece::Literal(&literal),
        Piece::Source(5..13),
        Piece::Literal(&data),
    ];
    let full = [b"from ".as_slice(), &literal, b"original", &data].concat();
    let mut seen = Vec::new();
    let saved = lib
        .prepare_view_planned(
            pin,
            view_spec(),
            Identity::of(&full),
            &parts,
            LiteralPlan {
                block_size: data.len(),
                choose: &mut |c| {
                    seen.push((c.index, c.offset, c.bytes.len()));
                    Ok(if c.bytes.len() == 1 {
                        ChunkPlan::Block(Options::default())
                    } else {
                        ChunkPlan::Sections {
                            options: Options::default(),
                            sections: regions(),
                        }
                    })
                },
            },
            &grant,
        )
        .unwrap();
    assert_eq!(seen, [(0, 5, 4805), (1, 4810, 1), (2, 4819, 4805)]);
    assert_eq!(saved.source_bytes, 13);
    assert!(saved.literal_bytes < 520);
    assert!(saved.added_bytes < saved.recipe_bytes + saved.literal_bytes);
    let view_grant = |r, a| r == REV && a == Access::View(saved.pin.recipe);
    let reader = lib.reader(pin, &view_grant);
    let part = reader
        .view_range(saved.pin, 8..103, &mut Session::default())
        .unwrap();
    assert_eq!(part.stats.chunks, 1);
    assert_eq!(part.bytes, &full[8..103]);
    assert_eq!(reader.view(saved.pin).unwrap().as_ref(), full);
    assert!(reader.restore().is_err());
}

fn sections(options: Options, sections: Vec<Section>) -> ChunkPlan {
    ChunkPlan::Sections { options, sections }
}

#[test]
fn malformed_plans_never_result_in_a_manifest_or_an_approved_recipe() {
    use custom_compression::Error;
    let data = sample();
    for plan in [
        sections(Options::default(), vec![]),
        sections(Options::default(), vec![Section::new(0, T::NONE)]),
        sections(Options::default(), vec![Section::new(5, T::NONE)]),
        sections(Options::default(), vec![Section::new(1, T::NONE); 4097]),
        sections(
            Options::default(),
            vec![Section::new(data.len(), T::SECTIONS)],
        ),
        sections(
            Options::default(),
            vec![Section::new(data.len(), T::PACK32)],
        ),
        sections(Options::default().with_transform(T::SHUFFLE16), regions()),
        sections(Options::default(), vec![Section::new(usize::MAX, T::NONE)]),
        sections(
            Options::default(),
            vec![Section::new(data.len(), T(0x8001))],
        ),
    ] {
        let mut lib = Library::new(Engine::default(), MemoryStore::default());
        let invalid =
            lib.retain_planned(REV, data.as_slice(), Retention::default(), &grant, |_| {
                Ok(plan.clone())
            });
        assert!(invalid.is_err(), "{plan:?}");
        let store = lib.into_store();
        assert!(matches!(
            store.get(Key::Manifest(REV), 4096),
            Err(Error::Missing)
        ));
        let mut lib = Library::new(Engine::default(), store);
        let pin = lib
            .retain(REV, &b"original"[..], Retention::default(), &grant)
            .unwrap()
            .pin;
        assert!(
            lib.prepare_view_planned(
                pin,
                view_spec(),
                Identity::of(&data),
                &[Piece::Literal(&data)],
                LiteralPlan {
                    block_size: data.len(),
                    choose: &mut |_| Ok(plan.clone())
                },
                &grant
            )
            .is_err()
        );
        assert_eq!(
            lib.reader(pin, &grant).restore().unwrap().as_ref(),
            b"original"
        );
        let mut objects = 0;
        lib.into_store()
            .scan(REV.scope, &mut |key, _| {
                assert!(!matches!(key, Key::Recipe(..)));
                objects += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(objects, 2);
    }
}

#[test]
fn region_plans_are_ordered_aligned_nonoverlapping_and_bounded() {
    use custom_compression::Error;
    for fields in [
        vec![(0..9, T::PACK32)],
        vec![(0..8, T::PRESENT64)],
        vec![(0..8, T::SECTIONS)],
        vec![(0..8, T(0x8000))],
        vec![(0..8, T::NONE)],
        vec![(0..0, T::DELTA16)],
        vec![(11..15, T::DELTA32)],
        vec![(0..8, T::PACK64), (6..10, T::PACK32)],
        vec![(4..8, T::PACK32), (0..4, T::PACK32)],
    ] {
        assert!(RegionMap::new(12, fields).is_err())
    }
    let map = RegionMap::new(u64::MAX, [(u64::MAX - 16..u64::MAX, T::DELTA64)]).unwrap();
    let mut near = Chunk {
        index: u32::MAX,
        offset: u64::MAX - 12,
        bytes: &[0; 12],
    };
    let opts = Options::default();
    let ChunkPlan::Sections { sections, .. } = map.plan(&near, opts).unwrap() else {
        panic!("expected adjacent sections")
    };
    assert_eq!(
        sections,
        [Section::new(4, T::NONE), Section::new(8, T::DELTA64)]
    );
    assert!(map.plan(&near, opts.with_transform(T::SHUFFLE32)).is_err());
    near.offset += 1;
    assert!(map.plan(&near, opts).is_err());
    near.bytes = &[];
    assert!(map.plan(&near, opts).is_err());
    let fields = || (0..).step_by(4).map(|start| (start..start + 2, T::DELTA16));
    assert!(matches!(
        RegionMap::new(20000, fields()),
        Err(Error::Limit("region count"))
    ));
    let fragmented = RegionMap::new(16384, fields().take(4096)).unwrap();
    let data = vec![0; 16384];
    let chunk = Chunk {
        index: 0,
        offset: 0,
        bytes: &data,
    };
    assert!(matches!(
        fragmented.plan(&chunk, opts),
        Err(Error::Limit("section count"))
    ));
    let chunk = Chunk {
        bytes: &data[..8192],
        ..chunk
    };
    let ChunkPlan::Sections { sections, .. } = fragmented.plan(&chunk, opts).unwrap() else {
        panic!("expected sections")
    };
    assert_eq!(sections.len(), 4096);
}

#[cfg(feature = "zstd")]
#[test]
fn a_grouped_original_carries_its_checked_dictionary_to_an_empty_engine() {
    let mut engine = Engine::default();
    let dict = b"common values and names ".repeat(100);
    let key = engine.add_dictionary(&dict).unwrap();
    let mut lib = Library::new(engine, MemoryStore::default());
    let data = sample().repeat(3);
    let first = lib
        .retain_planned(
            REV,
            data.as_slice(),
            Retention {
                boundary: Boundary::Fixed(4805),
                ..Default::default()
            },
            &grant,
            |_| {
                Ok(sections(
                    Options::require(CodecId::ZSTD).with_dictionary(key),
                    regions(),
                ))
            },
        )
        .unwrap();
    assert_eq!(first.dictionary_bytes, dict.len() as u64);
    assert_eq!(
        (first.chunks, first.created_chunks, first.reused_chunks),
        (3, 1, 2)
    );
    let saved = Library::new(Engine::default(), lib.into_store());
    assert_eq!(
        saved.reader(first.pin, &grant).restore().unwrap().as_ref(),
        data
    );
}

#[test]
fn rejected_following_plans_may_leave_blocks_but_never_an_authoritative_result() {
    use custom_compression::{Error, Limits};
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let data = sample().repeat(2);
    let opts = Retention {
        boundary: Boundary::Fixed(4805),
        ..Default::default()
    };
    let choose = |part: Chunk<'_>| {
        if part.index == 0 {
            Ok(sections(Options::default(), regions()))
        } else {
            Err(Error::Denied)
        }
    };
    assert!(matches!(
        lib.retain_planned(REV, data.as_slice(), opts, &grant, choose),
        Err(Error::Denied)
    ));
    let mut blocks = 0;
    let store = lib.into_store();
    store
        .scan(REV.scope, &mut |key, _| {
            assert!(matches!(key, Key::Block(..)));
            blocks += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(blocks, 1);
    let mut lib = Library::new(Engine::default(), store);
    let first = lib
        .retain(REV, &b"private"[..], Retention::default(), &grant)
        .unwrap()
        .pin;
    assert!(matches!(
        lib.prepare_view_planned(
            first,
            view_spec(),
            Identity::of(&data),
            &[Piece::Literal(&data)],
            LiteralPlan {
                block_size: 4805,
                choose: &mut { choose }
            },
            &grant
        ),
        Err(Error::Denied)
    ));
    lib.into_store()
        .scan(REV.scope, &mut |key, _| {
            assert!(!matches!(key, Key::Recipe(..)));
            Ok(())
        })
        .unwrap();
    let mut small = Library::new(
        Engine::new(Limits {
            max_intermediate: 32,
            ..Default::default()
        }),
        MemoryStore::default(),
    );
    assert!(matches!(
        small.retain_planned(REV, data.as_slice(), opts, &grant, choose),
        Err(Error::Limit(_))
    ));
}

#[test]
fn a_numeric_map_transforms_complete_values_inside_each_arbitrary_split() {
    let data = [b"tag".as_slice(), &[0; 8], &[1; 16], &[2; 16], b"end"].concat();
    let map = RegionMap::new(
        data.len() as u64,
        [
            (3..11, T::SHUFFLE16),
            (11..27, T::PACK32),
            (27..43, T::DELTA64),
        ],
    )
    .unwrap();
    let plan = |a: usize, b: usize| {
        map.plan(
            &Chunk {
                index: 0,
                offset: a as u64,
                bytes: &data[a..b],
            },
            Options::default(),
        )
        .unwrap()
    };
    let ChunkPlan::Sections { sections, .. } = plan(4, 42) else {
        panic!("expected mixed regions")
    };
    assert_eq!(
        sections,
        [
            Section::new(1, T::NONE),
            Section::new(6, T::SHUFFLE16),
            Section::new(16, T::PACK32),
            Section::new(8, T::DELTA64),
            Section::new(7, T::NONE),
        ]
    );
    let ChunkPlan::Block(opts) = plan(10, 14) else {
        panic!("partial values must remain plain")
    };
    assert_eq!(opts.transform, T::NONE);
    let ChunkPlan::Block(opts) = plan(15, 23) else {
        panic!("no need for a directory")
    };
    assert_eq!(opts.transform, T::PACK32);
    for block in 1..=data.len() {
        let mut lib = Library::new(Engine::default(), MemoryStore::default());
        let original = lib
            .retain_planned(
                REV,
                data.as_slice(),
                Retention {
                    boundary: Boundary::Fixed(block),
                    ..Default::default()
                },
                &grant,
                |c| map.plan(&c, Options::require(CodecId::STORE)),
            )
            .unwrap();
        let view = lib
            .prepare_view_planned(
                original.pin,
                view_spec(),
                Identity::of(&data),
                &[Piece::Literal(&data)],
                LiteralPlan {
                    block_size: block,
                    choose: &mut |c| map.plan(&c, Options::require(CodecId::STORE)),
                },
                &grant,
            )
            .unwrap();
        assert_eq!(view.added_bytes, view.recipe_bytes);
        let reader = lib.reader(original.pin, &grant);
        assert_eq!(reader.restore().unwrap().as_ref(), data);
        assert_eq!(reader.view(view.pin).unwrap().as_ref(), data);
    }
}

#[test]
fn original_plan_callbacks_cannot_run_past_denial_or_publish_after_cancellation() {
    use custom_compression::{Control, Error};
    use std::cell::Cell;
    let data = sample();
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let live = Cell::new(true);
    struct Withdraw<'a>(&'a [u8], &'a Cell<bool>);
    impl std::io::Read for Withdraw<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            self.1.set(false);
            self.0.read(out)
        }
    }
    let input = Withdraw(data.as_slice(), &live);
    let denied = lib.retain_planned(REV, input, Retention::default(), &|_, _| live.get(), |_| {
        panic!("withdrew before planning")
    });
    assert!(matches!(denied, Err(Error::Denied)));

    for withdraw in [true, false] {
        let control = Control::default();
        let mut lib = Library::new(
            Engine::default().with_control(control.clone()),
            MemoryStore::default(),
        );
        live.set(true);
        let result = lib.retain_planned(
            REV,
            data.as_slice(),
            Retention::default(),
            &|_, _| live.get(),
            |_| {
                if withdraw {
                    live.set(false)
                } else {
                    control.cancel()
                }
                Ok(ChunkPlan::Block(Options::default()))
            },
        );
        assert!(matches!(
            (result, withdraw),
            (Err(Error::Denied), true) | (Err(Error::Cancelled), false)
        ));
        lib.into_store()
            .scan(REV.scope, &mut |_, _| panic!("created unapproved block"))
            .unwrap();
    }
}

#[test]
fn view_planning_requires_live_original_and_author_rights_and_cannot_add_a_dictionary() {
    use custom_compression::{Control, Error};
    use std::cell::Cell;
    let data = sample();
    let pieces = [Piece::Literal(&data)];
    let expected = Identity::of(&data);
    for action in [Access::Original, Access::Prepare] {
        let live = Cell::new(true);
        let access = |_: Revision, a: Access| a != action || live.get();
        let mut lib = Library::new(Engine::default(), MemoryStore::default());
        let pin = lib
            .retain(REV, &b"original"[..], Retention::default(), &grant)
            .unwrap()
            .pin;
        let bad = lib.prepare_view_planned(
            pin,
            view_spec(),
            Identity::of(&vec![0; data.len()]),
            &pieces,
            LiteralPlan {
                block_size: data.len(),
                choose: &mut |_| panic!("not checked"),
            },
            &access,
        );
        assert!(matches!(bad, Err(Error::Integrity)));
        for grouped in [true, false] {
            let opts = Options::default().with_dictionary([9; 32]);
            let forbidden = lib.prepare_view_planned(
                pin,
                view_spec(),
                expected,
                &pieces,
                LiteralPlan {
                    block_size: data.len(),
                    choose: &mut |_| {
                        Ok(if grouped {
                            sections(opts, regions())
                        } else {
                            ChunkPlan::Block(opts)
                        })
                    },
                },
                &access,
            );
            assert!(matches!(
                forbidden,
                Err(Error::Invalid("dictionary-backed literal"))
            ));
        }
        let denied = lib.prepare_view_planned(
            pin,
            view_spec(),
            expected,
            &pieces,
            LiteralPlan {
                block_size: data.len(),
                choose: &mut |_| {
                    live.set(false);
                    Ok(sections(Options::default(), regions()))
                },
            },
            &access,
        );
        assert!(matches!(denied, Err(Error::Denied)));
        let again = lib.prepare_view_planned(
            pin,
            view_spec(),
            expected,
            &pieces,
            LiteralPlan {
                block_size: data.len(),
                choose: &mut |_| panic!("denied"),
            },
            &access,
        );
        assert!(matches!(again, Err(Error::Denied)));
        let stop = Control::default();
        let mut lib = Library::new(
            Engine::default().with_control(stop.clone()),
            lib.into_store(),
        );
        let interrupted = lib.prepare_view_planned(
            pin,
            view_spec(),
            expected,
            &pieces,
            LiteralPlan {
                block_size: data.len(),
                choose: &mut |_| {
                    stop.cancel();
                    Ok(sections(Options::default(), regions()))
                },
            },
            &grant,
        );
        assert!(matches!(interrupted, Err(Error::Cancelled)));
        let mut objects = 0;
        lib.into_store()
            .scan(REV.scope, &mut |_, _| {
                objects += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(objects, 2);
    }
}
