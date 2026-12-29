//! Multiple-choice exact search. Costs are additive across independent tasks.
use super::{Assignment, Cost, Planner, Resources};
use crate::{Engine, Error, Result, planning::Memory};

/// One prefix, ordered by its cost, then its stable predecessor and
/// method ranks. Keep one link per prefix to recover complete decisions.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Node {
    cost: Cost,
    parent: usize,
    method: usize,
}

struct Work<'a> {
    engine: &'a Engine,
    planner: &'a Planner,
    steps: &'a mut u64,
}
impl Work<'_> {
    fn step(&mut self) -> Result<()> {
        self.engine.checkpoint()?;
        if *self.steps >= self.planner.max_steps {
            return Err(Error::Limit("preparation steps"));
        }
        *self.steps += 1;
        Ok(())
    }
    fn extend(
        &mut self,
        memory: &mut Memory,
        previous: &[Node],
        task: &Assignment<'_>,
        available: Resources,
    ) -> Result<Vec<Node>> {
        let count = previous
            .len()
            .checked_mul(task.eligible.len())
            .filter(|&n| n as u64 <= self.planner.max_steps - *self.steps)
            .ok_or(Error::Limit("preparation steps"))?;
        let mut next = memory.vector(count)?;
        for (parent, source) in previous.iter().enumerate() {
            for (method, choice) in task.eligible.iter().enumerate() {
                self.step()?;
                let cost = source.cost.add(choice, task.requests)?;
                if cost.resources().fits(available) {
                    next.push(Node {
                        cost,
                        parent,
                        method,
                    });
                }
            }
        }
        self.prune(memory, &mut next)?;
        Ok(next)
    }

    // Sorting by transfer, storage, setup and stable ties puts every
    // possible dominator earlier. Only retained bytes and setup remain
    // to be checked. Never discard a cheaper but slower-to-prepare prefix.
    fn prune(&mut self, memory: &mut Memory, nodes: &mut Vec<Node>) -> Result<()> {
        if nodes.len() < 2 {
            return Ok(());
        }
        self.engine.checkpoint()?;
        nodes.sort_unstable();
        self.engine.checkpoint()?;
        let mut tree = memory.vector(nodes.len())?;
        tree.extend(nodes.iter().map(|item| Bucket {
            retained: item.cost.retained_bytes,
            minimum: u128::MAX,
        }));
        tree.sort_unstable_by_key(|bucket| bucket.retained);
        tree.dedup_by_key(|bucket| bucket.retained);
        let mut kept = 0;
        for pos in 0..nodes.len() {
            let item = nodes[pos];
            if Bucket::record(&mut tree, item.cost, self)? {
                nodes[kept] = item;
                kept += 1;
            }
        }
        nodes.truncate(kept);
        Ok(())
    }
}

/// A prefix-minimum Fenwick tree, indexed by distinct retained byte counts.
/// The sentinel exceeds every feasible duration (including Duration::MAX).
struct Bucket {
    retained: u128,
    minimum: u128,
}

impl Bucket {
    fn record(buckets: &mut [Self], cost: Cost, work: &mut Work<'_>) -> Result<bool> {
        let i = buckets.partition_point(|b| b.retained < cost.retained_bytes);
        let mut end = i + 1;
        // The queried prefix includes equal retention. An earlier node
        // with no more setup can replace this one in every continuation.
        while end > 0 {
            work.step()?;
            if buckets[end - 1].minimum <= cost.preparation_nanos {
                return Ok(false);
            }
            end &= end - 1;
        }
        let mut at = i;
        while at < buckets.len() {
            work.step()?;
            buckets[at].minimum = buckets[at].minimum.min(cost.preparation_nanos);
            at |= at + 1;
        }
        Ok(true)
    }
}

// Independent work and storage minima can be attained by different methods.
// Use them as lower bounds only. The winner is a real method, chosen by
// the global objective. Its task has a strictly positive request count.
struct Minimum {
    winner: usize,
    floor: Resources,
}

