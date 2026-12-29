//! Compare already measured paths for one task. Selection never runs a codec.
mod catalog;
pub mod preparation;
pub mod sets;
use crate::{Error, Identity, Result};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Original(Identity),
    Range {
        source: Identity,
        offset: u64,
        len: u64,
    },
    /// The host binds request to a particular task and scale. Higher quality is better on that scale.
    View {
        source: Identity,
        request: crate::Digest,
        quality: u32,
    },
}
impl Delivery {
    fn validate(self) -> Result<()> {
        if let Self::Range {
            source,
            offset,
            len,
        } = self
            && offset.checked_add(len).is_none_or(|end| end > source.len)
        {
            return Err(Error::Invalid("delivery range"));
        }
        Ok(())
    }
    fn rejection(self, offered: Self) -> Option<Rejection> {
        match (self, offered) {
            (
                Self::View {
                    source: a,
                    request: x,
                    quality: minimum,
                },
                Self::View {
                    source: b,
                    request: y,
                    quality,
                },
            ) if a == b && x == y => (quality < minimum).then_some(Rejection::Quality),
            _ => (self != offered).then_some(Rejection::Delivery),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub median: Duration,
    pub p95: Duration,
}

fn duration(nanos: u128) -> Result<Duration> {
    let seconds = (nanos / 1_000_000_000)
        .try_into()
        .map_err(|_| Error::Limit("duration"))?;
    Ok(Duration::new(seconds, (nanos % 1_000_000_000) as u32))
}

impl Timing {
    /// Sort raw durations in place. Take ranks ceil(n/2) and ceil(19n/20), starting at one.
    pub fn from_samples(samples: &mut [Duration]) -> Result<Self> {
        let n = samples.len();
        if n == 0 {
            return Err(Error::Invalid("empty timings"));
        }
        samples.sort_unstable();
        Ok(Self {
            median: samples[n.div_ceil(2) - 1],
            p95: samples[n - 1 - n / 20],
        })
    }
    fn allowed(self, bps: u32) -> Result<Self> {
        let allow = |t: Duration| duration(t.as_nanos() * (10_000 + u128::from(bps)) / 10_000);
        Ok(Self {
            median: allow(self.median)?,
            p95: allow(self.p95)?,
        })
    }
}

/// Optional serialized transfer estimate, added to both measured local percentiles.
/// Omit when supplying observed end-to-end timings or when work overlaps.
#[derive(Debug, Copy, Clone)]
pub struct Link {
    pub bytes_per_second: u64,
    pub round_trip: Duration,
}
impl Link {
    fn estimate(self, path: &Candidate<'_>) -> Result<Timing> {
        if self.bytes_per_second == 0 {
            return Err(Error::Invalid("zero throughput"));
        }
        let wire = (u128::from(path.transfer_bytes) * 1_000_000_000)
            .div_ceil(self.bytes_per_second.into());
        let waits = self.round_trip.as_nanos() * u128::from(path.round_trips);
        let total = |time: Duration| duration(time.as_nanos() + waits + wire);
        Ok(Timing {
            median: total(path.time.median)?,
            p95: total(path.time.p95)?,
        })
    }
}

/// Measure equivalent work with equal cache and preparation assumptions.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub id: &'a str,
    pub delivery: Delivery,
    pub time: Timing,
    /// Include headers, dependencies and any requests needed for this operation.
    pub transfer_bytes: u64,
    /// Include the retained original, indexes, dependencies and derivatives attributable to this choice.
    pub retained_bytes: u64,
    pub available: bool,
    pub peak_bytes: Option<u64>,
    pub backend_bytes: Option<u64>,
    pub round_trips: u32,
}
impl<'a> Candidate<'a> {
    pub fn new(
        id: &'a str,
        delivery: Delivery,
        time: Timing,
        transfer_bytes: u64,
        retained_bytes: u64,
    ) -> Self {
        Self {
            id,
            delivery,
            time,
            transfer_bytes,
            retained_bytes,
            available: true,
            round_trips: 1,
            peak_bytes: None,
            backend_bytes: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    Delivery,
    Quality,
    Unavailable,
    Peak,
    Backend,
    Retained,
    Transfer,
    Deadline,
    Median,
    Tail,
    NotPinned,
}

#[derive(Debug, Clone, Copy)]
pub struct Evaluation<'a> {
    pub id: &'a str,
    pub time: Timing,
    pub rejection: Option<Rejection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoFit {
    NoEligiblePath,
    Percentiles,
    PinMissing,
    PinRejected,
}
#[derive(Debug)]
pub struct Choice<'a> {
    pub no_fit: Option<NoFit>,
    pub winner: Option<&'a str>,
    pub budget: Option<Timing>,
    pub paths: Vec<Evaluation<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Objective {
    Transfer,
    Retained,
}
impl Objective {
    fn order<T>(self, transfer: T, retained: T) -> (T, T) {
        match self {
            Self::Transfer => (transfer, retained),
            Self::Retained => (retained, transfer),
        }
    }
}

/// Time allowance in basis points. 1000 is ten percent.
#[derive(Debug, Clone, Copy)]
pub struct Policy<'p> {
    pub pin: Option<&'p str>,
    pub slack_bps: u32,
    pub link: Option<Link>,
    pub objective: Objective,
    pub max_peak_bytes: Option<u64>,
    pub max_backend_bytes: Option<u64>,
    pub max_retained_bytes: u64,
    pub max_transfer_bytes: u64,
    pub deadline: Option<Duration>,
}
impl Default for Policy<'_> {
    fn default() -> Self {
        Self {
            pin: None,
            slack_bps: 1000,
            link: None,
            objective: Objective::Transfer,
            max_peak_bytes: None,
            max_backend_bytes: None,
            max_retained_bytes: u64::MAX,
            max_transfer_bytes: u64::MAX,
            deadline: None,
        }
    }
}

impl Policy<'_> {
    fn reject(&self, request: Delivery, p: &Candidate<'_>, time: Timing) -> Option<Rejection> {
        if !p.available {
            return Some(Rejection::Unavailable);
        }
        if let Some(reason) = request.rejection(p.delivery) {
            return Some(reason);
        }
        if self
            .max_peak_bytes
            .is_some_and(|n| p.peak_bytes.is_none_or(|v| v > n))
        {
            return Some(Rejection::Peak);
        }
        if self
            .max_backend_bytes
            .is_some_and(|n| p.backend_bytes.is_none_or(|v| v > n))
        {
            return Some(Rejection::Backend);
        }
        if p.retained_bytes > self.max_retained_bytes {
            return Some(Rejection::Retained);
        }
        if p.transfer_bytes > self.max_transfer_bytes {
            return Some(Rejection::Transfer);
        }
        if self.deadline.is_some_and(|d| time.p95 > d) {
            return Some(Rejection::Deadline);
        }
        None
    }
    // Both per-request decisions and offline set planning use exactly these gates.
    fn examine<'id>(&self, request: Delivery, path: &Candidate<'id>) -> Result<Evaluation<'id>> {
        if path.time.p95 < path.time.median {
            return Err(Error::Invalid("timing order"));
        }
        path.delivery.validate()?;
        let time = match self.link {
            Some(link) => link.estimate(path)?,
            None => path.time,
        };
        Ok(Evaluation {
            id: path.id,
            time,
            rejection: self.reject(request, path, time),
        })
    }

    fn gates(&self, paths: &mut [Evaluation<'_>]) -> Result<Option<Timing>> {
        let mut fastest: Option<Timing> = None;
        for e in paths.iter().filter(|e| e.rejection.is_none()) {
            let min = fastest.get_or_insert(e.time);
            min.median = min.median.min(e.time.median);
            min.p95 = min.p95.min(e.time.p95);
        }
        let Some(fastest) = fastest else {
            return Ok(None);
        };
        let budget = fastest.allowed(self.slack_bps)?;
        for e in paths.iter_mut().filter(|e| e.rejection.is_none()) {
            e.rejection = if e.time.median > budget.median {
                Some(Rejection::Median)
            } else if e.time.p95 > budget.p95 {
                Some(Rejection::Tail)
            } else if self.pin.is_some_and(|id| id != e.id) {
                Some(Rejection::NotPinned)
            } else {
                None
            };
        }
        Ok(Some(budget))
    }

    /// Choose the smallest eligible representation. Each percentile has its own fastest baseline.
    pub fn choose<'a>(
        &self,
        request: Delivery,
        candidates: &[Candidate<'a>],
    ) -> Result<Choice<'a>> {
        request.validate()?;
        let mut paths = Vec::new();
        paths
            .try_reserve_exact(candidates.len())
            .map_err(|_| Error::Allocation)?;
        let mut names = std::collections::HashSet::new();
        names
            .try_reserve(candidates.len())
            .map_err(|_| Error::Allocation)?;
        for path in candidates {
            if path.id.is_empty() || !names.insert(path.id) {
                return Err(Error::Invalid("path id"));
            }
            paths.push(self.examine(request, path)?);
        }
        let budget = self.gates(&mut paths)?;
        let mut best = None;
        let mut winner = None;
        for (p, e) in candidates.iter().zip(&paths) {
            if e.rejection.is_none() {
                let bytes = self.objective.order(p.transfer_bytes, p.retained_bytes);
                let cost = (bytes, e.time.p95, e.time.median, p.id);
                if best.is_none_or(|v| cost < v) {
                    best = Some(cost);
                    winner = Some(p.id);
                }
            }
        }
        let no_fit = if winner.is_some() {
            None
        } else if let Some(pin) = self.pin {
            Some(if candidates.iter().any(|p| p.id == pin) {
                NoFit::PinRejected
            } else {
                NoFit::PinMissing
            })
        } else if budget.is_none() {
            Some(NoFit::NoEligiblePath)
        } else {
            Some(NoFit::Percentiles)
        };
        Ok(Choice {
            winner,
            budget,
            paths,
            no_fit,
        })
    }
}

