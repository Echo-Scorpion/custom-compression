//! Enumerate every subset with separate scoped object accounting and policy calls.
use super::*;
use std::collections::BTreeMap;

const NAMES: [&str; 7] = ["a", "bb", "c", "d", "e", "eff", "f"];

fn bill(required: &[Object], catalog: &[Representation<'_>], ids: &[&str]) -> u128 {
    let mut objects = BTreeMap::new();
    let mut add = |object: &Object| {
        objects.insert(
            (object.scope, object.identity.digest),
            u128::from(object.identity.len),
        );
    };
    required.iter().for_each(&mut add);
    let mut cost = 0;
    for rep in catalog.iter().filter(|r| ids.contains(&r.id)) {
        rep.objects.iter().for_each(&mut add);
        cost += u128::from(rep.unique_bytes);
    }
    cost + objects.values().sum::<u128>()
}

fn check(
    required: &[Object],
    catalog: &[Representation<'_>],
    tasks: &[Task<'_>],
    got: &Choice<'_>,
) {
    let names = &NAMES[..catalog.len()];
    let allowed = tasks
        .iter()
        .map(|t| {
            names
                .iter()
                .copied()
                .filter(|&id| {
                    t.windows.iter().all(|w| {
                        t.policy
                            .choose(w.request, w.candidates)
                            .unwrap()
                            .paths
                            .iter()
                            .any(|p| p.id == id && p.rejection.is_none())
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let independent = tasks
        .iter()
        .map(|t| t.policy.calibrate_windows(t.windows).unwrap().winner)
        .collect::<Option<Vec<_>>>();
    let mut feasible = Vec::new();
    for bits in 0..1usize << catalog.len() {
        let set = names
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(i, id)| (bits & 1 << i != 0).then_some(id))
            .collect::<Vec<_>>();
        if allowed
            .iter()
            .all(|options| options.iter().any(|id| set.contains(id)))
        {
            feasible.push((bill(required, catalog, &set), set.len(), set));
        }
    }
    feasible.sort();
    let best = feasible
        .first()
        .filter(|(bytes, _, _)| *bytes <= got.max_retained_bytes.into());
    assert_eq!(got.required_bytes, bill(required, catalog, &[]));
    assert_eq!(got.all_bytes, bill(required, catalog, names));
    let as_plan = |(retained_bytes, _, representations): &(u128, usize, Vec<&'static str>)| Plan {
        retained_bytes: *retained_bytes,
        representations: representations.clone(),
    };
    assert_eq!(got.plan, best.map(as_plan));
    assert_eq!(
        got.single,
        feasible.iter().find(|(_, len, _)| *len == 1).map(as_plan)
    );
    assert_eq!(
        got.independent,
        independent.map(|mut ids| {
            ids.sort_unstable();
            ids.dedup();
            Plan {
                retained_bytes: bill(required, catalog, &ids),
                representations: ids,
            }
        })
    );
    assert_eq!(
        got.no_fit,
        if feasible.is_empty() {
            Some(NoFit::Uncovered)
        } else if best.is_none() {
            Some(NoFit::Storage)
        } else {
            None
        }
    );
    for (i, t) in tasks.iter().enumerate() {
        let result = &got.tasks[i];
        assert_eq!(result.task, t.id);
        let mut received = result.eligible.clone();
        received.sort_unstable();
        assert_eq!(received, allowed[i]);
        // Rank the eligible paths independently across both equal-weight observations.
        let mut order = allowed[i].clone();
        order.sort_unstable_by_key(|id| {
            let offer = |i: usize| {
                *t.windows[i]
                    .candidates
                    .iter()
                    .find(|p| p.id == *id)
                    .unwrap()
            };
            let [a, b] = [offer(0), offer(1)];
            let retained = a.retained_bytes + b.retained_bytes;
            let sent = a.transfer_bytes + b.transfer_bytes;
            let pair = if t.policy.objective == Objective::Transfer {
                (sent, retained)
            } else {
                (retained, sent)
            };
            (
                pair,
                a.time.p95.max(b.time.p95),
                a.time.median.max(b.time.median),
                *id,
            )
        });
        assert_eq!(result.eligible, order);
        assert_eq!(
            result.selected,
            best.and_then(|(_, _, ids)| order.into_iter().find(|id| ids.contains(id)))
        );
    }
}

#[test]
fn bounded_sets_match_exhaustive_search_and_external_accounting() {
    let mut seed = 1234u32;
    let mut pick = |n: usize| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) as usize % n
    };
    let mut counts = [0; 4];
    let engine = Engine::default();
    for case in 0..2048 {
        let n = 1 + case % 7;
        let t = 1 + pick(6);
        let pool = (0..12u8)
            .map(|i| object((i % 2).into(), i / 2, u64::from(i / 2) * 7))
            .collect::<Vec<_>>();
        let required = &pool[..pick(7)];
        let lists = (0..n)
            .map(|_| (0..pick(8)).map(|_| pool[pick(12)]).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        let mut catalog = lists
            .iter()
            .enumerate()
            .map(|(i, list)| stored(NAMES[i], pick(24) as u64, list))
            .collect::<Vec<_>>();
        let offers = (0..t)
            .map(|k| {
                std::array::from_fn::<_, 2, _>(|_| {
                    let mut v = Vec::new();
                    for rep in &catalog {
                        if pick(12) == 0 {
                            continue;
                        }
                        let bytes = bill(&[], &catalog, &[rep.id]) as u64;
                        let mut p = cost(rep.id, bytes, request(k as u64));
                        p.available = pick(8) != 0;
                        p.transfer_bytes = pick(5) as u64;
                        p.time = time(100 + pick(14) as u64, 140 + pick(17) as u64);
                        v.push(p);
                    }
                    if pick(2) == 0 {
                        v.reverse()
                    }
                    v
                })
            })
            .collect::<Vec<_>>();
        let observations = offers
            .iter()
            .enumerate()
            .map(|(k, pair)| {
                pair.each_ref().map(|items| Window {
                    request: request(k as u64),
                    candidates: items,
                })
            })
            .collect::<Vec<_>>();
        let mut tasks = observations
            .iter()
            .enumerate()
            .map(|(k, w)| {
                let mut t = task(NAMES[k], w);
                if pick(2) == 0 {
                    t.policy.objective = Objective::Transfer;
                }
                t
            })
            .collect::<Vec<_>>();
        let planner = Planner {
            max_retained_bytes: pick(340) as u64,
            ..Default::default()
        };
        let got = planner.plan(&engine, required, &catalog, &tasks).unwrap();
        check(required, &catalog, &tasks, &got);
        let bucket = match got.no_fit {
            Some(NoFit::Uncovered) => 0,
            Some(NoFit::Storage) => 1,
            None if got.plan.as_ref().unwrap().representations.len() > 1 => 2,
            None => 3,
        };
        counts[bucket] += 1;
        catalog.reverse();
        tasks.reverse();
        assert_eq!(
            planner.plan(&engine, required, &catalog, &tasks).unwrap(),
            got
        );
    }
    assert!(counts.iter().all(|&v| v > 100), "{counts:?}");
}
