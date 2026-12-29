use custom_compression::{Engine, library::*};

fn request(start: u64, end: u64, weight: u64) -> WeightedRange {
    WeightedRange {
        range: start..end,
        weight,
    }
}

#[test]
fn isolate_a_frequent_window_but_coalesce_when_fetches_are_expensive() {
    let engine = Engine::default();
    let reads = [request(4, 6, 5), request(0, 10, 1)];
    let planner = BoundaryPlanner {
        max_block: 10,
        read_charge: 0,
        chunk_charge: 1,
        ..Default::default()
    };
    let narrow = planner.plan(&engine, 10, &[], &reads).unwrap();
    assert_eq!(narrow.ends, [4, 6, 10]);
    assert_eq!(
        (
            narrow.cost.weighted_bytes,
            narrow.cost.weighted_reads,
            narrow.cost.score
        ),
        (20, 8, 23)
    );
    let expensive = BoundaryPlanner {
        read_charge: 20,
        ..planner
    };
    let wide = expensive.plan(&engine, 10, &[], &reads).unwrap();
    assert_eq!(wide.ends, [10]);
    assert_eq!(wide.cost.score, 181);
    assert_eq!(
        narrow.cost,
        planner.evaluate(&engine, 10, &narrow.ends, &reads).unwrap()
    );
}

#[test]
fn a_binding_chunk_cap_requires_a_different_optimum() {
    use custom_compression::Limits;
    let reads = [request(4, 6, 5), request(0, 10, 1)];
    let config = BoundaryPlanner {
        max_block: 10,
        read_charge: 0,
        chunk_charge: 1,
        ..Default::default()
    };
    for limits in [
        Limits {
            max_chunks: 2,
            ..Default::default()
        },
        Limits {
            max_manifest_bytes: 172,
            ..Default::default()
        },
        Limits {
            max_stored_bytes: 302,
            ..Default::default()
        },
    ] {
        let engine = Engine::new(limits);
        let proposed = config.plan(&engine, 10, &[], &reads).unwrap();
        assert_eq!(proposed.ends, [4, 10]);
        assert_eq!(proposed.cost.score, 42);
        assert!(proposed.transitions > 6);
        let exact = BoundaryPlanner {
            max_transitions: proposed.transitions,
            ..config
        };
        assert_eq!(exact.plan(&engine, 10, &[], &reads).unwrap(), proposed);
        let short = BoundaryPlanner {
            max_transitions: proposed.transitions - 1,
            ..config
        };
        assert!(matches!(
            short.plan(&engine, 10, &[], &reads),
            Err(custom_compression::Error::Limit("boundary transitions"))
        ));
        assert!(config.plan(&engine, 10, &[4, 6], &reads).is_err());
        assert!(config.evaluate(&engine, 10, &[4, 6, 10], &reads).is_err());
    }
}

fn generated_numbers(mut state: u64) -> impl FnMut(u64) -> u64 {
    move |n| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 8) % n
    }
}

