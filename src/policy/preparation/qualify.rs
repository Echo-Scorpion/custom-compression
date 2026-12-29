//! Apply the same per-window comparisons as one measured request.
use super::{Assignment, Eligible, Task, Timing};
use crate::{
    Engine, Error, Result,
    planning::Memory,
    policy::{
        Delivery, WindowTotals,
        catalog::{check_id, sorted_unique},
    },
};

pub(super) fn validate(
    engine: &Engine,
    max_events: usize,
    tasks: &[Task<'_, '_>],
) -> Result<usize> {
    if tasks.is_empty() {
        return Err(Error::Invalid("empty task set"));
    }
    let mut events = 0usize;
    let mut count = |n: usize| -> Result<()> {
        events = events
            .checked_add(n)
            .filter(|&n| n <= max_events)
            .ok_or(Error::Limit("preparation events"))?;
        Ok(())
    };
    count(tasks.len())?;
    for task in tasks {
        engine.checkpoint()?;
        check_id(task.id)?;
        if task.requests == 0 {
            return Err(Error::Invalid("request count"));
        }
        if let Some(pin) = task.policy.pin {
            check_id(pin)?
        }
        count(task.methods.len())?;
        for method in task.methods {
            engine.checkpoint()?;
            check_id(method.id)?;
        }
        count(task.windows.len())?;
        let first = task.windows.first().ok_or(Error::Invalid("empty task"))?;
        first.request.validate()?;
        for window in task.windows {
            engine.checkpoint()?;
            if first.request != window.request {
                return Err(Error::Invalid("task identity"));
            }
            count(window.candidates.len())?;
            if window.candidates.len() > task.methods.len() {
                return Err(Error::Invalid("task candidates"));
            }
        }
    }
    Ok(events)
}

pub(super) fn assess<'a>(
    engine: &Engine,
    memory: &mut Memory,
    required: u64,
    tasks: &[Task<'_, 'a>],
) -> Result<Vec<Assignment<'a>>> {
    let ordered = sorted_unique(memory, tasks, |task| task.id, "duplicate task")?;
    let mut assignments = memory.vector(tasks.len())?;
    for task in ordered {
        engine.checkpoint()?;
        assignments.push(Assignment {
            task: task.id,
            requests: task.requests,
            eligible: task.qualify(engine, memory, required)?,
            selected: None,
        });
    }
    Ok(assignments)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Terms {
    delivery: Delivery,
    transfer: u64,
    extra: u64,
}

#[derive(Default)]
struct Observations {
    terms: Option<Terms>,
    seen: Option<usize>,
    totals: WindowTotals,
}

impl<'a> Task<'_, 'a> {
    fn qualify(
        &self,
        engine: &Engine,
        memory: &mut Memory,
        required: u64,
    ) -> Result<Vec<Eligible<'a>>> {
        let catalog = sorted_unique(memory, self.methods, |method| method.id, "duplicate method")?;
        let mut observations = memory.vector(catalog.len())?;
        observations.resize_with(catalog.len(), Observations::default);
        let mut paths = memory.vector(catalog.len())?;
        let mut offsets = memory.vector(catalog.len())?;
        for (run, window) in self.windows.iter().enumerate() {
            engine.checkpoint()?;
            paths.clear();
            offsets.clear();
            for candidate in window.candidates {
                engine.checkpoint()?;
                check_id(candidate.id)?;
                let index = catalog
                    .binary_search_by_key(&candidate.id, |method| method.id)
                    .map_err(|_| Error::Invalid("unknown method"))?;
                let record = &mut observations[index];
                if record.seen == Some(run) {
                    return Err(Error::Invalid("path id"));
                }
                record.seen = Some(run);
                let terms = Terms {
                    delivery: candidate.delivery,
                    transfer: candidate.transfer_bytes,
                    extra: candidate
                        .retained_bytes
                        .checked_sub(required)
                        .ok_or(Error::Invalid("method storage"))?,
                };
                if *record.terms.get_or_insert(terms) != terms {
                    return Err(Error::Invalid("method terms"));
                }
                paths.push(self.policy.examine(window.request, candidate)?);
                offsets.push(index);
            }
            self.policy.gates(&mut paths)?;
            for ((&index, result), candidate) in offsets.iter().zip(&paths).zip(window.candidates) {
                if result.rejection.is_none() {
                    observations[index].totals.add(candidate, result.time);
                }
            }
        }
        offsets.clear();
        for (i, item) in observations.iter().enumerate() {
            if item.totals.count == self.windows.len() {
                offsets.push(i)
            }
        }
        offsets.sort_unstable_by_key(|&i| (observations[i].totals.rank(self.policy.objective), i));
        let mut eligible = memory.vector(offsets.len())?;
        for i in offsets {
            engine.checkpoint()?;
            let method = catalog[i];
            let totals = &observations[i].totals;
            let terms = observations[i]
                .terms
                .ok_or(Error::Invalid("missing observation"))?;
            eligible.push(Eligible {
                id: method.id,
                transfer_bytes: terms.transfer,
                extra_bytes: terms.extra,
                preparation: method.preparation,
                worst: Timing {
                    median: totals.worst_median,
                    p95: totals.worst_p95,
                },
            });
        }
        Ok(eligible)
    }
}
