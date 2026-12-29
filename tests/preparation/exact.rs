//! Cross-check the exact plan by enumerating all method tuples. This
//! oracle uses no prefix ordering, pruning or work counters.
use super::*;

fn oracle(
    tasks: &[Task<'_, '_>],
    limits: Planner,
) -> (Option<Cost>, Resources, Option<BudgetFailure>) {
    let combinations = tasks.iter().map(|t| t.methods.len()).product::<usize>();
    let mut best: Option<Cost> = None;
    let mut lower = Resources {
        retained_bytes: u128::MAX,
        preparation_nanos: u128::MAX,
    };
    let mut storage_fits = false;
    let mut setup_fits = false;
    for mut tuple in 0..combinations {
        let mut wire = 0;
        let mut bytes = BASE;
        let mut setup = Duration::ZERO;
        for t in tasks {
            let i = tuple % t.methods.len();
            tuple /= t.methods.len();
            let row = t.windows[0].candidates[i];
            wire += u128::from(t.requests) * u128::from(row.transfer_bytes);
            bytes += row.retained_bytes - BASE;
            setup += t.methods[i].preparation;
        }
        lower.retained_bytes = lower.retained_bytes.min(u128::from(bytes));
        lower.preparation_nanos = lower.preparation_nanos.min(setup.as_nanos());
        storage_fits |= bytes <= limits.max_retained_bytes;
        setup_fits |= setup <= limits.max_preparation;
        if bytes <= limits.max_retained_bytes && setup <= limits.max_preparation {
            let value = Cost {
                transfer_bytes: wire,
                retained_bytes: bytes.into(),
                preparation_nanos: setup.as_nanos(),
            };
            if best.is_none_or(|prev| value < prev) {
                best = Some(value);
            }
        }
    }
    let failure = match (best, storage_fits, setup_fits) {
        (Some(_), _, _) => None,
        (_, true, true) => Some(BudgetFailure::Combination),
        (_, true, false) => Some(BudgetFailure::Preparation),
        (_, false, true) => Some(BudgetFailure::Storage),
        (_, false, false) => Some(BudgetFailure::Both),
    };
    (best, lower, failure)
}

#[test]
fn compare_every_assignment_on_irregular_small_catalogs_with_two_shared_budgets() {
    const TASKS: [&str; 6] = ["view", "item", "page", "part", "photo", "detail"];
    const METHODS: [&str; 4] = ["c", "b", "a", "d"];
    let engine = Engine::default();
    let mut state = 0x5bea_f714_77df_2a58u64;
    let mut draw = |range: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (state >> 27) % range
    };
    let mut possible = 0;
    let mut impossible = 0;
    let mut against_independent = 0;
    for case in 0..512 {
        let mut methods = Vec::new();
        let mut observations = Vec::new();
        let mut counts = Vec::new();
        let size = 1 + draw(6) as usize;
        for _ in 0..size {
            let n = 1 + draw(4) as usize;
            counts.push(1 + draw(14));
            methods.push(
                METHODS[..n]
                    .iter()
                    .map(|id| Method {
                        id,
                        preparation: millis(draw(16)),
                    })
                    .collect::<Vec<_>>(),
            );
            observations.push(
                METHODS[..n]
                    .iter()
                    .map(|id| measured(id, draw(32), draw(32)))
                    .collect::<Vec<_>>(),
            );
        }
        let windows = observations
            .iter()
            .map(|values| [window(values)])
            .collect::<Vec<_>>();
        let mut tasks = (0..size)
            .map(|i| task(TASKS[i], counts[i], &methods[i], &windows[i]))
            .collect::<Vec<_>>();
        let planner = Planner {
            max_retained_bytes: BASE + draw(size as u64 * 28 + 1),
            max_preparation: millis(draw(size as u64 * 16 + 1)),
            ..Default::default()
        };
        let (exact, lower, failure) = oracle(&tasks, planner);
        let choice = planner.plan(&engine, BASE, &tasks).unwrap();
        assert_eq!(choice.plan, exact, "case {case}");
        assert_eq!(choice.lower_bounds, Some(lower), "floor {case}");
        assert_eq!(choice.budget_failure(), failure, "failure {case}");
        tasks.reverse();
        assert_eq!(planner.plan(&engine, BASE, &tasks).unwrap(), choice);
        if let Some(expected) = exact {
            possible += 1;
            against_independent += usize::from(choice.plan != choice.independent);
            let mut wire = 0_u64;
            let mut stored = BASE;
            let mut ms = Duration::ZERO;
            for item in &choice.tasks {
                let t = tasks.iter().find(|t| t.id == item.task).unwrap();
                let picked = t
                    .methods
                    .iter()
                    .position(|m| Some(m.id) == item.selected)
                    .unwrap();
                let observation = t.windows[0].candidates[picked];
                wire += t.requests * observation.transfer_bytes;
                stored += observation.retained_bytes - BASE;
                ms += t.methods[picked].preparation;
            }
            assert_eq!(u128::from(wire), expected.transfer_bytes);
            assert_eq!(u128::from(stored), expected.retained_bytes);
            assert_eq!(ms.as_nanos(), expected.preparation_nanos);
        } else {
            impossible += 1;
            assert_eq!(choice.no_fit, Some(NoFit::Budget));
            assert!(choice.tasks.iter().all(|item| item.selected.is_none()));
        }
    }
    assert!(possible > 80 && impossible > 80 && against_independent > 10);
}

