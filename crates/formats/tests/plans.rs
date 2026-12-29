use compression_formats::{FormatLimits, Plan, Shared};
use custom_compression::{Engine, Error, library::*};

fn allow(_: Revision, _: Access) -> bool {
    true
}
#[test]
fn a_worker_can_reorder_and_repeat_exact_assets_without_permission_to_forge_source_spans() {
    let src = b"private!asset a!asset b!";
    let view = b"preview:asset b!/asset a!/asset b!";
    let matches = [
        Shared {
            source: 16,
            target: 8,
            len: 8,
        },
        Shared {
            source: 8,
            target: 17,
            len: 8,
        },
        Shared {
            source: 16,
            target: 26,
            len: 8,
        },
    ];
    let plan = Plan::from_matches(src, view, &matches, FormatLimits::default()).unwrap();
    assert_eq!(plan.reused(), 24);
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let rev = Revision {
        scope: Scope(3),
        item: 44,
        version: 2,
    };
    let source = lib
        .retain(rev, &src[..], Retention::default(), &allow)
        .unwrap()
        .pin;
    let spec = ViewSpec::new(ViewKind::PAGE, Fidelity::Preview, b"2", b"worker-3");
    let v = plan.prepare(&mut lib, source, spec, &allow).unwrap();
    assert_eq!(
        lib.reader(source, &allow).view(v.pin).unwrap().as_ref(),
        view
    );
    for bad in [
        Shared {
            source: 0,
            ..matches[0]
        },
        Shared {
            target: usize::MAX,
            ..matches[0]
        },
        Shared {
            source: usize::MAX,
            ..matches[0]
        },
        Shared {
            len: 0,
            ..matches[0]
        },
    ] {
        assert!(Plan::from_matches(src, view, &[bad], FormatLimits::default()).is_err())
    }
    assert!(
        Plan::from_matches(
            src,
            view,
            &[matches[0], matches[0]],
            FormatLimits::default()
        )
        .is_err()
    );
    let mut wrong = source;
    wrong.original = custom_compression::Identity::of(b"changed");
    assert!(matches!(
        plan.prepare(&mut lib, wrong, spec, &allow),
        Err(Error::Integrity)
    ));
}
