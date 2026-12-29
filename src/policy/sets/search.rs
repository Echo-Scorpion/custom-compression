//! Branch on a task with the fewest still possible choices. Each child
//! requires its chosen method and forbids earlier siblings for this task.
use super::{Planner, WIDTH, members, storage::Storage};
use crate::{Engine, Error, Result};
use std::cmp::Reverse;

struct Search<'a> {
    engine: &'a Engine,
    limits: &'a Planner,
    storage: &'a Storage,
    steps: u64,
    best: Option<(u128, u64)>,
}

pub(super) fn solve(
    engine: &Engine,
    limits: &Planner,
    mut masks: Vec<u64>,
    storage: &Storage,
) -> Result<(Option<u64>, u64)> {
    let mut search = Search {
        engine,
        limits,
        storage,
        steps: 0,
        best: None,
    };
    masks.sort_unstable();
    masks.dedup();
    search.charge(masks.len() as u64)?;
    search.charge(storage.terms() as u64)?;
    let groups = components(engine, &masks, storage)?;
    let component = |mask: u64| groups[mask.trailing_zeros() as usize];
    masks.sort_unstable_by_key(|&mask| (component(mask), mask));
    // Each component has disjoint choices and variable costs. Minimize them
    // in turn. A shared constant is billed on the first selection only.
    let mut selected = 0;
    for tasks in masks.chunk_by(|a, b| component(*a) == component(*b)) {
        search.best = None;
        search.visit(tasks, selected, 0)?;
        let Some((_, winner)) = search.best else {
            return Ok((None, search.steps));
        };
        selected = winner;
    }
    Ok((Some(selected), search.steps))
}

fn components(engine: &Engine, masks: &[u64], storage: &Storage) -> Result<[u64; WIDTH]> {
    let mut groups = std::array::from_fn(|i| 1u64 << i);
    let live = masks.iter().fold(0, |a, m| a | m);
    // Alternatives compete when they can serve a common task or share
    // a variable charge. Storage used by every possible choice is fixed.
    let variable = storage
        .owner_sets()
        .map(|owners| owners & live)
        .filter(|&owners| owners != live);
    for (n, edge) in masks.iter().copied().chain(variable).enumerate() {
        if n.is_multiple_of(256) {
            engine.checkpoint()?;
        }
        if edge.count_ones() < 2 || groups[edge.trailing_zeros() as usize] & edge == edge {
            continue;
        }
        let joined = members(edge).fold(0, |bits, i| bits | groups[i]);
        for i in members(joined) {
            groups[i] = joined;
        }
    }
    Ok(groups)
}

// Lower IDs use lower bits. At equal cardinality prefer the set that has
// the first differing ID, irrespective of catalog or observation order.
fn order(bytes: u128, set: u64) -> (u128, u32, Reverse<u64>) {
    (bytes, set.count_ones(), Reverse(set.reverse_bits()))
}

impl Search<'_> {
    fn charge(&mut self, n: u64) -> Result<()> {
        self.steps = self
            .steps
            .checked_add(n)
            .filter(|&s| s <= self.limits.max_steps)
            .ok_or(Error::Limit("set steps"))?;
        Ok(())
    }
    fn visit(&mut self, tasks: &[u64], selected: u64, mut forbidden: u64) -> Result<()> {
        self.engine.checkpoint()?;
        self.charge(1 + self.storage.terms() as u64)?;
        let bytes = self.storage.total(selected);
        if bytes > u128::from(self.limits.max_retained_bytes)
            || self
                .best
                .is_some_and(|(price, mask)| order(bytes, selected) >= order(price, mask))
        {
            // Descendants can only add bytes and strictly increase count.
            return Ok(());
        }
        let mut next: Option<u64> = None;
        for (i, &mask) in tasks.iter().enumerate() {
            self.charge(1)?;
            if i.is_multiple_of(256) {
                self.engine.checkpoint()?;
            }
            if mask & selected != 0 {
                continue;
            }
            let possible = mask & !forbidden;
            if possible == 0 {
                return Ok(());
            }
            if next.is_none_or(|prior| possible.count_ones() < prior.count_ones()) {
                next = Some(possible);
            }
        }
        let Some(options) = next else {
            self.best = Some((bytes, selected));
            return Ok(());
        };
        for i in members(options) {
            let bit = 1u64 << i;
            self.visit(tasks, selected | bit, forbidden)?;
            forbidden |= bit;
        }
        Ok(())
    }
}