fn brute_force(
    length: u64,
    required: &[u64],
    reads: &[WeightedRange],
    planner: BoundaryPlanner,
    cap: u32,
    guard: u64,
) -> Option<(Vec<u64>, BoundaryCost)> {
    use std::collections::BTreeSet;
    // Construct a set independently, trying every subset of byte boundaries.
    let mut cuts = BTreeSet::new();
    let mut origin = 0;
    for end in required.iter().copied().chain([length]) {
        cuts.extend(((origin + 1)..end).filter(|p| (p - origin) % (planner.max_block as u64) == 0));
        if guard < planner.max_block as u64 {
            cuts.extend(((origin + 1)..end).filter(|&p| {
                (p - origin) % guard == 0
                    && !reads.iter().any(|r| r.range.start < p && p < r.range.end)
            }));
        }
        cuts.insert(end);
        origin = end;
    }
    for r in reads {
        cuts.extend([r.range.start, r.range.end]);
    }
    (0..1u32 << (length - 1))
        .filter_map(|mask| {
            let ends = (1..=length)
                .filter(|n| *n == length || mask & (1 << (*n - 1)) != 0)
                .collect::<Vec<_>>();
            if ends.len() > cap as usize
                || required.iter().any(|n| !ends.contains(n))
                || ends.iter().any(|n| !cuts.contains(n))
            {
                return None;
            }
            let mut start = 0;
            let mut cost = BoundaryCost::default();
            for &end in &ends {
                let bytes = end - start;
                if bytes > planner.max_block as u64
                    || (bytes > guard
                        && (start..end).any(|p| !reads.iter().any(|r| r.range.contains(&p))))
                {
                    return None;
                }
                cost.score += u128::from(planner.chunk_charge);
                for r in reads {
                    if start < r.range.end && end > r.range.start {
                        let w = u128::from(r.weight);
                        cost.weighted_reads += w;
                        cost.weighted_bytes += w * u128::from(bytes);
                        cost.score += w * (u128::from(bytes) + u128::from(planner.read_charge));
                    }
                }
                start = end;
            }
            Some((ends, cost))
        })
        .min_by(|(a, left), (b, right)| {
            (left.score, a.len())
                .cmp(&(right.score, b.len()))
                .then_with(|| a.iter().rev().cmp(b.iter().rev()))
        })
}

#[test]
fn match_every_legal_partition_with_and_without_a_binding_chunk_cap() {
    use custom_compression::Limits;
    let mut next = generated_numbers(1432);
    let mut feasible = 0;
    let mut constrained = 0;
    for length in 1u64..=9 {
        for i in 0..192 {
            let mut reads = Vec::new();
            if i % 2 == 0 {
                // All positions are potential boundaries.
                reads.extend((0..length).map(|p| request(p, p + 1, 1)));
            }
            for k in 0..next(8) {
                let a = next(length);
                let b = a + 1 + next(length - a);
                let weight = if k == 0 && i % 3 == 0 {
                    10_000
                } else {
                    1 + next(7)
                };
                reads.push(request(a, b, weight));
            }
            let required = (1..=length).filter(|_| next(6) == 0).collect::<Vec<_>>();
            let max_chunks = 1 + next(length) as u32;
            let engine = Engine::new(Limits {
                max_chunks,
                ..Default::default()
            });
            let config = BoundaryPlanner {
                max_block: 1 + next(length) as usize,
                read_charge: next(6),
                chunk_charge: next(10),
                ..Default::default()
            };
            let expected = brute_force(length, &required, &reads, config, max_chunks, u64::MAX);
            let actual = config.plan(&engine, length, &required, &reads);
            if let Some((ends, cost)) = expected {
                let plan = actual.unwrap();
                assert_eq!(
                    plan.ends, ends,
                    "{reads:?} {required:?} {config:?} {max_chunks}"
                );
                assert_eq!(plan.cost, cost);
                reads.reverse();
                assert_eq!(
                    plan,
                    config.plan(&engine, length, &required, &reads).unwrap()
                );
                let free = config
                    .plan(&Engine::default(), length, &required, &reads)
                    .unwrap();
                constrained += usize::from(free.ends.len() > max_chunks as usize);
                feasible += 1;
            } else {
                assert!(matches!(
                    actual,
                    Err(custom_compression::Error::Limit("boundary chunks"))
                ));
            }
        }
    }
    assert!(feasible > 900 && feasible < 1700, "feasible {feasible}");
    assert!(constrained > 15, "constrained {constrained}");
}

#[test]
fn arithmetic_limit_is_inclusive_and_an_overflowing_alternative_can_lose() {
    use custom_compression::Error;
    let engine = Engine::default();
    let config = BoundaryPlanner {
        read_charge: u64::MAX,
        chunk_charge: 0,
        ..Default::default()
    };
    let heavy = [request(0, 2, u64::MAX)];
    let max = config.plan(&engine, 2, &[], &heavy).unwrap();
    assert_eq!(max.cost.score, u128::MAX);
    assert_eq!(max.ends, [2]);
    let more = BoundaryPlanner {
        chunk_charge: 1,
        ..config
    };
    assert!(matches!(
        more.plan(&engine, 2, &[], &heavy),
        Err(Error::Limit("boundary cost"))
    ));
    let rare = [request(1, 2, u64::MAX)];
    assert!(matches!(
        config.evaluate(&engine, 3, &[3], &rare),
        Err(Error::Limit("boundary cost"))
    ));
    assert_eq!(config.plan(&engine, 3, &[], &rare).unwrap().ends, [1, 2, 3]);
    assert!(
        config
            .plan(
                &engine,
                3,
                &[],
                &[request(1, 2, u64::MAX), request(1, 2, u64::MAX)]
            )
            .is_err()
    );
}

