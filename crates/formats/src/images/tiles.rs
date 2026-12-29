//! A trusted, bounded index of optional tiles. No implicit background preparation.
use super::*;
use custom_compression::library::{Access, ViewPin};
use std::collections::BTreeMap;

/// Keep in a protected host catalog. The host owns approval, eviction and persistence.
/// Only publish a tile pin when its full rectangle and all its channels may be released.
pub struct TileGrid {
    pin: Pin,
    size: (u32, u32),
    edge: u32,
    limits: FormatLimits,
    entries: BTreeMap<(u32, u32), ViewPin>,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct TileBuild {
    pub created: usize,
    pub hits: usize,
    pub added_bytes: u64,
}
pub struct TileRead {
    pub view: ImageView,
    pub tiles: usize,
    pub backing_bytes: u64,
    pub decoded_pixels: u64,
}

impl TileGrid {
    pub fn new(pin: Pin, size: (u32, u32), edge: u32, limits: FormatLimits) -> Result<Self> {
        area(size, limits)?;
        if edge == 0 || edge > 65535 || limits.max_parts == 0 {
            return Err(Error::Limit("tile grid"));
        }
        Ok(Self {
            pin,
            size,
            edge,
            limits,
            entries: BTreeMap::new(),
        })
    }

    /// Reopen a trusted set of pins. Check source, placement, version, duplicates and budgets.
    pub fn open(
        pin: Pin,
        size: (u32, u32),
        edge: u32,
        limits: FormatLimits,
        entries: impl IntoIterator<Item = (Rect, ViewPin)>,
    ) -> Result<Self> {
        let mut grid = Self::new(pin, size, edge, limits)?;
        for (r, view) in entries {
            if grid.entries.len() >= limits.max_parts {
                return Err(Error::Limit("tile entries"));
            }
            r.check(size)?;
            let pos = (r.x, r.y);
            if !r.x.is_multiple_of(edge)
                || !r.y.is_multiple_of(edge)
                || r != grid.rect(pos)
                || view.source != pin
                || view.spec
                    != ViewSpec::new(ViewKind::TILE, Fidelity::ExactPixels, &r.key(), PRODUCER)
                || view.output.len == 0
                || view.output.len > limits.max_input_bytes.min(limits.max_output_bytes) as u64
                || grid.entries.insert(pos, view).is_some()
            {
                return Err(Error::Invalid("tile index"));
            }
        }
        Ok(grid)
    }

