//! Offline choice among prepared representations. The host supplies independently
//! checked measurements and inventory. Keep them and the results private to
//! the trusted host. A recommendation grants no access.
use super::{
    Evaluation, Policy, Window, WindowTotals,
    catalog::{check_id, sorted_unique},
};
use crate::{Engine, Error, Identity, Result, library::Scope, planning::Memory};

mod search;
mod storage;

const WIDTH: usize = u64::BITS as usize;
const EVENTS: &str = "set events";
const TABLES: &str = "set memory";

/// One immutable stored object that the host explicitly permits sharing in
/// this scope. Use the identity of the stored bytes, including framing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Object {
    pub scope: Scope,
    pub identity: Identity,
}

/// List every dependency once or more. Repeated (scope, digest) pairs must
/// have the same length. Private charges never merge with another representation.
#[derive(Debug, Clone, Copy)]
pub struct Representation<'a> {
    pub id: &'a str,
    pub unique_bytes: u64,
    pub objects: &'a [Object],
}

/// Independent observations of a single request. Use the same representation
/// ID for the same stored choice in every window in which it is available.
#[derive(Debug, Clone, Copy)]
pub struct Task<'a> {
    pub id: &'a str,
    pub policy: Policy<'a>,
    pub windows: &'a [Window<'a, 'a>],
}

#[derive(Debug, Clone, Copy)]
pub struct Planner {
    /// Total including mandatory objects. Applied after the per-task gates.
    pub max_retained_bytes: u64,
    /// Declarations before deduplication. See [Planner::plan].
    pub max_events: usize,
    /// Search nodes, examined task masks and storage terms.
    pub max_steps: u64,
}
impl Default for Planner {
    fn default() -> Self {
        Self {
            max_retained_bytes: u64::MAX,
            max_events: 262_144,
            max_steps: 4_194_304,
        }
    }
}

/// Totals for the baselines may exceed the storage limit or even u64.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan<'a> {
    pub representations: Vec<&'a str>,
    pub retained_bytes: u128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoFit {
    /// One or more tasks lack an eligible method common to every window.
    Uncovered,
    /// All tasks have a path, but their union cannot fit.
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment<'a> {
    pub task: &'a str,
    /// Eligible in every window, ordered as in [Policy::calibrate].
    pub eligible: Vec<&'a str>,
    /// First eligible ID present in the winning plan. None on any no-fit.
    pub selected: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice<'a> {
    pub plan: Option<Plan<'a>>,
    pub no_fit: Option<NoFit>,
    pub tasks: Vec<Assignment<'a>>,
    /// Cheapest single representation qualifying everywhere, ignoring the set cap.
    pub single: Option<Plan<'a>>,
    /// Union of the independent per-task winners, ignoring the set cap.
    pub independent: Option<Plan<'a>>,
    pub required_bytes: u128,
    /// All listed representations, even if disqualified.
    pub all_bytes: u128,
    pub max_retained_bytes: u64,
    pub events: usize,
    pub steps: u64,
}

struct Size {
    events: usize,
    objects: usize,
}
impl Planner {
    fn size(
        &self,
        engine: &Engine,
        required: &[Object],
        catalog: &[Representation<'_>],
        tasks: &[Task<'_>],
    ) -> Result<Size> {
        if tasks.is_empty() {
            return Err(Error::Invalid("empty task set"));
        }
        if catalog.len() > WIDTH {
            return Err(Error::Limit("set representations"));
        }
        let mut events = 0usize;
        let mut count = |n: usize| -> Result<()> {
            events = events
                .checked_add(n)
                .filter(|&total| total <= self.max_events)
                .ok_or(Error::Limit(EVENTS))?;
            Ok(())
        };
        count(required.len())?;
        count(catalog.len())?;
        let mut objects = required.len();
        for r in catalog {
            check_id(r.id)?;
            count(r.objects.len())?;
            objects += r.objects.len();
        }
        count(tasks.len())?;
        for task in tasks {
            engine.checkpoint()?;
            check_id(task.id)?;
            if let Some(id) = task.policy.pin {
                check_id(id)?
            }
            count(task.windows.len())?;
            let first = task.windows.first().ok_or(Error::Invalid("empty task"))?;
            first.request.validate()?;
            for win in task.windows {
                engine.checkpoint()?;
                if win.request != first.request {
                    return Err(Error::Invalid("task identity"));
                }
                count(win.candidates.len())?;
                if win.candidates.len() > catalog.len() {
                    return Err(Error::Invalid("set candidates"));
                }
            }
        }
        Ok(Size { events, objects })
    }

    /// Minimize the union of stored bytes, then the number of representations,
    /// then their lexicographically sorted IDs. At most 64 declared choices.
    /// Account one event per representation, object occurrence, task, window
    /// and offer. Nonempty IDs are limited to 255 bytes. Scratch and output
    /// vector capacities share the engine's working limit. Exhaustion returns
    /// an error even if the search has already found a feasible set.
    pub fn plan<'a>(
        &self,
        engine: &Engine,
        required: &[Object],
        representations: &[Representation<'a>],
        tasks: &[Task<'a>],
    ) -> Result<Choice<'a>> {
        engine.checkpoint()?;
        let size = self.size(engine, required, representations, tasks)?;
        let mut memory = Memory::new(engine, TABLES);
        let catalog = sorted_unique(
            &mut memory,
            representations,
            |r| r.id,
            "duplicate representation",
        )?;
        let storage = storage::Storage::new(engine, &mut memory, &catalog, required, size.objects)?;
        let Coverage {
            masks,
            mut assignments,
            independent,
            common,
        } = Coverage::measure(engine, &mut memory, &catalog, &storage, tasks)?;
        let uncovered = masks.contains(&0);
        let (selected, steps) = if uncovered {
            (None, 0)
        } else {
            search::solve(engine, self, masks, &storage)?
        };
        let single = members(common)
            .min_by_key(|&i| storage.single(i))
            .map(|i| 1 << i);
        let mut plan = |mask: u64| -> Result<Plan<'a>> {
            let mut ids = memory.vector(mask.count_ones() as usize)?;
            ids.extend(members(mask).map(|i| catalog[i].id));
            Ok(Plan {
                representations: ids,
                retained_bytes: storage.total(mask),
            })
        };
        let winner = selected.map(&mut plan).transpose()?;
        let single = single.map(&mut plan).transpose()?;
        let independent = (!uncovered).then(|| plan(independent)).transpose()?;
        if let Some(winner) = &winner {
            for task in &mut assignments {
                engine.checkpoint()?;
                task.selected = task
                    .eligible
                    .iter()
                    .copied()
                    .find(|name| winner.representations.binary_search(name).is_ok());
            }
        }
        let no_fit = if uncovered {
            Some(NoFit::Uncovered)
        } else if winner.is_none() {
            Some(NoFit::Storage)
        } else {
            None
        };
        let all_bytes = storage.total(u64::MAX);
        engine.checkpoint()?;
        Ok(Choice {
            plan: winner,
            no_fit,
            tasks: assignments,
            single,
            independent,
            required_bytes: storage.required,
            all_bytes,
            max_retained_bytes: self.max_retained_bytes,
            events: size.events,
            steps,
        })
    }
}

struct Coverage<'a> {
    masks: Vec<u64>,
    assignments: Vec<Assignment<'a>>,
    independent: u64,
    common: u64,
}

