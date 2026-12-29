use custom_compression::{
    Engine, Identity,
    library::Scope,
    policy::{Candidate, Delivery, Objective, Policy, Timing, Window, sets::*},
};
use std::time::Duration;

fn asset() -> Identity {
    Identity::of(b"requestable original bytes")
}
fn request(offset: u64) -> Delivery {
    Delivery::Range {
        source: asset(),
        offset,
        len: 1,
    }
}
fn cost(id: &str, bytes: u64, span: Delivery) -> Candidate<'_> {
    let t = Duration::from_micros(100);
    Candidate::new(id, span, Timing { median: t, p95: t }, 1, bytes)
}
fn task<'a>(id: &'a str, windows: &'a [Window<'a, 'a>]) -> Task<'a> {
    Task {
        id,
        policy: Policy {
            objective: Objective::Retained,
            ..Default::default()
        },
        windows,
    }
}
fn stored<'a>(id: &'a str, unique_bytes: u64, objects: &'a [Object]) -> Representation<'a> {
    Representation {
        id,
        unique_bytes,
        objects,
    }
}
fn object(scope: u128, key: u8, len: u64) -> Object {
    Object {
        scope: Scope(scope),
        identity: Identity {
            len,
            digest: [key; 32],
        },
    }
}

#[test]
fn shared_storage_can_beat_both_single_and_independent_winners() {
    let common = [object(1, 7, 50)];
    let always = [object(1, 9, 10)];
    let options = [
        stored("left", 45, &[]),
        stored("right", 45, &[]),
        stored("catalog", 66, &[]),
        stored("a", 2, &common),
        stored("b", 2, &common),
    ];
    let left = request(0);
    let right = request(9);
    let a = [Window {
        request: left,
        candidates: &[
            cost("left", 45, left),
            cost("a", 52, left),
            cost("catalog", 66, left),
        ],
    }];
    let b = [Window {
        request: right,
        candidates: &[
            cost("right", 45, right),
            cost("b", 52, right),
            cost("catalog", 66, right),
        ],
    }];
    let controls = [task("second", &b), task("first", &a)];
    let choose = |max_retained_bytes| {
        Planner {
            max_retained_bytes,
            ..Default::default()
        }
        .plan(&Engine::default(), &always, &options, &controls)
    };
    let chosen = choose(64).unwrap();
    assert_eq!(chosen.no_fit, None);
    assert_eq!(chosen.required_bytes, 10);
    assert_eq!(chosen.all_bytes, 220);
    assert_eq!(
        chosen.single.unwrap(),
        Plan {
            representations: vec!["catalog"],
            retained_bytes: 76
        }
    );
    assert_eq!(
        chosen.independent.unwrap(),
        Plan {
            representations: vec!["left", "right"],
            retained_bytes: 100
        }
    );
    assert_eq!(
        chosen.plan.unwrap(),
        Plan {
            representations: vec!["a", "b"],
            retained_bytes: 64
        }
    );
    assert_eq!(chosen.tasks[0].task, "first");
    assert_eq!(chosen.tasks[0].eligible, ["left", "a", "catalog"]);
    assert_eq!(chosen.tasks[0].selected, Some("a"));
    assert_eq!(chosen.tasks[1].selected, Some("b"));
    let impossible = choose(63).unwrap();
    assert_eq!(impossible.no_fit, Some(NoFit::Storage));
    assert!(impossible.plan.is_none());
    assert!(impossible.tasks.iter().all(|t| t.selected.is_none()));
}

fn time(median: u64, p95: u64) -> Timing {
    Timing {
        median: Duration::from_micros(median),
        p95: Duration::from_micros(p95),
    }
}