    pub fn entries(&self) -> impl ExactSizeIterator<Item = (Rect, ViewPin)> + '_ {
        self.entries
            .iter()
            .map(|(&pos, &view)| (self.rect(pos), view))
    }
    fn rect(&self, (x, y): (u32, u32)) -> Rect {
        Rect::new(
            x,
            y,
            self.edge.min(self.size.0 - x),
            self.edge.min(self.size.1 - y),
        )
    }
    fn positions(&self, r: Rect) -> Result<Vec<(u32, u32)>> {
        r.check(self.size)?;
        let cols = r.x / self.edge..(r.x + r.width).div_ceil(self.edge);
        let rows = r.y / self.edge..(r.y + r.height).div_ceil(self.edge);
        let count = cols
            .len()
            .checked_mul(rows.len())
            .filter(|&n| n <= self.limits.max_parts)
            .ok_or(Error::Limit("intersecting tiles"))?;
        let mut result = Vec::new();
        result
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation)?;
        for j in rows {
            for i in cols.clone() {
                result.push((i * self.edge, j * self.edge));
            }
        }
        Ok(result)
    }
    /// Remove index entries. Release the corresponding host roots before collection.
    pub fn evict(&mut self, r: Rect) -> Result<Vec<ViewPin>> {
        let positions = self.positions(r)?;
        Ok(positions
            .into_iter()
            .filter_map(|p| self.entries.remove(&p))
            .collect())
    }

    /// Privileged ingestion path. Hits require no original read. Misses decode the source once.
    /// Failed batches leave no partial index update. Unreferenced store objects can remain.
    pub fn ensure<S: Store>(
        &mut self,
        library: &mut Library<S>,
        r: Rect,
        authorize: &Authorize<'_>,
    ) -> Result<TileBuild> {
        let check = || {
            if authorize(self.pin.revision, Access::Prepare)
                && authorize(self.pin.revision, Access::Original)
            {
                Ok(())
            } else {
                Err(Error::Denied)
            }
        };
        check()?;
        let mut positions = self.positions(r)?;
        let count = positions.len();
        let allowed = self.limits.max_input_bytes as u64;
        let mut encoded = positions
            .iter()
            .filter_map(|p| self.entries.get(p))
            .try_fold(0u64, |n, p| {
                n.checked_add(p.output.len)
                    .filter(|&v| v <= allowed)
                    .ok_or(Error::Limit("tile aggregate"))
            })?;
        positions.retain(|p| !self.entries.contains_key(p));
        let mut build = TileBuild {
            hits: count - positions.len(),
            created: positions.len(),
            added_bytes: 0,
        };
        if positions.is_empty() {
            return Ok(build);
        }
        if positions.len() > self.limits.max_parts - self.entries.len()
            || self.pin.original.len > self.limits.max_input_bytes as u64
        {
            return Err(Error::Limit("tile preparation"));
        }
        let source = library.reader(self.pin, authorize).restore()?;
        let image = Raster::decode(source.as_ref(), self.limits)?;
        if image.size() != self.size {
            return Err(Error::Integrity);
        }
        let mut pending = Vec::new();
        pending
            .try_reserve_exact(positions.len())
            .map_err(|_| Error::Allocation)?;
        let mut size = 0usize;
        for pos in positions {
            check()?;
            let tile = image.crop(self.rect(pos), ViewKind::TILE)?;
            encoded = encoded
                .checked_add(tile.png().len() as u64)
                .filter(|&v| v <= allowed)
                .ok_or(Error::Limit("tile aggregate"))?;
            size = size
                .checked_add(tile.png().len())
                .ok_or(Error::Limit("batch"))?;
            self.limits.check_output(size)?;
            let stored = tile.prepare(library, self.pin, authorize)?;
            build.added_bytes = build
                .added_bytes
                .checked_add(stored.added_bytes)
                .ok_or(Error::Limit("tile storage"))?;
            pending.push((pos, stored.pin));
        }
        check()?;
        self.entries.extend(pending);
        Ok(build)
    }

    /// Reads only approved tiles. A crop-only user must instead receive a separately authorized
    /// region prepared by a trusted server, never a collection of covering tiles.
    pub fn read<S: Store>(
        &self,
        library: &Library<S>,
        r: Rect,
        authorize: &Authorize<'_>,
    ) -> Result<TileRead> {
        let positions = self.positions(r)?;
        let check = || {
            let mut total = 0u64;
            for pos in &positions {
                let view = self.entries.get(pos).ok_or(Error::Missing)?;
                if !authorize(self.pin.revision, Access::View(view.recipe)) {
                    return Err(Error::Denied);
                }
                total = total
                    .checked_add(view.output.len)
                    .filter(|&s| s <= self.limits.max_input_bytes as u64)
                    .ok_or(Error::Limit("tile aggregate"))?;
            }
            Ok(())
        };
        check()?;
        let mut canvas = RgbaImage::new(r.width, r.height);
        let reader = library.reader(self.pin, authorize);
        let mut backing = 0u64;
        let mut pixels = 0u64;
        for &pos in &positions {
            let t = self.rect(pos);
            let result = reader.view(self.entries[&pos])?;
            for n in [
                result.stats.stored_bytes,
                result.stats.metadata_bytes,
                result.stats.dependency_bytes,
            ] {
                backing = backing.checked_add(n).ok_or(Error::Limit("tile backing"))?;
            }
            let mut limits = self.limits;
            limits.max_pixels = u64::from(t.width) * u64::from(t.height);
            let tile = Raster::decode(result.as_ref(), limits)?;
            if tile.size() != (t.width, t.height) {
                return Err(Error::Integrity);
            }
            pixels += limits.max_pixels;
            let left = r.x.max(t.x);
            let top = r.y.max(t.y);
            let w = (r.x + r.width).min(t.x + t.width) - left;
            let h = (r.y + r.height).min(t.y + t.height) - top;
            let region = image::imageops::crop_imm(&tile.pixels, left - t.x, top - t.y, w, h);
            image::imageops::replace(
                &mut canvas,
                &*region,
                i64::from(left - r.x),
                i64::from(top - r.y),
            );
        }
        let output = png(&canvas, self.limits)?;
        check()?;
        let view = ImageView {
            source: self.pin.original,
            size: canvas.dimensions(),
            png: output,
            spec: ViewSpec::new(ViewKind::REGION, Fidelity::ExactPixels, &r.key(), PRODUCER),
        };
        Ok(TileRead {
            view,
            tiles: positions.len(),
            backing_bytes: backing,
            decoded_pixels: pixels,
        })
    }
}
