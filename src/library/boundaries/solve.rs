//! Find the cheapest path from offset zero to the final mandatory end.
use super::{BoundaryPlanner, COST_LIMIT, Engine, Error, Memory, Result, grid::Point};

#[derive(Clone, Copy)]
struct State {
    score: u128,
    chunks: usize,
    prior: usize,
}
const MISSING: State = State {
    score: u128::MAX,
    chunks: usize::MAX,
    prior: usize::MAX,
};
const ORIGIN: State = State {
    score: 0,
    chunks: 0,
    prior: 0,
};

impl State {
    fn extend(
        self,
        prior: usize,
        start: &Point,
        end: &Point,
        planner: &BoundaryPlanner,
    ) -> Option<State> {
        if self.chunks == usize::MAX {
            return None;
        }
        let bytes = u128::from(end.offset - start.offset) + u128::from(planner.read_charge);
        let edge = bytes.checked_mul(end.hits_since(start))?;
        let score = self
            .score
            .checked_add(edge)?
            .checked_add(planner.chunk_charge.into())?;
        Some(State {
            score,
            chunks: self.chunks + 1,
            prior,
        })
    }
    fn key(self) -> (u128, usize, usize) {
        (self.score, self.chunks, self.prior)
    }
}

struct Search<'a> {
    planner: &'a BoundaryPlanner,
    engine: &'a Engine,
    points: &'a [Point],
    transitions: u64,
}

impl Search<'_> {
    // First solve the unbounded problem in one row. If necessary, keep
    // separate rows by exact chunk count to preserve cheaper feasible
    // prefixes which the unbounded optimum would discard.
    fn pass(&mut self, memory: &mut Memory, layers: Option<usize>) -> Result<(Vec<State>, usize)> {
        let n = self.points.len();
        let rows = layers.map_or(1, |limit| limit + 1);
        let cells = n.checked_mul(rows).ok_or(Error::Limit("boundary memory"))?;
        let mut best = memory.vector(cells)?;
        best.push(ORIGIN);
        let mut winner = n - 1;
        if layers.is_some() {
            best.resize(n, MISSING)
        }
        for row in usize::from(layers.is_some())..rows {
            let prior = row.saturating_sub(1) * n;
            if row > 0 {
                best.resize(row * n + row, MISSING);
            }
            for (j, end) in self.points.iter().enumerate().skip(row.max(1)) {
                let mut next = MISSING;
                for i in end.first.max(row.saturating_sub(1))..j {
                    self.engine.checkpoint()?;
                    if self.transitions >= self.planner.max_transitions {
                        return Err(Error::Limit("boundary transitions"));
                    }
                    self.transitions += 1;
                    let at = prior + i;
                    if let Some(candidate) = best[at].extend(at, &self.points[i], end, self.planner)
                        && candidate.key() < next.key()
                    {
                        next = candidate;
                    }
                }
                best.push(next);
            }
            let last = best.len() - 1;
            if best[last].key() < best[winner].key() {
                winner = last
            }
        }
        if best[winner].chunks == usize::MAX {
            return Err(Error::Limit(COST_LIMIT));
        }
        Ok((best, winner))
    }
}

pub(super) fn search(
    planner: &BoundaryPlanner,
    engine: &Engine,
    points: &[Point],
    cap: usize,
    memory: &mut Memory,
) -> Result<(Vec<u64>, u64, u128)> {
    let mut search = Search {
        planner,
        engine,
        points,
        transitions: 0,
    };
    let (mut best, mut at) = search.pass(memory, None)?;
    if best[at].chunks > cap {
        drop(best);
        (best, at) = search.pass(memory, Some(cap))?;
    }
    let answer = best[at];
    let mut ends = memory.vector(answer.chunks)?;
    while at > 0 {
        engine.checkpoint()?;
        ends.push(points[at % points.len()].offset);
        at = best[at].prior;
    }
    ends.reverse();
    Ok((ends, search.transitions, answer.score))
}