impl<'a> Coverage<'a> {
    fn measure(
        engine: &Engine,
        memory: &mut Memory,
        catalog: &[Representation<'a>],
        storage: &storage::Storage,
        tasks: &[Task<'a>],
    ) -> Result<Self> {
        let ordered = sorted_unique(memory, tasks, |t| t.id, "duplicate task")?;
        let mut assignments = memory.vector(tasks.len())?;
        let mut masks = memory.vector(tasks.len())?;
        let mut scratch = memory.vector(catalog.len())?;
        let mut independent = 0;
        let mut common = u64::MAX;
        for task in ordered {
            let (mask, eligible) = task.qualify(engine, catalog, storage, &mut scratch, memory)?;
            if let Some(&first) = eligible.first() {
                independent |= 1 << index(catalog, first)?;
            }
            common &= mask;
            masks.push(mask);
            assignments.push(Assignment {
                task: task.id,
                eligible,
                selected: None,
            });
        }
        Ok(Self {
            masks,
            assignments,
            independent,
            common,
        })
    }
}

fn index(catalog: &[Representation<'_>], name: &str) -> Result<usize> {
    check_id(name)?;
    catalog
        .binary_search_by(|r| r.id.cmp(name))
        .map_err(|_| Error::Invalid("unknown representation"))
}

fn members(mut mask: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let i = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        Some(i)
    })
}

impl<'a> Task<'a> {
    fn qualify(
        &self,
        engine: &Engine,
        catalog: &[Representation<'a>],
        storage: &storage::Storage,
        paths: &mut Vec<Evaluation<'a>>,
        memory: &mut Memory,
    ) -> Result<(u64, Vec<&'a str>)> {
        let mut totals: [WindowTotals; WIDTH] = std::array::from_fn(|_| WindowTotals::default());
        let mut offsets = [0usize; WIDTH];
        for window in self.windows {
            engine.checkpoint()?;
            paths.clear();
            let mut seen = 0u64;
            for (j, p) in window.candidates.iter().enumerate() {
                let i = index(catalog, p.id)?;
                if seen & (1 << i) != 0 {
                    return Err(Error::Invalid("path id"));
                }
                seen |= 1 << i;
                if u128::from(p.retained_bytes) != storage.full[i] {
                    return Err(Error::Invalid("representation cost"));
                }
                offsets[j] = i;
                paths.push(self.policy.examine(window.request, p)?);
            }
            self.policy.gates(paths)?;
            for ((i, e), p) in offsets.iter().zip(paths.iter()).zip(window.candidates) {
                if e.rejection.is_none() {
                    totals[*i].add(p, e.time);
                }
            }
        }
        let mut mask = 0u64;
        for (i, total) in totals[..catalog.len()].iter().enumerate() {
            if total.count == self.windows.len() {
                mask |= 1 << i;
            }
        }
        let n = mask.count_ones() as usize;
        for (slot, i) in offsets.iter_mut().zip(members(mask)) {
            *slot = i;
        }
        let ranked = &mut offsets[..n];
        ranked.sort_unstable_by_key(|&i| (totals[i].rank(self.policy.objective), i));
        let mut eligible = memory.vector(n)?;
        eligible.extend(ranked.iter().map(|&i| catalog[i].id));
        Ok((mask, eligible))
    }
}
