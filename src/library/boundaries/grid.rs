//! Sweep sorted read endpoints to make each candidate edge constant cost.
use super::{BoundaryPlanner, Bounds, Engine, Error, Memory, Result, WeightedRange};

enum Event {
    Begin(u64),
    End(u64),
    Required,
    Extra,
}

pub(super) struct Point {
    pub offset: u64,
    pub first: usize,
    started_before: u128,
    ended_through: u128,
}

impl Point {
    pub fn hits_since(&self, left: &Point) -> u128 {
        // All reads ending at or before the left edge started before the right.
        self.started_before - left.ended_through
    }
}

fn spans(length: u64, required: &[u64]) -> impl Iterator<Item = (u64, u64)> + '_ {
    required
        .iter()
        .copied()
        .chain((length != 0 && required.last() != Some(&length)).then_some(length))
        .scan(0, |prev, end| Some((std::mem::replace(prev, end), end)))
}

pub(super) fn build(
    planner: &BoundaryPlanner,
    engine: &Engine,
    bounds: &Bounds,
    memory: &mut Memory,
    length: u64,
    required: &[u64],
    reads: &[WeightedRange],
) -> Result<Vec<Point>> {
    let mut minimum = 0;
    for (left, right) in spans(length, required) {
        engine.checkpoint()?;
        minimum += (right - left).div_ceil(bounds.block);
        if minimum > bounds.chunks as u64 {
            return Err(Error::Limit("boundary chunks"));
        }
    }
    let count = (minimum as usize)
        .checked_add(1)
        .and_then(|n| n.checked_add(2 * reads.len()))
        .filter(|&n| n <= planner.max_events)
        .ok_or(Error::Limit("boundary events"))?;
    let mut events = memory.vector(count)?;
    events.push((0, Event::Required));
    for (mut left, right) in spans(length, required) {
        while right - left > bounds.block {
            engine.checkpoint()?;
            left += bounds.block;
            events.push((left, Event::Extra));
        }
        events.push((right, Event::Required));
    }
    for r in reads {
        engine.checkpoint()?;
        events.push((r.range.start, Event::Begin(r.weight)));
        events.push((r.range.end, Event::End(r.weight)));
    }
    engine.checkpoint()?;
    events.sort_unstable_by_key(|p| p.0);
    engine.checkpoint()?;
    let capacity = point_budget(&events, planner, bounds, engine)?;
    let mut points: Vec<Point> = memory.vector(capacity)?;
    let mut first = 0;
    let mut unobserved_end = 0;
    for mark in markers(&events, bounds) {
        for k in mark.fill {
            engine.checkpoint()?;
            let offset = mark.origin + k * bounds.guard;
            // Neither a start nor an end is possible inside a gap.
            add_point(
                &mut points,
                &mut first,
                offset,
                offset.saturating_sub(bounds.guard),
                mark.started_before,
                mark.started_before,
            );
        }
        engine.checkpoint()?;
        if mark.unobserved {
            unobserved_end = mark.offset;
        }
        // A longer edge must start at or after the last unobserved
        // byte's exclusive end. The two legal start ranges are suffixes.
        let earliest = mark
            .offset
            .saturating_sub(bounds.block)
            .max(unobserved_end.min(mark.offset.saturating_sub(bounds.guard)));
        add_point(
            &mut points,
            &mut first,
            mark.offset,
            earliest,
            mark.started_before,
            mark.ended_through,
        );
        if mark.required {
            first = points.len() - 1;
        }
    }

    if bounds.guard < bounds.block {
        check_chunk_limit(&points, bounds.chunks, engine)?;
    }
    Ok(points)
}

fn point_budget(
    events: &[(u64, Event)],
    planner: &BoundaryPlanner,
    bounds: &Bounds,
    engine: &Engine,
) -> Result<usize> {
    let mut capacity = events.len();
    if bounds.guard < bounds.block {
        // Count the extra stops in constant work per distinct endpoint.
        // A huge file with a one-byte guard must fail before materialization.
        for mark in markers(events, bounds) {
            engine.checkpoint()?;
            let more = mark.fill.end - mark.fill.start;
            if more > (planner.max_events - capacity) as u64 {
                return Err(Error::Limit("boundary events"));
            }
            capacity += more as usize;
        }
    }
    Ok(capacity)
}

fn check_chunk_limit(points: &[Point], mut remaining: usize, engine: &Engine) -> Result<()> {
    // The earliest legal predecessor is nondecreasing. Following it
    // backwards therefore realizes the minimum possible number of chunks.
    let mut at = points.len() - 1;
    while at != 0 {
        engine.checkpoint()?;
        if remaining == 0 || points[at].first >= at {
            return Err(Error::Limit("boundary chunks"));
        }
        remaining -= 1;
        at = points[at].first;
    }
    Ok(())
}

fn add_point(
    points: &mut Vec<Point>,
    first: &mut usize,
    offset: u64,
    earliest: u64,
    started_before: u128,
    ended_through: u128,
) {
    while *first < points.len() && points[*first].offset < earliest {
        *first += 1;
    }
    points.push(Point {
        offset,
        first: *first,
        started_before,
        ended_through,
    });
}

struct Marker {
    offset: u64,
    required: bool,
    started_before: u128,
    ended_through: u128,
    unobserved: bool,
    origin: u64,
    fill: std::ops::Range<u64>,
}

// Summarize all events at an offset before moving to the next span.
// Filler indices identify only NEW grid positions, excluding both ends.
fn markers<'a>(
    events: &'a [(u64, Event)],
    bounds: &'a Bounds,
) -> impl Iterator<Item = Marker> + 'a {
    let (mut started, mut ended) = (0u128, 0u128);
    let (mut origin, mut prev) = (0, 0);
    events.chunk_by(|a, b| a.0 == b.0).map(move |group| {
        let offset = group[0].0;
        let unobserved = started == ended;
        let fill = if bounds.guard < bounds.block && unobserved && offset > prev {
            (prev - origin) / bounds.guard + 1..(offset - origin).div_ceil(bounds.guard)
        } else {
            0..0
        };
        let started_before = started;
        let mut required = false;
        for (_, event) in group {
            match event {
                Event::Required => required = true,
                Event::Begin(weight) => started += u128::from(*weight),
                Event::End(weight) => ended += u128::from(*weight),
                Event::Extra => {}
            }
        }
        let marker = Marker {
            offset,
            required,
            started_before,
            ended_through: ended,
            unobserved,
            origin,
            fill,
        };
        if required {
            origin = offset;
        }
        prev = offset;
        marker
    })
}
