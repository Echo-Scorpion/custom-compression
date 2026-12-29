use custom_compression::{
    Engine, Error, Identity,
    policy::{Candidate, Delivery, Policy, Timing, Window, preparation::*},
};
use std::time::Duration;

const BASE: u64 = 500;

fn request() -> Delivery {
    Delivery::Original(Identity::of(b"an exact approved body"))
}

fn measured(id: &str, wire: u64, extra: u64) -> Candidate<'_> {
    let time = Timing {
        median: Duration::from_millis(100),
        p95: Duration::from_millis(115),
    };
    Candidate::new(id, request(), time, wire, BASE + extra)
}

fn offers() -> [Method<'static>; 2] {
    [
        Method {
            id: "live",
            preparation: Duration::ZERO,
        },
        Method {
            id: "prepared",
            preparation: Duration::from_millis(7),
        },
    ]
}

fn task<'input, 'a>(
    id: &'a str,
    requests: u64,
    methods: &'input [Method<'a>],
    windows: &'input [Window<'input, 'input>],
) -> Task<'input, 'a> {
    Task {
        id,
        requests,
        policy: Policy::default(),
        methods,
        windows,
    }
}

fn window<'a>(candidates: &'a [Candidate<'a>]) -> Window<'a, 'a> {
    Window {
        request: request(),
        candidates,
    }
}

#[test]
fn spend_preparation_once_where_it_avoids_the_most_transfer() {
    let methods = offers();
    let a = [measured("live", 1000, 0), measured("prepared", 100, 140)];
    let b = [measured("live", 140, 0), measured("prepared", 90, 130)];
    let a_windows = [window(&a)];
    let b_windows = [window(&b)];
    let tasks = [
        task("rare", 1, &methods, &a_windows),
        task("frequent", 20, &methods, &b_windows),
    ];
    let planner = Planner {
        max_retained_bytes: BASE + 140,
        max_preparation: Duration::from_millis(7),
        ..Planner::default()
    };
    let result = planner.plan(&Engine::default(), BASE, &tasks).unwrap();
    assert_eq!(result.no_fit, None);
    assert_eq!(
        result.independent,
        Some(Cost {
            transfer_bytes: 1900,
            retained_bytes: 770,
            preparation_nanos: 14_000_000
        })
    );
    assert_eq!(
        result.plan,
        Some(Cost {
            transfer_bytes: 2800,
            retained_bytes: 630,
            preparation_nanos: 7_000_000
        })
    );
    assert_eq!(result.tasks[0].task, "frequent");
    assert_eq!(result.tasks[0].selected, Some("prepared"));
    assert_eq!(result.tasks[1].selected, Some("live"));
    assert_eq!(result.tasks[1].eligible[0].id, "prepared");
    assert_eq!(result.required_bytes, BASE);
}

