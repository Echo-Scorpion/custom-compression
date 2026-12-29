//! Offline planning for independent deliveries sharing one preparation budget.
//!
//! Supply host-verified observations for the same output in every window.
//! This module neither authorizes a delivery nor creates any stored copy.
//! Count shared mandatory inventory once. Charge one new body per chosen
//! method, even for matching IDs on different tasks. For explicit sharing
//! of optional storage across tasks see [super::sets] instead.
//!
//! ```
//! use custom_compression::{Engine, Identity, policy::{
//!     Candidate, Delivery, Policy, Timing, Window,
//!     preparation::{Method, Planner, Task},
//! }};
//! use std::time::Duration;
//! let ms = Duration::from_millis;
//! let required = 80_000;
//! let request = Delivery::Original(Identity::of(b"example approved output"));
//! let methods = [
//!     Method { id: "live", preparation: Duration::ZERO },
//!     Method { id: "copy", preparation: ms(8) },
//! ];
//! // Illustrative host measurements, including request and response bytes.
//! let timings = Timing { median: ms(10), p95: ms(15) };
//! let observations = [
//!     Candidate::new("live", request, timings, 120, required),
//!     Candidate::new("copy", request, timings, 95, required + 110),
//! ];
//! let windows = [Window { request, candidates: &observations }];
//! let tasks = [Task {
//!     id: "detail", requests: 12, policy: Policy::default(),
//!     methods: &methods, windows: &windows,
//! }];
//! let planner = Planner {
//!     max_retained_bytes: required + 110, max_preparation: ms(8),
//!     ..Planner::default()
//! };
//! let choice = planner.plan(&Engine::default(), required, &tasks)?;
//! assert_eq!(choice.tasks[0].selected, Some("copy"));
//! assert_eq!(choice.plan.unwrap().transfer_bytes, 12 * 95);
//! # Ok::<(), custom_compression::Error>(())
//! ```
use super::{Policy, Timing, Window};
use crate::{Engine, Error, Result, planning::Memory};
use std::time::Duration;

mod qualify;
mod search;

/// Stable within one task. Declare one setup charge for the planning
/// horizon, for example the largest observed time to prepare and verify.
/// A purely live method ordinarily has zero preparation time.
#[derive(Debug, Clone, Copy)]
pub struct Method<'a> {
    pub id: &'a str,
    pub preparation: Duration,
}

/// Independent requests for one approved output. Include the shared
/// inventory in each candidate's retained bytes along with the full
/// additional cost of its own method.
#[derive(Debug, Clone, Copy)]
pub struct Task<'input, 'a> {
    pub id: &'a str,
    /// Positive expected count over the same horizon for all tasks.
    pub requests: u64,
    /// Hard limits, both time gates and optional pin apply in every
    /// window. The objective ranks the independent reference choices.
    pub policy: Policy<'input>,
    pub methods: &'input [Method<'a>],
    pub windows: &'input [Window<'input, 'input>],
}

#[derive(Debug, Clone, Copy)]
pub struct Planner {
    /// Includes mandatory inventory. Applied after per-task qualification.
    pub max_retained_bytes: u64,
    /// Sum of the selected one-time setup charges.
    pub max_preparation: Duration,
    /// Number of tasks, method declarations, windows and observations.
    pub max_events: usize,
    /// One step per eligible method for lower bounds, per prefix and method
    /// pair and per prefix-minimum tree probe or update. Sorting and
    /// binary search cost additional time
    /// bounded by the event and step counts. Exhaustion is an error.
    pub max_steps: u64,
}
impl Default for Planner {
    fn default() -> Self {
        Self {
            max_retained_bytes: u64::MAX,
            max_preparation: Duration::MAX,
            max_events: 262_144,
            max_steps: 4_194_304,
        }
    }
}

/// Complete horizon cost. Sort by transfer bytes first, then retained
/// bytes, then setup nanoseconds. Independent totals may exceed both caps.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cost {
    pub transfer_bytes: u128,
    pub retained_bytes: u128,
    pub preparation_nanos: u128,
}

/// Minimum charges for each resource over all complete assignments, including
/// mandatory retained bytes. The two minima may require different assignments.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resources {
    pub retained_bytes: u128,
    pub preparation_nanos: u128,
}

fn sum(subtotal: u128, increment: u128) -> Result<u128> {
    subtotal
        .checked_add(increment)
        .ok_or(Error::Limit("preparation total"))
}

impl Resources {
    fn add(self, other: Self) -> Result<Self> {
        Ok(Self {
            retained_bytes: sum(self.retained_bytes, other.retained_bytes)?,
            preparation_nanos: sum(self.preparation_nanos, other.preparation_nanos)?,
        })
    }
    fn fits(self, limits: Self) -> bool {
        self.retained_bytes <= limits.retained_bytes
            && self.preparation_nanos <= limits.preparation_nanos
    }
}