#[test]
fn validate_empty_inputs_required_ends_ranges_limits_and_control_before_any_answer() {
    use custom_compression::{Control, Error, Limits};
    let engine = Engine::default();
    let config = BoundaryPlanner::default();
    let empty = config.plan(&engine, 0, &[], &[]).unwrap();
    assert_eq!(empty.points, 1);
    assert_eq!(empty.cost, BoundaryCost::default());
    assert!(empty.ends.is_empty());
    assert_eq!(
        config.plan(&engine, 12, &[3, 12], &[]).unwrap().ends,
        [3, 12]
    );
    for required in [&[0][..], &[13], &[4, 3], &[4, 4], &[12, 12]] {
        assert!(matches!(
            config.plan(&engine, 12, required, &[]),
            Err(Error::Invalid(_))
        ));
    }
    for bad in [
        request(0, 0, 1),
        request(3, 2, 1),
        request(12, 13, 1),
        request(2, 4, 0),
    ] {
        assert!(
            config
                .plan(&engine, 12, &[], std::slice::from_ref(&bad))
                .is_err()
        );
        assert!(config.evaluate(&engine, 12, &[12], &[bad]).is_err());
    }
    for ends in [&[][..], &[5], &[10, 10], &[4, 5, 13]] {
        assert!(config.evaluate(&engine, 12, ends, &[]).is_err());
    }
    let reads = [request(2, 5, 1)];
    let five = BoundaryPlanner {
        max_events: 5,
        max_block: 6,
        ..config
    };
    let plan = five.plan(&engine, 12, &[], &reads).unwrap();
    assert_eq!(plan.points, 5);
    let four = BoundaryPlanner {
        max_events: 4,
        ..five
    };
    assert!(matches!(
        four.plan(&engine, 12, &[], &reads),
        Err(Error::Limit("boundary events"))
    ));
    let zero = BoundaryPlanner {
        max_block: 0,
        ..five
    };
    assert!(zero.plan(&engine, 12, &[], &reads).is_err());
    for limits in [
        Limits {
            max_stored_bytes: 203,
            ..Default::default()
        },
        Limits {
            max_manifest_bytes: 131,
            ..Default::default()
        },
        Limits {
            max_chunks: 0,
            ..Default::default()
        },
        Limits {
            max_total_bytes: 11,
            ..Default::default()
        },
        Limits {
            max_encoded_block: 60,
            ..Default::default()
        },
        Limits {
            max_working_bytes: 64,
            ..Default::default()
        },
        Limits {
            max_expansion: 0,
            ..Default::default()
        },
    ] {
        assert!(matches!(
            config.plan(&Engine::new(limits), 12, &[], &reads),
            Err(Error::Limit(_))
        ));
    }
    let unlimited = Engine::new(Limits {
        max_total_bytes: u64::MAX,
        max_stored_bytes: u64::MAX,
        ..Default::default()
    });
    assert!(config.plan(&unlimited, u64::MAX, &[], &[]).is_err());
    assert!(config.plan(&unlimited, u64::MAX - 4096, &[], &[]).is_err());
    let control = Control::default();
    let cancelled = Engine::default().with_control(control.clone());
    control.cancel();
    assert!(matches!(
        config.plan(&cancelled, 12, &[], &reads),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        config.evaluate(&cancelled, 12, &[12], &reads),
        Err(Error::Cancelled)
    ));
    let timed = Engine::default().with_control(Control::until(std::time::Instant::now()));
    assert!(matches!(
        config.plan(&timed, 0, &[], &[]),
        Err(Error::Limit("deadline"))
    ));
}

