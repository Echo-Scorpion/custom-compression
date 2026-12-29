use compression_formats::{
    FormatLimits,
    pdf::{Mode, PreparedPdf},
};
use custom_compression::{Engine, library::*};
const SOURCE: &[u8] = include_bytes!("../vectors/manual.pdf");
const TARGET: &[u8] = include_bytes!("../vectors/pages.pdf");
const MAP: &[u8] = include_bytes!("../vectors/pages.map");

#[test]
fn approved_two_page_output_binds_the_original_selection_and_producer() {
    let pdf = PreparedPdf::open(SOURCE, TARGET, MAP, FormatLimits::default()).unwrap();
    assert_eq!(pdf.selection().first, 2);
    assert_eq!(pdf.selection().count, 2);
    assert_eq!(pdf.selection().pages, 4);
    assert_eq!(pdf.selection().mode, Mode::Static);
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let revision = Revision {
        scope: Scope(4),
        item: 7,
        version: 2,
    };
    let pin = lib
        .retain(revision, SOURCE, Retention::default(), &|_, _| true)
        .unwrap()
        .pin;
    let view = pdf.prepare(&mut lib, pin, &|_, _| true).unwrap();
    assert_eq!(view.pin.spec.kind, ViewKind::PAGE_GROUP);
    let acl = |r, op| r == revision && op == Access::View(view.pin.recipe);
    let reader = lib.reader(pin, &acl);
    assert_eq!(reader.view(view.pin).unwrap().as_ref(), TARGET);
    assert!(reader.restore().is_err());
    for i in 0..MAP.len() {
        assert!(PreparedPdf::open(SOURCE, TARGET, &MAP[..i], FormatLimits::default()).is_err())
    }
    let mut fake = MAP.to_vec();
    fake[8] = 0;
    assert!(PreparedPdf::open(SOURCE, TARGET, &fake, FormatLimits::default()).is_err());
    for offset in [4, 20, 24, 30, 70] {
        let mut bad = MAP.to_vec();
        bad[offset] = 255;
        if offset == 20 {
            bad[21] = 255;
        }
        assert!(PreparedPdf::open(SOURCE, TARGET, &bad, FormatLimits::default()).is_err());
    }
}