/// A choice which qualifies in every measurement window. Window details retain individual rejections.
#[derive(Debug)]
pub struct Calibration<'a> {
    pub winner: Option<&'a str>,
    pub windows: Vec<Choice<'a>>,
}

/// One measured request and possible ways to fulfill that request exactly.
/// Reuse an ID across windows only when it represents the same strategy.
#[derive(Debug, Clone, Copy)]
pub struct Window<'input, 'id> {
    pub request: Delivery,
    pub candidates: &'input [Candidate<'id>],
}

#[derive(Default)]
struct WindowTotals {
    count: usize,
    transfer: u128,
    retained: u128,
    worst_p95: Duration,
    worst_median: Duration,
}

impl WindowTotals {
    fn add(&mut self, candidate: &Candidate<'_>, time: Timing) {
        self.count += 1;
        self.transfer += u128::from(candidate.transfer_bytes);
        self.retained += u128::from(candidate.retained_bytes);
        self.worst_p95 = self.worst_p95.max(time.p95);
        self.worst_median = self.worst_median.max(time.median);
    }

    fn rank(&self, objective: Objective) -> ((u128, u128), Duration, Duration) {
        (
            objective.order(self.transfer, self.retained),
            self.worst_p95,
            self.worst_median,
        )
    }
}

impl Policy<'_> {
    /// Require a consistent ID with no exclusions in any window. Rank by total byte costs across
    /// equally weighted windows and then worst observed p95, worst median and stable ID.
    pub fn calibrate<'a>(
        &self,
        request: Delivery,
        samples: &[&[Candidate<'a>]],
    ) -> Result<Calibration<'a>> {
        self.evaluate_windows(samples.iter().map(|&candidates| Window {
            request,
            candidates,
        }))
    }

    /// Compare different examples from a caller-selected workload. Each example
    /// retains its own trusted identity and time budget. A winning strategy must
    /// qualify for every example. Validate it on independent examples before use.
    pub fn calibrate_windows<'id>(&self, samples: &[Window<'_, 'id>]) -> Result<Calibration<'id>> {
        self.evaluate_windows(samples.iter().copied())
    }

    fn evaluate_windows<'input, 'id: 'input>(
        &self,
        samples: impl ExactSizeIterator<Item = Window<'input, 'id>>,
    ) -> Result<Calibration<'id>> {
        if samples.len() == 0 {
            return Err(Error::Invalid("no calibration windows"));
        }
        let mut windows = Vec::new();
        windows
            .try_reserve_exact(samples.len())
            .map_err(|_| Error::Allocation)?;
        let mut totals = std::collections::BTreeMap::<&str, WindowTotals>::new();
        for Window {
            request,
            candidates,
        } in samples
        {
            let choice = self.choose(request, candidates)?;
            for (c, e) in candidates.iter().zip(&choice.paths) {
                if e.rejection.is_some() {
                    continue;
                }
                totals.entry(c.id).or_default().add(c, e.time);
            }
            windows.push(choice);
        }
        let winner = totals
            .into_iter()
            .filter(|(_, v)| v.count == windows.len())
            .min_by_key(|(id, v)| (v.rank(self.objective), *id))
            .map(|(id, _)| id);
        Ok(Calibration { winner, windows })
    }
}
