//! Import an approved PVR1 worker result. This layer verifies all byte matches,
//! lengths and digests. PDF syntax, rendering and content approval belong in
//! the isolated worker and host. A digest alone cannot establish page semantics.
use crate::{Error, FormatLimits, Plan, Result, Shared};
use custom_compression::library::{
    Authorize, Fidelity, Library, Pin, Prepared, Store, ViewKind, ViewSpec,
};

const HEADER: usize = 92;
const SPAN: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Static,
    Raster,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub mode: Mode,
    pub first: u32,
    pub count: u32,
    pub pages: u32,
    pub dpi: u32,
}

pub struct PreparedPdf<'a> {
    selection: Selection,
    spec: ViewSpec,
    plan: Plan<'a>,
}

impl<'a> PreparedPdf<'a> {
    /// Accept a trusted worker record and the bytes independently approved for display.
    /// Pages are numbered from one.
    pub fn open(source: &[u8], target: &'a [u8], map: &[u8], limits: FormatLimits) -> Result<Self> {
        limits.check_input(map)?;
        limits.check_input(source)?;
        limits.check_output(target.len())?;
        if map.len() < HEADER || &map[..4] != b"PVR1" || !source.starts_with(b"%PDF-") {
            return Err(Error::Invalid("PDF worker record"));
        }
        let word = |i: usize| u32::from_le_bytes(map[i..i + 4].try_into().unwrap());
        let first = word(8);
        let count = word(12);
        let pages = word(16);
        let dpi = word(20);
        let matches = word(24) as usize;
        if count == 0
            || count > 32
            || first == 0
            || pages > 4096
            || first > pages
            || count > pages - first + 1
            || !(48..=300).contains(&dpi)
        {
            return Err(Error::Invalid("PDF selection"));
        }
        if matches > limits.max_parts || matches.checked_mul(SPAN) != Some(map.len() - HEADER) {
            return Err(Error::Invalid("PDF span table"));
        }
        let mode = match word(4) {
            1 if target.starts_with(b"%PDF-") => Mode::Static,
            2 if count == 1 && matches == 0 && target.starts_with(b"\x89PNG\r\n\x1a\n") => {
                Mode::Raster
            }
            _ => return Err(Error::Invalid("PDF mode")),
        };
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(matches)
            .map_err(|_| Error::Allocation)?;
        for row in map[HEADER..].chunks_exact(SPAN) {
            let value = |i: usize| {
                usize::try_from(u64::from_le_bytes(row[i..i + 8].try_into().unwrap()))
                    .map_err(|_| Error::Limit("PDF offset"))
            };
            entries.push(Shared {
                source: value(0)?,
                target: value(8)?,
                len: value(16)?,
            });
        }
        let plan = Plan::from_matches(source, target, &entries, limits)?;
        if plan.source().digest != map[28..60] || plan.target().digest != map[60..92] {
            return Err(Error::Integrity);
        }
        let kind = if count == 1 {
            ViewKind::PAGE
        } else {
            ViewKind::PAGE_GROUP
        };
        let spec = ViewSpec::new(
            kind,
            Fidelity::Preview,
            &map[4..24],
            b"static-pdf-worker-v1",
        )
        .with_quality(dpi);
        Ok(Self {
            selection: Selection {
                mode,
                first,
                count,
                pages,
                dpi,
            },
            spec,
            plan,
        })
    }
    pub fn selection(&self) -> Selection {
        self.selection
    }
    pub fn plan(&self) -> &Plan<'a> {
        &self.plan
    }
    pub fn prepare<S: Store>(
        &self,
        lib: &mut Library<S>,
        source: Pin,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        self.plan.prepare(lib, source, self.spec, authorize)
    }
}