#[test]
fn ties_use_smaller_setup_then_a_stable_assignment_even_if_orders_change() {
    let methods = [
        Method {
            id: "z",
            preparation: millis(2),
        },
        Method {
            id: "a",
            preparation: millis(3),
        },
        Method {
            id: "y",
            preparation: millis(2),
        },
    ];
    let reversed = [methods[2], methods[1], methods[0]];
    let obs = [
        measured("z", 5, 2),
        measured("y", 5, 2),
        measured("a", 5, 2),
    ];
    let rev = [obs[2], obs[0], obs[1]];
    let windows = [window(&obs), window(&rev)];
    let reverse = [window(&rev), window(&obs)];
    let engine = Engine::default();
    let planner = Planner::default();
    let a = planner
        .plan(&engine, BASE, &[task("x", 3, &methods, &windows)])
        .unwrap();
    let b = planner
        .plan(&engine, BASE, &[task("x", 3, &reversed, &reverse)])
        .unwrap();
    assert_eq!(a, b);
    assert_eq!(a.tasks[0].eligible[0].id, "a");
    assert_eq!(a.tasks[0].selected, Some("y"));
    assert_eq!(a.plan.unwrap().preparation_nanos, 2_000_000);
}

#[test]
fn thousands_of_undominated_methods_fit_a_small_work_budget() {
    // No pair dominates. Transfer shrinks as storage grows.
    let names = (0..4096)
        .map(|n| format!("body-{n:04}"))
        .collect::<Vec<_>>();
    let methods = names
        .iter()
        .map(|id| Method {
            id,
            preparation: Duration::ZERO,
        })
        .collect::<Vec<_>>();
    let observations = names
        .iter()
        .enumerate()
        .map(|(i, id)| measured(id, 4096 - i as u64, i as u64))
        .collect::<Vec<_>>();
    let windows = [window(&observations)];
    let planner = Planner {
        max_steps: 150_000,
        max_retained_bytes: BASE + 4094,
        ..Default::default()
    };
    let choice = planner
        .plan(
            &Engine::default(),
            BASE,
            &[task("large", 2, &methods, &windows)],
        )
        .unwrap();
    assert_eq!(choice.tasks[0].selected, Some("body-4094"));
    assert_eq!(choice.tasks[0].eligible.len(), 4096);
    assert_eq!(choice.plan.unwrap().transfer_bytes, 4);
}

// The locally cheapest methods fit together. A search over all partial
// assignments would generate thousands of states for the same proof.
#[test]
fn fitting_minima_and_mandatory_setup_can_be_proved_in_one_pass() {
    use custom_compression::policy::Objective;
    let engine = Engine::default();
    let labels = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];
    let mut methods = offers();
    methods[0].preparation = millis(2);
    let variants = labels
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let weight = 1u64 << i;
            [
                measured("live", weight + 1, 0),
                measured("prepared", 1, weight),
            ]
        })
        .collect::<Vec<_>>();
    let windows = variants.iter().map(|v| [window(v)]).collect::<Vec<_>>();
    let tasks = labels
        .iter()
        .zip(&windows)
        .map(|(&id, w)| {
            let mut t = task(id, 1, &methods, w);
            t.policy.objective = Objective::Retained;
            t
        })
        .collect::<Vec<_>>();
    let planner = Planner {
        max_steps: 24,
        ..Default::default()
    };
    let fit = planner.plan(&engine, BASE, &tasks).unwrap();
    assert_eq!(fit.plan.unwrap().transfer_bytes, 12);
    assert_eq!(fit.independent.unwrap().transfer_bytes, 4107);
    assert!(fit.tasks.iter().all(|t| t.selected == Some("prepared")));
    let capped = Planner {
        max_preparation: millis(23),
        ..planner
    };
    let missing = capped.plan(&engine, BASE, &tasks).unwrap();
    assert_eq!(missing.no_fit, Some(NoFit::Budget));
    assert!(missing.tasks.iter().all(|t| t.selected.is_none()));
}

#[test]
fn reserve_later_storage_and_setup_before_growing_earlier_frontiers() {
    let methods = offers();
    let first = [measured("prepared", 1, 1), measured("live", 22, 0)];
    let later = [measured("prepared", 9, 1000)];
    let flexible = [window(&first)];
    let mandatory = [window(&later)];
    let tasks = ["a", "b", "c", "d", "e", "f", "g", "h"].map(|id| task(id, 2, &methods, &flexible));
    let all = tasks
        .into_iter()
        .chain([task("z", 1, &methods, &mandatory)])
        .collect::<Vec<_>>();
    let engine = Engine::default();
    for (bytes, max_preparation) in [(BASE + 1000, Duration::MAX), (u64::MAX, millis(7))] {
        // One method visit and one extension per eligible entry.
        let planner = Planner {
            max_steps: 34,
            max_retained_bytes: bytes,
            max_preparation,
            ..Default::default()
        };
        let chosen = planner.plan(&engine, BASE, &all).unwrap();
        assert_eq!(chosen.plan.unwrap().transfer_bytes, 361);
        assert!(chosen.tasks[..8].iter().all(|t| t.selected == Some("live")));
        assert_eq!(chosen.tasks[8].selected, Some("prepared"));
    }
}