#[test]
fn ordinary_retention_needs_only_the_ends_and_enforces_live_grants() {
    use custom_compression::{CodecId, Error, Identity, Limits, Options};
    let limits = Limits {
        max_encoded_block: 66,
        max_stored_bytes: 304,
        max_manifest_bytes: 172,
        ..Default::default()
    };
    let engine = Engine::new(limits);
    let reads = [request(3, 10, 4), request(0, 6, 3), request(6, 12, 17)];
    let p = BoundaryPlanner::default()
        .plan(&engine, 12, &[6], &reads)
        .unwrap();
    assert_eq!(p.ends, [6, 12]);
    let source = b"hello-world!";
    let revision = Revision {
        scope: Scope(48),
        item: 20,
        version: 1,
    };
    let mut store = Library::new(engine, MemoryStore::default());
    let approved = Identity::of(source);
    let retained = store
        .retain(
            revision,
            &source[..],
            Retention {
                boundary: Boundary::Ends(&p.ends),
                encoding: Options::require(CodecId::STORE),
                expected: Some(approved),
            },
            &|r, a| r == revision && a == Access::Retain,
        )
        .unwrap();
    assert_eq!(retained.referenced_bytes, 304);
    assert_eq!(retained.manifest_bytes, 172);
    let mut baseline = Library::new(Engine::new(limits), MemoryStore::default());
    let fixed = baseline
        .retain(
            revision,
            &source[..],
            Retention {
                boundary: Boundary::Fixed(6),
                encoding: Options::require(CodecId::STORE),
                expected: Some(approved),
            },
            &|_, _| true,
        )
        .unwrap();
    assert_eq!(fixed.pin, retained.pin);
    let original = retained.pin;
    let (mut bytes, mut reads_done) = (0, 0);
    for r in reads {
        let access = Access::Range {
            start: r.range.start,
            end: r.range.end,
        };
        let grant = |rev, a| rev == revision && a == access;
        let reader = store.reader(original, &grant);
        let got = reader
            .read_range_in(r.range.clone(), &mut Session::default())
            .unwrap();
        assert_eq!(
            got.bytes,
            source[r.range.start as usize..r.range.end as usize]
        );
        bytes += u128::from(got.stats.decoded_bytes) * u128::from(r.weight);
        reads_done += u128::from(got.stats.chunks) * u128::from(r.weight);
        assert!(matches!(reader.restore(), Err(Error::Denied)));
    }
    assert_eq!(
        (bytes, reads_done),
        (p.cost.weighted_bytes, p.cost.weighted_reads)
    );
    let fresh = Library::new(Engine::default(), store.into_store());
    assert_eq!(
        fresh
            .reader(original, &|r, a| r == revision && a == Access::Original)
            .restore()
            .unwrap()
            .as_ref(),
        source
    );
    let reader = fresh.reader(original, &|_, _| false);
    assert!(matches!(reader.read_range(3..10), Err(Error::Denied)));
}

#[test]
fn a_chunk_touching_an_unobserved_byte_must_fit_the_smaller_limit() {
    let planner = BoundaryPlanner {
        max_block: 16,
        chunk_charge: 10_000,
        read_charge: 500,
        ..Default::default()
    };
    let engine = Engine::default();
    let reads = [request(4, 8, 10), request(7, 10, 5), request(10, 12, 1)];
    let normal = planner.plan(&engine, 16, &[], &reads).unwrap();
    assert_eq!(normal.ends, [16]);
    // The overlap and abutting third interval jointly cover the middle.
    let guarded = planner.plan_guarded(&engine, 16, &[], &reads, 4).unwrap();
    assert_eq!(guarded.ends, [4, 12, 16]);
    assert_eq!(guarded.cost.weighted_reads, 16);
    assert_eq!(guarded.cost.weighted_bytes, 128);
    assert_eq!(
        planner.plan_guarded(&engine, 16, &[], &reads, 16).unwrap(),
        normal
    );
    assert_eq!(
        planner
            .plan_guarded(&engine, 16, &[], &reads, usize::MAX)
            .unwrap(),
        normal
    );
    let gap = [request(4, 8, 10), request(9, 12, 5)];
    let split = planner.plan_guarded(&engine, 16, &[], &gap, 4).unwrap();
    assert_eq!(split.ends, [4, 8, 12, 16]);
}