impl Work<'_> {
    fn minimum(&mut self, task: &Assignment<'_>) -> Result<Minimum> {
        let mut winner = 0;
        let mut floor = Resources {
            retained_bytes: u128::MAX,
            preparation_nanos: u128::MAX,
        };
        for (index, offer) in task.eligible.iter().enumerate() {
            self.step()?;
            floor.retained_bytes = floor.retained_bytes.min(offer.extra_bytes.into());
            floor.preparation_nanos = floor.preparation_nanos.min(offer.preparation.as_nanos());
            // An exact tie keeps the earlier independent rank.
            if offer.price() < task.eligible[winner].price() {
                winner = index;
            }
        }
        Ok(Minimum { winner, floor })
    }
}

pub(super) struct Outcome {
    pub(super) plan: Option<Cost>,
    pub(super) lower_bounds: Resources,
}

pub(super) fn solve(
    engine: &Engine,
    memory: &mut Memory,
    planner: &Planner,
    base: Cost,
    tasks: &mut [Assignment<'_>],
    steps: &mut u64,
) -> Result<Outcome> {
    let mut work = Work {
        engine,
        planner,
        steps,
    };
    let mut prices = memory.vector(tasks.len())?;
    let mut lower_bounds = base.resources();
    let mut cheapest = base;
    for task in tasks.iter() {
        let item = work.minimum(task)?;
        lower_bounds = lower_bounds.add(item.floor)?;
        cheapest = cheapest.add(&task.eligible[item.winner], task.requests)?;
        prices.push(item);
    }
    let limits = Resources {
        retained_bytes: planner.max_retained_bytes.into(),
        preparation_nanos: planner.max_preparation.as_nanos(),
    };
    if !lower_bounds.fits(limits) {
        return Ok(Outcome {
            plan: None,
            lower_bounds,
        });
    }
    // The sum of the independent lexicographic minima is a lower bound
    // on every complete plan. If it fits, this is its own proof of optimality.
    if cheapest.resources().fits(limits) {
        for (task, item) in tasks.iter_mut().zip(prices) {
            engine.checkpoint()?;
            task.selected = Some(task.eligible[item.winner].id);
        }
        return Ok(Outcome {
            plan: Some(cheapest),
            lower_bounds,
        });
    }
    // Reserve the minimum storage and preparation needed by the suffix.
    // The base is already present in the seed and in the lower bounds.
    let available = Resources {
        retained_bytes: limits.retained_bytes - lower_bounds.retained_bytes + base.retained_bytes,
        preparation_nanos: limits.preparation_nanos - lower_bounds.preparation_nanos,
    };
    let plan = search(&mut work, memory, tasks, prices, base, available)?;
    Ok(Outcome { plan, lower_bounds })
}

fn search(
    work: &mut Work<'_>,
    memory: &mut Memory,
    tasks: &mut [Assignment<'_>],
    prices: Vec<Minimum>,
    base: Cost,
    mut available: Resources,
) -> Result<Option<Cost>> {
    let mut layers: Vec<Vec<Node>> = memory.vector(tasks.len())?;
    let seed = [Node {
        cost: base,
        parent: 0,
        method: 0,
    }];
    for (task, price) in tasks.iter().zip(prices) {
        work.engine.checkpoint()?;
        available = available.add(price.floor)?;
        let previous = layers.last().map_or(seed.as_slice(), Vec::as_slice);
        let next = work.extend(memory, previous, task, available)?;
        if next.is_empty() {
            return Ok(None);
        }
        layers.push(next);
    }
    let cost = layers.last().unwrap()[0].cost;
    let mut index = 0;
    for (task, layer) in tasks.iter_mut().zip(layers).rev() {
        work.engine.checkpoint()?;
        let node = layer[index];
        task.selected = Some(task.eligible[node.method].id);
        index = node.parent;
    }
    Ok(Some(cost))
}