#[test]
fn never_relax_a_relative_limit_on_removing_an_expensive_or_later_unavailable_choice() {
    let goal = request(1);
    let catalog = [
        stored("fast", 999, &[]),
        stored("small", 2, &[]),
        stored("both", 22, &[]),
    ];
    let mut offers = [
        cost("fast", 999, goal),
        cost("small", 2, goal),
        cost("both", 22, goal),
    ];
    offers[1].time = time(105, 111);
    offers[2].time = time(110, 110);
    let mut later = offers;
    later[0].available = false;
    let plan = |observations: &[Window<'_, '_>], limit: u64, pin: Option<&'static str>| {
        let mut t = task("high frequency", observations);
        t.policy.pin = pin;
        let choice = Planner {
            max_retained_bytes: limit,
            ..Default::default()
        }
        .plan(&Engine::default(), &[], &catalog, &[t])
        .unwrap();
        (choice.no_fit, choice.plan.map(|p| p.retained_bytes))
    };
    let normal = [
        Window {
            request: goal,
            candidates: &offers,
        },
        Window {
            request: goal,
            candidates: &later,
        },
    ];
    assert_eq!(plan(&normal, 22, None), (None, Some(22)));
    assert_eq!(plan(&normal, 2, None), (Some(NoFit::Storage), None));
    assert_eq!(
        plan(&normal, 999, Some("small")),
        (Some(NoFit::Uncovered), None)
    );
    assert_eq!(
        plan(&normal, 999, Some("fast")),
        (Some(NoFit::Uncovered), None)
    );
    let mut missing = later;
    missing[2].available = false;
    for last in [&missing[..], &later[..2], &[][..]] {
        let windows = [
            normal[0],
            Window {
                request: goal,
                candidates: last,
            },
        ];
        assert_eq!(plan(&windows, 999, None), (Some(NoFit::Uncovered), None));
    }
}

#[test]
fn eligibility_matches_individual_decisions_for_authority_quality_resources_and_link_cost() {
    use custom_compression::policy::Link;
    let output = |task, quality| Delivery::View {
        source: asset(),
        request: [task; 32],
        quality,
    };
    let goal = output(5, 80);
    let mut offers = [
        cost("a", 12, goal),
        cost("b", 22, output(5, 90)),
        cost("c", 33, output(5, 79)),
        cost("d", 1, output(6, 100)),
        cost("e", 42, goal),
        cost("f", 1, goal),
        cost("g", 1, goal),
        cost("h", 1, goal),
        cost("i", 1, goal),
        cost("j", 1, goal),
        cost("k", 1, goal),
        cost("l", 1, goal),
    ];
    let catalog = offers.map(|p| stored(p.id, p.retained_bytes, &[]));
    for path in &mut offers {
        path.peak_bytes = Some(30);
        path.backend_bytes = Some(40);
        path.time = time(1, 1);
        path.transfer_bytes = 10;
    }
    offers[0].time = time(100, 100);
    offers[1].time = time(100, 100);
    offers[1].transfer_bytes = 1;
    offers[5].peak_bytes = None;
    offers[6].backend_bytes = Some(41);
    offers[7].available = false;
    offers[8].transfer_bytes = 11;
    offers[9].round_trips = 10;
    offers[10].time = time(100, 112);
    offers[11].time = time(116, 116);
    let policy = Policy {
        objective: Objective::Transfer,
        max_peak_bytes: Some(30),
        max_backend_bytes: Some(40),
        max_retained_bytes: 40,
        max_transfer_bytes: 10,
        deadline: Some(Duration::from_micros(150)),
        link: Some(Link {
            bytes_per_second: 1_000_000,
            round_trip: Duration::from_micros(20),
        }),
        ..Default::default()
    };
    let direct = policy.choose(goal, &offers).unwrap();
    assert_eq!(direct.winner, Some("b"));
    let windows = [Window {
        request: goal,
        candidates: &offers,
    }];
    let t = Task {
        id: "view",
        windows: &windows,
        policy,
    };
    let choice = Planner::default()
        .plan(&Engine::default(), &[], &catalog, &[t])
        .unwrap();
    let first = &choice.tasks[0];
    assert_eq!(first.eligible, ["b", "a"]);
    assert_eq!(first.selected, Some("a"));
    assert_eq!(choice.independent.unwrap().representations, ["b"]);
    for p in direct.paths {
        assert_eq!(p.rejection.is_none(), first.eligible.contains(&p.id));
    }
}

