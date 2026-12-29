use custom_compression::{Identity, policy::*};
use std::time::Duration as D;
fn original() -> Delivery {
    Delivery::Original(Identity::of(b"shared item"))
}
fn item(id: &'static str, wire: u64, median: u64, p95: u64) -> Candidate<'static> {
    Candidate::new(
        id,
        original(),
        Timing {
            median: D::from_millis(median),
            p95: D::from_millis(p95),
        },
        wire,
        wire,
    )
}

#[test]
fn prefers_half_the_bytes_at_ten_percent_slowdown_over_a_quarter_at_fifty() {
    let cases = [
        item("raw", 1000, 100, 200),
        item("balanced", 500, 110, 220),
        item("deep", 250, 150, 300),
    ];
    let mut policy = Policy::default();
    let result = policy.choose(original(), &cases).unwrap();
    assert_eq!(result.winner, Some("balanced"));
    assert_eq!(result.budget, Some(cases[1].time));
    assert_eq!(result.paths[2].rejection, Some(Rejection::Median));
    policy.slack_bps = 5000;
    assert_eq!(
        policy.choose(original(), &cases).unwrap().winner,
        Some("deep")
    );
}

#[test]
fn bandwidth_changes_the_choice_and_extra_round_trips_count() {
    let mut paths = [item("raw", 100_000, 5, 6), item("small", 10_000, 17, 18)];
    let mut policy = Policy {
        link: Some(Link {
            bytes_per_second: 100_000_000,
            round_trip: D::ZERO,
        }),
        ..Default::default()
    };
    assert_eq!(
        policy.choose(original(), &paths).unwrap().winner,
        Some("raw")
    );
    policy.link = Some(Link {
        bytes_per_second: 1_000_000,
        round_trip: D::from_millis(20),
    });
    let result = policy.choose(original(), &paths).unwrap();
    assert_eq!(result.winner, Some("small"));
    assert_eq!(result.paths[1].time.median, D::from_millis(47));
    paths[1].round_trips = 7;
    assert_eq!(
        policy.choose(original(), &paths).unwrap().winner,
        Some("raw")
    );
}

#[test]
fn the_baseline_excludes_unavailable_paths_other_views_and_low_quality() {
    let source = Identity::of(b"shared item");
    let view = |request, quality| Delivery::View {
        source,
        request: [request; 32],
        quality,
    };
    let mut paths = [
        item("approved", 400, 20, 22),
        item("draft", 10, 1, 1),
        item("wrong page", 5, 1, 2),
        item("download", 500, 50, 60),
        item("missing decoder", 100, 2, 3),
        item("excerpt", 10, 1, 2),
    ];
    paths[0].delivery = view(1, 90);
    paths[1].delivery = view(1, 49);
    paths[2].delivery = view(2, 90);
    paths[4].delivery = view(1, 99);
    paths[4].available = false;
    paths[5].delivery = Delivery::Range {
        source,
        offset: 0,
        len: 3,
    };
    let policy = Policy::default();
    let r = policy.choose(view(1, 50), &paths).unwrap();
    assert_eq!(r.winner, Some("approved"));
    assert_eq!(r.paths[1].rejection, Some(Rejection::Quality));
    assert_eq!(r.paths[2].rejection, Some(Rejection::Delivery));
    assert_eq!(r.paths[4].rejection, Some(Rejection::Unavailable));
    assert_eq!(
        policy.choose(original(), &paths).unwrap().winner,
        Some("download")
    );
    assert_eq!(
        policy.choose(paths[5].delivery, &paths).unwrap().winner,
        Some("excerpt")
    );
    assert!(
        policy
            .choose(view(1, 100), &paths)
            .unwrap()
            .budget
            .is_none()
    );
}

#[test]
fn hard_limits_exclude_bad_baselines_and_physical_cost_has_its_own_winner() {
    let mut paths = [
        item("raw", 1000, 90, 95),
        item("copy", 100, 93, 99),
        item("ram", 2, 1, 2),
        item("backend", 3, 3, 4),
        item("slow", 4, 4, 201),
    ];
    for x in &mut paths {
        x.peak_bytes = Some(90);
        x.backend_bytes = Some(30);
    }
    paths[1].retained_bytes = 1100;
    paths[2].peak_bytes = Some(101);
    paths[3].backend_bytes = Some(51);
    let mut p = Policy {
        max_peak_bytes: Some(100),
        max_backend_bytes: Some(50),
        deadline: Some(D::from_millis(200)),
        ..Default::default()
    };
    let r = p.choose(original(), &paths).unwrap();
    assert_eq!(r.winner, Some("copy"));
    assert_eq!(r.paths[2].rejection, Some(Rejection::Peak));
    assert_eq!(r.paths[3].rejection, Some(Rejection::Backend));
    assert_eq!(r.paths[4].rejection, Some(Rejection::Deadline));
    p.objective = Objective::Retained;
    assert_eq!(p.choose(original(), &paths).unwrap().winner, Some("raw"));
    paths[0].peak_bytes = None;
    assert_eq!(p.choose(original(), &paths).unwrap().winner, Some("copy"));
    p.max_retained_bytes = 999;
    assert!(p.choose(original(), &paths).unwrap().winner.is_none());
}

#[test]
fn pinning_controls_the_choice_without_overriding_limits_or_resetting_the_baseline() {
    let mut paths = [
        item("raw", 900, 100, 120),
        item("balanced", 500, 106, 130),
        item("compact", 100, 104, 133),
    ];
    let mut p = Policy::default();
    let r = p.choose(original(), &paths).unwrap();
    assert_eq!(r.paths[2].rejection, Some(Rejection::Tail));
    assert_eq!(r.winner, Some("balanced"));
    p.pin = Some("raw");
    assert_eq!(p.choose(original(), &paths).unwrap().winner, Some("raw"));
    p.pin = Some("compact");
    let r = p.choose(original(), &paths).unwrap();
    assert_eq!(r.no_fit, Some(NoFit::PinRejected));
    assert_eq!(r.winner, None);
    p.pin = Some("none");
    assert_eq!(
        p.choose(original(), &paths).unwrap().no_fit,
        Some(NoFit::PinMissing)
    );
    paths[0].time.p95 = D::from_millis(500);
    paths[1].time.median = D::from_millis(120);
    p.pin = None;
    assert_eq!(
        p.choose(original(), &paths[..2]).unwrap().no_fit,
        Some(NoFit::Percentiles)
    );
    assert_eq!(
        p.choose(original(), &[]).unwrap().no_fit,
        Some(NoFit::NoEligiblePath)
    );
}

#[test]
fn samples_use_the_documented_nearest_rank_and_models_fail_closed() {
    let mut samples: Vec<_> = (1..=20).rev().map(D::from_nanos).collect();
    assert_eq!(
        Timing::from_samples(&mut samples).unwrap(),
        Timing {
            median: D::from_nanos(10),
            p95: D::from_nanos(19)
        }
    );
    assert!(Timing::from_samples(&mut []).is_err());
    let mut p = Policy::default();
    let x = item("a", 2, 3, 4);
    assert!(p.choose(original(), &[x, x]).is_err());
    assert!(p.choose(original(), &[item("", 0, 0, 0)]).is_err());
    assert!(p.choose(original(), &[item("x", 2, 8, 6)]).is_err());
    assert!(
        p.choose(
            Delivery::Range {
                source: Identity::of(b"x"),
                offset: u64::MAX,
                len: 1
            },
            &[x]
        )
        .is_err()
    );
    p.link = Some(Link {
        bytes_per_second: 0,
        round_trip: D::ZERO,
    });
    assert!(p.choose(original(), &[x]).is_err());
    p.link = Some(Link {
        bytes_per_second: 1,
        round_trip: D::MAX,
    });
    assert!(p.choose(original(), &[x]).is_err());
}

#[test]
fn calibrate_across_multiple_runs_instead_of_depending_on_a_lucky_run() {
    let cold = [
        item("basic", 1000, 100, 150),
        item("small", 100, 105, 155),
        item("fast", 400, 101, 154),
    ];
    let warm = [
        item("fast", 400, 52, 63),
        item("small", 100, 54, 82),
        item("basic", 1000, 50, 60),
    ];
    let policy = Policy::default();
    let result = policy.calibrate(original(), &[&cold, &warm]).unwrap();
    assert_eq!(result.winner, Some("fast"));
    assert_eq!(result.windows[0].winner, Some("small"));
    assert_eq!(result.windows[1].paths[1].rejection, Some(Rejection::Tail));
    let absent = [item("other", 50, 1, 1)];
    assert!(
        policy
            .calibrate(original(), &[&cold, &absent])
            .unwrap()
            .winner
            .is_none()
    );
    assert!(policy.calibrate(original(), &[]).is_err());
}

#[test]
fn calibrate_different_documents_without_treating_them_as_interchangeable() {
    let first = [
        item("tiny", 200, 104, 110),
        item("stored", 600, 100, 108),
        item("portable", 430, 103, 116),
    ];
    let other = Delivery::Original(Identity::of(b"separate approved source"));
    let mut second = [
        item("tiny", 122, 55, 57),
        item("stored", 716, 53, 57),
        item("portable", 510, 56, 61),
    ];
    // The tiny result belongs to yesterday's source and cannot influence the budget.
    second[0].time = Timing {
        median: D::from_millis(1),
        p95: D::from_millis(2),
    };
    second[1].delivery = other;
    second[2].delivery = other;
    let windows = [
        Window {
            request: original(),
            candidates: &first,
        },
        Window {
            request: other,
            candidates: &second,
        },
    ];
    let choice = Policy::default().calibrate_windows(&windows).unwrap();
    assert_eq!(choice.windows[0].winner, Some("tiny"));
    assert_eq!(
        choice.windows[1].paths[0].rejection,
        Some(Rejection::Delivery)
    );
    assert_eq!(choice.windows[1].winner, Some("portable"));
    assert_eq!(choice.winner, Some("portable"));
    assert!(Policy::default().calibrate_windows(&[]).is_err());
}