fn millis(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn a_late_miss_or_tight_global_budget_never_resets_the_time_reference() {
    let methods = offers();
    let engine = Engine::default();
    let mut fast = measured("prepared", 1, 300);
    fast.time = Timing {
        median: millis(50),
        p95: millis(80),
    };
    let live = measured("live", 120, 0);
    let both = [live, fast];
    let only_live = [live];
    let windows = [window(&both), window(&only_live)];
    let planner = Planner {
        max_preparation: Duration::ZERO,
        ..Planner::default()
    };
    let chosen = planner
        .plan(&engine, BASE, &[task("urgent", 1, &methods, &windows[..1])])
        .unwrap();
    assert_eq!(chosen.no_fit, Some(NoFit::Budget));
    assert_eq!(chosen.plan, None);
    assert_eq!(chosen.independent.unwrap().transfer_bytes, 1);
    assert_eq!(chosen.tasks[0].eligible.len(), 1);
    assert_eq!(chosen.tasks[0].selected, None);
    let tasks = [
        task("urgent", 1, &methods, &windows),
        task("other", 1, &methods, &windows[1..]),
    ];
    let missing = planner.plan(&engine, BASE, &tasks).unwrap();
    assert_eq!(missing.no_fit, Some(NoFit::Uncovered));
    assert!(missing.tasks.iter().all(|task| task.selected.is_none()));
    assert_eq!(missing.tasks[0].eligible.len(), 1);
    assert!(missing.tasks[1].eligible.is_empty());
    assert_eq!(missing.independent, None);
    assert_eq!(missing.steps, 0);

    let mut blocked = tasks[0];
    blocked.policy.pin = Some("live");
    assert_eq!(
        planner.plan(&engine, BASE, &[blocked]).unwrap().no_fit,
        Some(NoFit::Uncovered)
    );

    // The measured live-only cohort has its own reference.
    let single = planner.plan(&engine, BASE, &tasks[1..]).unwrap();
    assert_eq!(single.plan.unwrap().transfer_bytes, 120);
}

#[test]
fn every_window_checks_both_limits_even_when_the_other_percentile_is_fast() {
    let methods = offers();
    let control = measured("live", 100, 0);
    let prepared = measured("prepared", 2, 1);
    let first = [control, prepared];
    for (median, tail, winner) in [
        (110_000, 126_500, "prepared"),
        (110_001, 115_000, "live"),
        (100_000, 126_501, "live"),
    ] {
        let mut second = [prepared, control];
        second[0].time = Timing {
            median: Duration::from_micros(median),
            p95: Duration::from_micros(tail),
        };
        let windows = [window(&first), window(&second)];
        let choice = Planner::default()
            .plan(
                &Engine::default(),
                BASE,
                &[task("order", 2, &methods, &windows)],
            )
            .unwrap();
        assert_eq!(choice.tasks[0].selected, Some(winner));
        assert_eq!(choice.tasks[0].eligible[0].id, winner);
        if winner == "prepared" {
            assert_eq!(choice.tasks[0].eligible[0].worst, second[0].time);
        }
    }
}

#[test]
fn per_delivery_filters_match_calibration_for_views_grants_limits_and_link_estimates() {
    use custom_compression::policy::{Link, Objective};
    let view = |key, quality| Delivery::View {
        source: Identity::of(b"approved revision"),
        request: [key; 32],
        quality,
    };
    let mut live = measured("live", 100, 0);
    live.delivery = view(1, 7);
    live.peak_bytes = Some(70);
    live.backend_bytes = Some(80);
    let methods = offers();
    let mut prepared = live;
    prepared.id = "prepared";
    prepared.transfer_bytes = 50;
    prepared.retained_bytes += 1;
    let engine = Engine::default();
    let solve = |candidate, policy| {
        let paths = [live, candidate];
        let windows = [Window {
            request: view(1, 6),
            candidates: &paths,
        }];
        let mut t = task("authorized", 4, &methods, &windows);
        t.policy = policy;
        let picked = Planner::default().plan(&engine, BASE, &[t]).unwrap();
        let reference = t.policy.calibrate_windows(&windows).unwrap();
        assert_eq!(
            picked.tasks[0].eligible.first().map(|e| e.id),
            reference.winner
        );
        picked
    };
    let policy = Policy {
        max_peak_bytes: Some(70),
        max_backend_bytes: Some(80),
        deadline: Some(millis(120)),
        ..Policy::default()
    };
    for bad in [
        Candidate {
            available: false,
            ..prepared
        },
        Candidate {
            delivery: request(),
            ..prepared
        },
        Candidate {
            delivery: view(2, 8),
            ..prepared
        },
        Candidate {
            delivery: view(1, 5),
            ..prepared
        },
        Candidate {
            peak_bytes: None,
            ..prepared
        },
        Candidate {
            backend_bytes: Some(81),
            ..prepared
        },
        Candidate {
            time: Timing {
                median: millis(100),
                p95: millis(121),
            },
            ..prepared
        },
    ] {
        assert_eq!(solve(bad, policy).tasks[0].selected, Some("live"));
    }
    for p in [
        Policy {
            max_retained_bytes: BASE,
            ..policy
        },
        Policy {
            pin: Some("live"),
            ..policy
        },
        Policy {
            link: Some(Link {
                bytes_per_second: 10_000,
                round_trip: millis(1),
            }),
            deadline: Some(millis(127)),
            ..policy
        },
    ] {
        let bad = Candidate {
            round_trips: 32,
            ..prepared
        };
        assert_eq!(solve(bad, p).tasks[0].selected, Some("live"));
    }
    let only = solve(
        prepared,
        Policy {
            max_transfer_bytes: 50,
            ..policy
        },
    );
    assert_eq!(only.tasks[0].eligible.len(), 1);
    assert_eq!(only.tasks[0].selected, Some("prepared"));
    let baseline = solve(
        prepared,
        Policy {
            objective: Objective::Retained,
            ..policy
        },
    );
    assert_eq!(baseline.plan.unwrap().transfer_bytes, 200);
    assert_eq!(baseline.independent.unwrap().transfer_bytes, 400);
}

#[test]
fn exact_costs_include_storage_and_preparation_per_task_even_with_matching_names() {
    let methods = offers();
    let available = [measured("prepared", 1, 11)];
    let windows = [window(&available)];
    let tasks = [
        task("b", 18, &methods, &windows),
        task("a", 10, &methods, &windows),
    ];
    let engine = Engine::default();
    for (max_retained_bytes, ms, fits) in [
        (BASE + 22, 14, true),
        (BASE + 21, 14, false),
        (BASE + 22, 13, false),
        (BASE - 1, 14, false),
    ] {
        let planner = Planner {
            max_retained_bytes,
            max_preparation: millis(ms),
            ..Default::default()
        };
        let choice = planner.plan(&engine, BASE, &tasks).unwrap();
        assert_eq!(choice.no_fit, (!fits).then_some(NoFit::Budget));
        let independent = Cost {
            transfer_bytes: 28,
            retained_bytes: u128::from(BASE + 22),
            preparation_nanos: 14_000_000,
        };
        assert_eq!(choice.independent, Some(independent));
        assert_eq!(choice.plan, fits.then_some(independent));
    }
}
#[test]
fn conflicting_or_ambiguous_input_fails_even_if_that_method_would_be_denied() {
    let methods = offers();
    let engine = Engine::default();
    let planner = Planner::default();
    let prepared = measured("prepared", 42, 22);
    let first = [prepared];
    let windows = [window(&first)];
    let t = task("one", 1, &methods, &windows);
    let invalid = |tasks: &[Task<'_, '_>]| {
        assert!(matches!(
            planner.plan(&engine, BASE, tasks),
            Err(Error::Invalid(_))
        ))
    };
    invalid(&[]);
    invalid(&[t, t]);
    invalid(&[Task { requests: 0, ..t }]);
    invalid(&[Task { id: "", ..t }]);
    invalid(&[Task { windows: &[], ..t }]);
    invalid(&[Task {
        id: &"a".repeat(256),
        ..t
    }]);
    invalid(&[Task {
        methods: &[methods[0], methods[0]],
        ..t
    }]);
    invalid(&[Task {
        methods: &[Method {
            id: "",
            ..methods[1]
        }],
        ..t
    }]);
    invalid(&[Task {
        methods: &[methods[0]],
        ..t
    }]);
    invalid(&[Task {
        windows: &[window(&[prepared, prepared])],
        ..t
    }]);
    let other = Delivery::Original(Identity::of(b"another output"));
    invalid(&[Task {
        windows: &[
            windows[0],
            Window {
                request: other,
                candidates: &first,
            },
        ],
        ..t
    }]);
    for bad in [
        Candidate {
            delivery: other,
            ..prepared
        },
        Candidate {
            transfer_bytes: 0,
            ..prepared
        },
        Candidate {
            retained_bytes: BASE,
            ..prepared
        },
        Candidate {
            retained_bytes: BASE - 1,
            ..prepared
        },
        Candidate {
            time: Timing {
                median: millis(10),
                p95: millis(8),
            },
            ..prepared
        },
    ] {
        let alternate = [Candidate {
            available: false,
            ..bad
        }];
        invalid(&[Task {
            windows: &[windows[0], window(&alternate)],
            ..t
        }]);
    }
    let none = planner
        .plan(
            &engine,
            BASE,
            &[Task {
                methods: &[],
                windows: &[window(&[])],
                ..t
            }],
        )
        .unwrap();
    assert_eq!(none.no_fit, Some(NoFit::Uncovered));
}

#[test]
fn widened_costs_check_even_the_sum_of_frequency_products() {
    let engine = Engine::default();
    let methods = [Method {
        id: "any",
        preparation: Duration::MAX,
    }];
    let variants = [Candidate {
        retained_bytes: u64::MAX,
        ..measured("any", u64::MAX, 0)
    }];
    let windows = [window(&variants)];
    let huge = task("one", u64::MAX, &methods, &windows);
    let planner = Planner::default();
    let choice = planner.plan(&engine, BASE, &[huge]).unwrap();
    assert_eq!(
        choice.plan.unwrap(),
        Cost {
            transfer_bytes: u128::from(u64::MAX).pow(2),
            retained_bytes: u128::from(u64::MAX),
            preparation_nanos: Duration::MAX.as_nanos(),
        }
    );
    let mut second = Task { id: "two", ..huge };
    assert!(matches!(
        planner.plan(&engine, BASE, &[huge, second]),
        Err(Error::Limit("preparation total"))
    ));
    second.requests = 1;
    let choice = planner.plan(&engine, BASE, &[huge, second]).unwrap();
    assert_eq!(choice.no_fit, Some(NoFit::Budget));
    let total = choice.independent.unwrap();
    assert_eq!(
        total.retained_bytes,
        2 * u128::from(u64::MAX) - u128::from(BASE)
    );
    assert_eq!(total.preparation_nanos, 2 * Duration::MAX.as_nanos());
}

#[test]
fn exhaustion_and_cancellation_are_errors_even_after_finding_feasible_prefixes() {
    use custom_compression::{Control, Limits};
    let methods = offers();
    let a = [measured("live", 120, 0), measured("prepared", 60, 5)];
    let windows = [window(&a)];
    let tasks = [
        task("a", 1, &methods, &windows),
        task("b", 3, &methods, &windows),
    ];
    let engine = Engine::default();
    let planner = Planner {
        max_retained_bytes: BASE + 5,
        ..Default::default()
    };
    let choice = planner.plan(&engine, BASE, &tasks).unwrap();
    assert_eq!(choice.events, 12);
    assert!(choice.steps >= 6);
    let exact = Planner {
        max_events: 12,
        max_steps: choice.steps,
        ..planner
    };
    assert_eq!(choice, exact.plan(&engine, BASE, &tasks).unwrap());
    let small = Planner {
        max_events: 11,
        ..exact
    };
    assert!(matches!(
        small.plan(&engine, BASE, &tasks),
        Err(Error::Limit("preparation events"))
    ));
    let short = Planner {
        max_steps: choice.steps - 1,
        ..exact
    };
    assert!(matches!(
        short.plan(&engine, BASE, &tasks),
        Err(Error::Limit("preparation steps"))
    ));
    let tiny = Engine::new(Limits {
        max_working_bytes: 32,
        ..Default::default()
    });
    assert!(matches!(
        planner.plan(&tiny, BASE, &tasks),
        Err(Error::Limit("preparation memory"))
    ));
    let control = Control::default();
    control.cancel();
    assert!(matches!(
        planner.plan(&engine.with_control(control), BASE, &tasks),
        Err(Error::Cancelled)
    ));
}

#[path = "preparation/exact.rs"]
mod exact;

#[test]
fn individual_budget_minima_may_come_from_incompatible_methods() {
    let engine = Engine::default();
    let methods = [
        Method {
            id: "small",
            preparation: millis(15),
        },
        Method {
            id: "fast",
            preparation: millis(4),
        },
    ];
    let pair = [measured("small", 22, 1), measured("fast", 18, 12)];
    let windows = [window(&pair)];
    let tasks = [
        task("one", 9, &methods, &windows),
        task("two", 1, &methods, &windows),
    ];
    use BudgetFailure::*;
    for (spare, ms, expected) in [
        (1, 30, Some(Storage)),
        (24, 7, Some(Preparation)),
        (1, 7, Some(Both)),
        (2, 8, Some(Combination)),
        (13, 19, None),
    ] {
        let planner = Planner {
            max_retained_bytes: BASE + spare,
            max_preparation: millis(ms),
            ..Default::default()
        };
        let choice = planner.plan(&engine, BASE, &tasks).unwrap();
        assert_eq!(
            choice.lower_bounds,
            Some(Resources {
                retained_bytes: 502,
                preparation_nanos: 8_000_000
            })
        );
        assert_eq!(choice.budget_failure(), expected);
        assert_eq!(choice.no_fit, expected.map(|_| NoFit::Budget));
        if expected.is_none() {
            assert_eq!(
                choice.plan.unwrap(),
                Cost {
                    transfer_bytes: 184,
                    retained_bytes: 513,
                    preparation_nanos: 19_000_000
                }
            );
        }
    }
    let absent = [window(&[])];
    let missing = Planner::default()
        .plan(&engine, BASE, &[task("missing", 8, &methods, &absent)])
        .unwrap();
    assert_eq!(missing.lower_bounds, None);
    assert_eq!(missing.budget_failure(), None);
    assert_eq!(missing.no_fit, Some(NoFit::Uncovered));
}