#[test]
fn scope_overlap_fixed_objects_and_overflow_are_accounted_for_without_wrapping() {
    let large = object(7, 8, u64::MAX - 3);
    let other = object(8, 8, u64::MAX - 3);
    let one = [large, large];
    let shared = stored("a", 1, &one);
    let candidate = stored("b", 2, &one);
    let separate = [other];
    let left = request(0);
    let right = request(1);
    let x = [Window {
        request: left,
        candidates: &[cost("a", u64::MAX - 2, left)],
    }];
    let y = [Window {
        request: right,
        candidates: &[cost("b", u64::MAX - 1, right)],
    }];
    let tasks = [task("x", &x), task("y", &y)];
    let engine = Engine::default();
    let yes = Planner::default()
        .plan(&engine, &one, &[shared, candidate], &tasks)
        .unwrap();
    assert_eq!(yes.required_bytes, u128::from(large.identity.len));
    assert_eq!(yes.plan.unwrap().retained_bytes, u128::from(u64::MAX));
    let no = Planner::default()
        .plan(&engine, &one, &[shared, stored("b", 2, &separate)], &tasks)
        .unwrap();
    assert_eq!(no.no_fit, Some(NoFit::Storage));
    assert_eq!(no.all_bytes, 2 * u128::from(u64::MAX) - 3);
    assert_eq!(no.independent.unwrap().retained_bytes, no.all_bytes);
    assert!(no.single.is_none());
}

#[test]
fn reject_inconsistent_inventories_names_and_measurement_bindings_even_for_ineligible_paths() {
    use custom_compression::Error;
    let engine = Engine::default();
    let planner = Planner::default();
    let normal = stored("a", 10, &[]);
    let goal = request(0);
    let offer = cost("a", 10, goal);
    let win = Window {
        request: goal,
        candidates: &[offer],
    };
    let cases = [win];
    let named = task("one", &cases);
    let check = |options: &[Representation<'_>], tasks: &[Task<'_>]| {
        assert!(matches!(
            planner.plan(&engine, &[], options, tasks),
            Err(Error::Invalid(_))
        ));
    };
    check(&[normal], &[]);
    check(&[normal], &[named, named]);
    check(&[normal], &[task("", &cases)]);
    check(&[normal], &[task("bad", &[])]);
    check(&[stored("", 10, &[])], &[named]);
    check(&[normal, normal], &[named]);
    check(
        &[normal],
        &[task(
            "changed",
            &[
                win,
                Window {
                    request: request(1),
                    candidates: &[offer],
                },
            ],
        )],
    );
    check(
        &[normal, stored("b", 0, &[])],
        &[task(
            "twice",
            &[Window {
                request: goal,
                candidates: &[offer, offer],
            }],
        )],
    );
    check(&[stored("b", 10, &[])], &[named]);
    check(&[stored(&"a".repeat(256), 10, &[])], &[named]);
    let mut suppressed = offer;
    suppressed.available = false;
    for invalid in [
        stored("a", 10, &[object(3, 5, 1), object(3, 5, 2)]),
        stored("a", 11, &[]),
        stored("a", u64::MAX, &[object(2, 3, 11)]),
    ] {
        check(
            &[invalid],
            &[task(
                "hidden",
                &[Window {
                    request: goal,
                    candidates: &[suppressed],
                }],
            )],
        );
    }
    let conflicting = [object(3, 5, 10)];
    let invalid = planner.plan(
        &engine,
        &[object(3, 5, 7)],
        &[stored("a", 0, &conflicting)],
        &[named],
    );
    assert!(matches!(invalid, Err(Error::Invalid("object length"))));
    let empty = [Window {
        request: goal,
        candidates: &[],
    }];
    let result = planner
        .plan(&engine, &[], &[], &[task("empty", &empty)])
        .unwrap();
    assert_eq!(result.no_fit, Some(NoFit::Uncovered));
    assert_eq!(result.steps, 0);
}