#[test]
fn guarded_search_matches_exhaustive_partitions_and_bounds_every_possible_query() {
    use custom_compression::{Error, Limits};
    let mut next = generated_numbers(9074);
    let (mut feasible, mut queries, mut binding) = (0, 0, 0);
    for length in 1u64..=10 {
        for i in 0..256 {
            let mut reads = Vec::new();
            for j in 0..next(6) {
                let start = next(length);
                let end = start + 1 + next(length - start);
                reads.push(request(
                    start,
                    end,
                    if j == 0 && i % 3 == 0 {
                        8192
                    } else {
                        1 + next(12)
                    },
                ));
            }
            let mandatory = (1..=length).filter(|_| next(7) == 0).collect::<Vec<_>>();
            let max_chunks = 1 + next(length) as u32;
            let engine = Engine::new(Limits {
                max_chunks,
                ..Default::default()
            });
            let max_block = 1 + next(length + 1);
            let guard = 1 + next(max_block);
            let planner = BoundaryPlanner {
                max_block: max_block as usize,
                chunk_charge: next(64),
                read_charge: next(32),
                ..Default::default()
            };
            let expected = brute_force(length, &mandatory, &reads, planner, max_chunks, guard);
            let solve = |e: &Engine, work: &[WeightedRange]| {
                planner.plan_guarded(e, length, &mandatory, work, guard as usize)
            };
            let actual = solve(&engine, &reads);
            let Some((ends, cost)) = expected else {
                assert!(
                    matches!(actual, Err(Error::Limit("boundary chunks"))),
                    "{length} {reads:?} {mandatory:?} {planner:?} {max_chunks} {guard} {actual:?}"
                );
                continue;
            };
            let plan = actual.unwrap();
            assert_eq!(
                plan.ends, ends,
                "{length} {reads:?} {mandatory:?} {planner:?} {max_chunks} {guard}"
            );
            assert_eq!(plan.cost, cost);
            reads.reverse();
            assert_eq!(solve(&engine, &reads).unwrap(), plan);
            binding += usize::from(
                solve(&Engine::default(), &reads).unwrap().ends.len() > max_chunks as usize,
            );
            feasible += 1;
            let limit = |p: u64| {
                if reads.iter().any(|r| r.range.contains(&p)) {
                    max_block
                } else {
                    guard
                }
            };
            for first in 0..length {
                for last in first..length {
                    let span = [request(first, last + 1, 1)];
                    let actual = planner.evaluate(&engine, length, &ends, &span).unwrap();
                    let budget = (last - first + 1) + (limit(first) - 1) + (limit(last) - 1);
                    assert!(actual.weighted_bytes <= u128::from(budget));
                    queries += 1;
                }
            }
        }
    }
    assert!(feasible > 1250 && feasible < 2450, "feasible {feasible}");
    assert!(queries > 14000, "queries {queries}");
    assert!(binding > 15, "binding {binding}");
}