impl Cost {
    fn resources(self) -> Resources {
        Resources {
            retained_bytes: self.retained_bytes,
            preparation_nanos: self.preparation_nanos,
        }
    }
    fn base(required_bytes: u64) -> Self {
        Self {
            retained_bytes: required_bytes.into(),
            ..Self::default()
        }
    }
    fn add(self, method: &Eligible<'_>, requests: u64) -> Result<Self> {
        let transfer = u128::from(requests) * u128::from(method.transfer_bytes);
        Ok(Self {
            transfer_bytes: sum(self.transfer_bytes, transfer)?,
            retained_bytes: sum(self.retained_bytes, method.extra_bytes.into())?,
            preparation_nanos: sum(self.preparation_nanos, method.preparation.as_nanos())?,
        })
    }
}

/// A method qualifying in every window of this task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Eligible<'a> {
    pub id: &'a str,
    /// Full wire cost per delivery.
    pub transfer_bytes: u64,
    /// Additional retained bytes paid only once.
    pub extra_bytes: u64,
    pub preparation: Duration,
    /// Component-wise maxima, possibly from different windows.
    pub worst: Timing,
}

impl Eligible<'_> {
    fn price(&self) -> (u64, u64, Duration) {
        (self.transfer_bytes, self.extra_bytes, self.preparation)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment<'a> {
    pub task: &'a str,
    pub requests: u64,
    /// Ranked by [Policy::calibrate]. The first is the independent winner.
    pub eligible: Vec<Eligible<'a>>,
    /// None for every task if the complete workload cannot be covered.
    pub selected: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoFit {
    /// At least one task lacks a common qualifying method.
    Uncovered,
    /// No combination fits both shared ceilings.
    Budget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice<'a> {
    pub plan: Option<Cost>,
    pub no_fit: Option<NoFit>,
    /// Includes every task, sorted by ID, even on a no-fit.
    pub tasks: Vec<Assignment<'a>>,
    /// Combined cost of independent winners ignoring shared ceilings.
    /// Absent only when some task lacks an eligible method.
    pub independent: Option<Cost>,
    /// Per-resource minimum costs. Absent for an uncovered task.
    pub lower_bounds: Option<Resources>,
    pub required_bytes: u64,
    pub max_retained_bytes: u64,
    pub max_preparation: Duration,
    pub events: usize,
    pub steps: u64,
}

/// Reason for a proven [NoFit::Budget] outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetFailure {
    /// Minimum storage alone exceeds its ceiling.
    Storage,
    /// Minimum setup time alone exceeds its ceiling.
    Preparation,
    /// Each of the independent minima exceeds its ceiling.
    Both,
    /// Each ceiling is attainable separately but no assignment meets both.
    Combination,
}

impl Choice<'_> {
    /// Absent for a successful plan and when a task lacks a qualifying method.
    pub fn budget_failure(&self) -> Option<BudgetFailure> {
        if self.no_fit != Some(NoFit::Budget) {
            return None;
        }
        let minimum = self.lower_bounds?;
        Some(
            match (
                minimum.retained_bytes > self.max_retained_bytes.into(),
                minimum.preparation_nanos > self.max_preparation.as_nanos(),
            ) {
                (true, true) => BudgetFailure::Both,
                (true, false) => BudgetFailure::Storage,
                (false, true) => BudgetFailure::Preparation,
                (false, false) => BudgetFailure::Combination,
            },
        )
    }
}

impl Planner {
    /// Minimize total transferred bytes for the supplied request counts.
    /// Then minimize retention and preparation, with deterministic ties.
    /// A missing observation excludes a method in that window. The same
    /// method must keep its offered delivery and byte charges across windows.
    /// Budget pressure never changes the fastest qualifying references.
    ///
    /// Use unique task IDs and unique method IDs within each task, all 1 to
    /// 255 bytes. The engine's working limit covers cumulative vector capacity
    /// for scratch and results. Invalid input, exhausted work or memory,
    /// overflow and cancellation are errors, distinct from a proven no-fit.
    pub fn plan<'a>(
        &self,
        engine: &Engine,
        required_bytes: u64,
        tasks: &[Task<'_, 'a>],
    ) -> Result<Choice<'a>> {
        engine.checkpoint()?;
        let mut memory = Memory::new(engine, "preparation memory");
        let events = qualify::validate(engine, self.max_events, tasks)?;
        let mut tasks = qualify::assess(engine, &mut memory, required_bytes, tasks)?;
        let base = Cost::base(required_bytes);
        let mut steps = 0;
        let (plan, independent, lower_bounds, no_fit) =
            if tasks.iter().any(|task| task.eligible.is_empty()) {
                (None, None, None, Some(NoFit::Uncovered))
            } else {
                let mut independent = base;
                for task in &tasks {
                    engine.checkpoint()?;
                    independent = independent.add(&task.eligible[0], task.requests)?;
                }
                let outcome =
                    search::solve(engine, &mut memory, self, base, &mut tasks, &mut steps)?;
                (
                    outcome.plan,
                    Some(independent),
                    Some(outcome.lower_bounds),
                    outcome.plan.is_none().then_some(NoFit::Budget),
                )
            };
        engine.checkpoint()?;
        Ok(Choice {
            plan,
            no_fit,
            tasks,
            independent,
            lower_bounds,
            required_bytes,
            max_retained_bytes: self.max_retained_bytes,
            max_preparation: self.max_preparation,
            events,
            steps,
        })
    }
}