#[test]
fn work_memory_and_cancellation_cannot_return_partial_or_approximate_answers() {
    use custom_compression::{Control, Error, Limits};
    let item = request(1);
    let reps = [stored("a", 8, &[]), stored("b", 3, &[])];
    let w = [Window {
        request: item,
        candidates: &[cost("b", 3, item), cost("a", 8, item)],
    }];
    let tasks = [task("choice", &w)];
    let base = Planner::default();
    let run = |p: Planner, e: &Engine| p.plan(e, &[], &reps, &tasks);
    let engine = Engine::default();
    let good = run(base, &engine).unwrap();
    assert_eq!(good.plan.as_ref().unwrap().retained_bytes, 3);
    assert_eq!(good.events, 6);
    assert!(good.steps > 3);
    let exact = Planner {
        max_steps: good.steps,
        max_events: good.events,
        ..base
    };
    assert_eq!(run(exact, &engine).unwrap(), good);
    assert!(matches!(
        run(
            Planner {
                max_events: good.events - 1,
                ..base
            },
            &engine
        ),
        Err(Error::Limit("set events"))
    ));
    assert!(matches!(
        run(
            Planner {
                max_steps: good.steps - 1,
                ..base
            },
            &engine
        ),
        Err(Error::Limit("set steps"))
    ));
    let tiny = Engine::new(Limits {
        max_working_bytes: 1,
        ..Default::default()
    });
    assert!(matches!(run(base, &tiny), Err(Error::Limit("set memory"))));
    let control = Control::default();
    let stopped = Engine::default().with_control(control.clone());
    control.cancel();
    assert!(matches!(run(base, &stopped), Err(Error::Cancelled)));
}

#[test]
fn highest_bit_and_empty_costs_respect_stable_ties_and_a_hard_width_limit() {
    use custom_compression::Error;
    let ids = (0..65)
        .map(|index| format!("item-{index:02}"))
        .collect::<Vec<_>>();
    let goal = request(0);
    let reps = ids.iter().map(|id| stored(id, 0, &[])).collect::<Vec<_>>();
    let offers = ids[..64]
        .iter()
        .map(|name| Candidate::new(name, goal, time(1, 1), 0, 0))
        .collect::<Vec<_>>();
    let w = [Window {
        request: goal,
        candidates: &offers,
    }];
    let z = [Window {
        request: goal,
        candidates: &offers[63..],
    }];
    let first = task("any", &w);
    let last = task("last", &z);
    let engine = Engine::default();
    let p = Planner {
        max_retained_bytes: 0,
        ..Default::default()
    };
    assert!(matches!(
        p.plan(&engine, &[], &reps, &[first]),
        Err(Error::Limit("set representations"))
    ));
    let win = p.plan(&engine, &[], &reps[..64], &[first]).unwrap();
    assert_eq!(win.plan.unwrap().representations, ["item-00"]);
    let win = p.plan(&engine, &[], &reps[..64], &[last, first]).unwrap();
    assert_eq!(win.plan.unwrap().representations, ["item-63"]);
    assert_eq!(win.tasks[0].eligible.len(), 64);
}
#[path = "sets/exhaustive.rs"]
mod exhaustive;
#[test]
fn separate_items_do_not_multiply_the_search_for_each_other() {
    // One shared descriptor needed by every option. Each item can use either
    // of its two encodings. A naive full combination needs 2^32 leaves.
    let names = (0..64).map(|i| format!("entry-{i:02}")).collect::<Vec<_>>();
    let universal = [object(0, 1, 19)];
    let catalog = names
        .iter()
        .map(|id| stored(id, 1, &universal))
        .collect::<Vec<_>>();
    let goal = request(0);
    let options = names
        .iter()
        .map(|id| cost(id, 20, goal))
        .collect::<Vec<_>>();
    let cases = options
        .chunks(2)
        .map(|candidates| {
            [Window {
                request: goal,
                candidates,
            }]
        })
        .collect::<Vec<_>>();
    let tasks = cases
        .iter()
        .enumerate()
        .map(|(i, w)| task(&names[i], w))
        .collect::<Vec<_>>();
    let bounded = Planner {
        max_retained_bytes: 51,
        max_steps: 20_000,
        ..Default::default()
    };
    let choice = bounded
        .plan(&Engine::default(), &[], &catalog, &tasks)
        .unwrap();
    let selected = choice.plan.unwrap();
    assert_eq!(selected.retained_bytes, 51);
    assert_eq!(
        selected.representations,
        names.iter().step_by(2).collect::<Vec<_>>()
    );
    assert!(choice.single.is_none());
    assert_eq!(choice.all_bytes, 83);
}
