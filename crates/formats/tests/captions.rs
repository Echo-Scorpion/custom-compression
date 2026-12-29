use compression_formats::{
    FormatLimits,
    captions::{Cue, Transcript},
};
use custom_compression::{Engine, library::*};

fn allow(_: Revision, _: Access) -> bool {
    true
}
#[test]
fn a_search_result_uses_only_the_permitted_caption_sheet_and_points_into_its_revision() {
    let limits = FormatLimits::default();
    let source = include_bytes!("../vectors/tail.mp4").as_slice();
    let original = Revision {
        scope: Scope(6),
        item: 425,
        version: 5,
    };
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(original, source, Retention::default(), &allow)
        .unwrap()
        .pin;
    let items = [
        Cue {
            start_ms: 50,
            end_ms: 800,
            text: "Press START & read <A>",
        },
        Cue {
            start_ms: 900,
            end_ms: 2000,
            text: "Check gauge — Étape 2",
        },
    ];
    let track = Transcript::new("en-US", 2000, limits).unwrap();
    let text = track
        .render(source, &items, b"approved-operator-v1")
        .unwrap();
    assert!(
        text.bytes().starts_with(
            b"WEBVTT\n\n00:00:00.050 --> 00:00:00.800\nPress START &amp; read &lt;A&gt;"
        )
    );
    let stored = text.prepare(&mut lib, pin, &allow).unwrap();
    let only = |r, a| r == original && a == Access::View(stored.pin.recipe);
    let r = lib.reader(pin, &only);
    assert!(r.restore().is_err());
    let visible = r.view(stored.pin).unwrap();
    let hits = track.search(&visible, "ÉTAPE", 1).unwrap();
    assert_eq!(
        (hits[0].start_ms, hits[0].end_ms, hits[0].revision),
        (900, 2000, original)
    );
    assert_eq!(
        track.search(&visible, "& read <a>", 10).unwrap()[0].start_ms,
        50
    );
    assert!(track.search(&visible, "absent", 10).unwrap().is_empty());
    assert!(track.search(&visible, "", 1).is_err());
    assert!(
        Transcript::new("es", 2000, limits)
            .unwrap()
            .search(&visible, "check", 10)
            .is_err()
    );
    assert!(
        track
            .render(source, &[items[1], items[0]], b"worker")
            .is_err()
    );
    for invalid in [
        Cue {
            start_ms: 0,
            end_ms: 2001,
            text: "end",
        },
        Cue {
            start_ms: 3,
            end_ms: 3,
            text: "zero",
        },
        Cue {
            start_ms: 1,
            end_ms: 3,
            text: "bar\n\nother",
        },
    ] {
        assert!(track.render(source, &[invalid], b"worker").is_err());
    }
}