#[test]
fn guard_stops_count_only_gaps_and_preserve_hard_budgets() {
    use custom_compression::{Control, Error, Limits};
    let planner = BoundaryPlanner {
        max_block: 10,
        max_events: 6,
        ..Default::default()
    };
    let exact = Limits {
        max_chunks: 4,
        max_manifest_bytes: 252,
        max_stored_bytes: 512,
        ..Default::default()
    };
    // From mandatory offset 2, the usual grid contributes 12. A six-byte
    // outer limit adds 8 and 14, rather than restarting the grid from 12.
    let engine = Engine::new(exact);
    let fit = |p: BoundaryPlanner, e: &Engine| p.plan_guarded(e, 20, &[2], &[], 6);
    let plan = fit(planner, &engine).unwrap();
    assert_eq!(plan.ends, [2, 8, 14, 20]);
    assert_eq!(plan.points, 6);
    assert!(matches!(
        fit(
            BoundaryPlanner {
                max_events: 5,
                ..planner
            },
            &engine
        ),
        Err(Error::Limit("boundary events"))
    ));
    assert!(matches!(
        fit(
            BoundaryPlanner {
                max_transitions: plan.transitions - 1,
                ..planner
            },
            &engine
        ),
        Err(Error::Limit("boundary transitions"))
    ));
    for low in [
        Limits {
            max_chunks: 3,
            ..exact
        },
        Limits {
            max_manifest_bytes: 251,
            ..exact
        },
        Limits {
            max_stored_bytes: 511,
            ..exact
        },
    ] {
        let capped = Engine::new(low);
        assert!(planner.plan(&capped, 20, &[2], &[]).is_ok());
        assert!(matches!(
            fit(planner, &capped),
            Err(Error::Limit("boundary chunks"))
        ));
    }
    let tiny = Engine::new(Limits {
        max_working_bytes: 140,
        ..exact
    });
    assert!(matches!(
        fit(planner, &tiny),
        Err(Error::Limit("boundary memory"))
    ));
    let control = Control::default();
    let cancelled = Engine::new(exact).with_control(control.clone());
    control.cancel();
    assert!(matches!(fit(planner, &cancelled), Err(Error::Cancelled)));
    let plain = Engine::default();
    assert!(
        planner
            .plan_guarded(&plain, 0, &[], &[], 2)
            .unwrap()
            .ends
            .is_empty()
    );
    assert!(matches!(
        planner.plan_guarded(&plain, 0, &[], &[], 0),
        Err(Error::Invalid("unobserved block"))
    ));
    let wide = BoundaryPlanner {
        max_block: 1 << 20,
        max_events: 4,
        ..planner
    };
    let full = [request(0, 1 << 20, 1)];
    let normal = wide.plan(&plain, 1 << 20, &[], &full).unwrap();
    assert_eq!(
        wide.plan_guarded(&plain, 1 << 20, &[], &full, 1).unwrap(),
        normal
    );
    assert!(matches!(
        wide.plan_guarded(&plain, 1 << 20, &[], &[], 1),
        Err(Error::Limit("boundary events"))
    ));
}

#[test]
fn a_guard_can_meet_a_reader_work_limit_without_relaxing_any_other_read() {
    use custom_compression::{CodecId, Error, Identity, Limits, Options};
    let data = b"0123456789ABCDEF";
    let training = [request(4, 12, 1)];
    let planner = BoundaryPlanner {
        chunk_charge: 10_000,
        ..Default::default()
    };
    let rev = Revision {
        scope: Scope(2),
        item: 5,
        version: 1,
    };
    for guard in [16, 4] {
        let engine = Engine::new(Limits {
            max_read_work: 4,
            ..Default::default()
        });
        let layout = planner
            .plan_guarded(&engine, 16, &[], &training, guard)
            .unwrap();
        let mut lib = Library::new(engine, MemoryStore::default());
        let pin = lib
            .retain(
                rev,
                &data[..],
                Retention {
                    expected: Some(Identity::of(data)),
                    boundary: Boundary::Ends(&layout.ends),
                    encoding: Options::require(CodecId::STORE),
                },
                &|r, a| r == rev && a == Access::Retain,
            )
            .unwrap()
            .pin;
        let grant = |r, a| r == rev && matches!(a, Access::Range { .. });
        let reader = lib.reader(pin, &grant);
        let unseen = reader.read_range_in(1..2, &mut Session::default());
        if guard == 4 {
            let answer = unseen.unwrap();
            assert_eq!(answer.bytes, b"1");
            assert_eq!(answer.stats.decoded_bytes, 4);
        } else {
            assert!(matches!(unseen, Err(Error::Limit("read work"))));
        }
        // A large observed chunk or several intersecting chunks can exceed four.
        for span in [6..7, 3..5] {
            assert!(matches!(
                reader.read_range(span),
                Err(Error::Limit("read work"))
            ));
        }
        assert!(matches!(
            lib.reader(pin, &|_, _| false).read_range(1..2),
            Err(Error::Denied)
        ));
    }
}
