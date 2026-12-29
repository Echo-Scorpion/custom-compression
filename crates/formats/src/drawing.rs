//! Conservative navigation views of self-contained engineering exports.
//! Keep the approved original and every dependency for actual engineering use.
use crate::{Error, FormatLimits, Result, Shared, boundaries};
use custom_compression::library::{Fidelity, ViewKind, ViewSpec};
use std::ops::Range;

pub use crate::GeneratedView as DrawingView;

const RECORD: usize = 50;
const HEADER: usize = 84;

/// Strict little-endian binary STL with finite coordinates and zero attribute counts.
pub struct Mesh<'a> {
    source: &'a [u8],
    count: u32,
    limits: FormatLimits,
}

impl<'a> Mesh<'a> {
    pub fn open(source: &'a [u8], limits: FormatLimits) -> Result<Self> {
        limits.check_input(source)?;
        let (head, data) = source
            .split_at_checked(HEADER)
            .ok_or(Error::Invalid("STL header"))?;
        let count = u32::from_le_bytes(head[80..].try_into().unwrap());
        if count == 0 || (count as usize).checked_mul(RECORD) != Some(data.len()) {
            return Err(Error::Invalid("STL size"));
        }
        for row in data.chunks_exact(RECORD) {
            if row[48..] != [0, 0]
                || row[..48]
                    .chunks_exact(4)
                    .any(|v| !f32::from_le_bytes(v.try_into().unwrap()).is_finite())
            {
                return Err(Error::Invalid("STL attributes or coordinate"));
            }
        }
        Ok(Self {
            source,
            count,
            limits,
        })
    }
    pub fn count(&self) -> u32 {
        self.count
    }
    /// Align to complete triangles. Header is a separate chunk.
    pub fn boundaries(&self, records: u32, block: usize) -> Result<Vec<u64>> {
        let n = (records as usize).min(block / RECORD);
        if n == 0 || block < HEADER {
            return Err(Error::Limit("STL block"));
        }
        boundaries(
            self.source.len(),
            (HEADER..self.source.len()).step_by(n * RECORD),
            block,
            self.limits.max_parts,
        )
    }
    /// The result renumbers the selection and omits the original header. Coordinates are exact.
    /// No watertightness, topology, dimensional or manufacturing claim follows from this.
    pub fn triangles(&self, range: Range<u32>) -> Result<DrawingView<'a>> {
        if range.is_empty() || range.end > self.count {
            return Err(Error::Invalid("triangle range"));
        }
        let offset = HEADER + range.start as usize * RECORD;
        let n = (range.end - range.start) as usize * RECORD;
        self.limits.check_output(HEADER + n)?;
        if self.limits.max_parts < 2 {
            return Err(Error::Limit("mesh pieces"));
        }
        let mut target = Vec::new();
        target
            .try_reserve_exact(HEADER + n)
            .map_err(|_| Error::Allocation)?;
        target.resize(80, 0);
        target.extend_from_slice(&(range.end - range.start).to_le_bytes());
        target.extend_from_slice(&self.source[offset..offset + n]);
        let key = [range.start.to_le_bytes(), range.end.to_le_bytes()].concat();
        let spec = ViewSpec::new(
            ViewKind::DRAWING,
            Fidelity::Derived,
            &key,
            b"stl-triangles-v1",
        );
        Ok(DrawingView {
            source: self.source,
            target,
            matches: vec![Shared {
                source: offset,
                target: HEADER,
                len: n,
            }],
            spec,
            limits: self.limits,
        })
    }
}

mod facets;
pub use facets::{FACETS, FacetDelta};

mod dxf;
pub use dxf::Dxf;
