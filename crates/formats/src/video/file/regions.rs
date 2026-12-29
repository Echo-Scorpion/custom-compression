//! Map trusted MP4 table locations to complete, portable byte transforms.
use super::FileMovie;
use crate::{Error, Result};
use custom_compression::{
    Identity, StreamOptions, TransformId as T,
    library::{Authorize, Library, LiteralPlan, Pin, Prepared, RegionMap, Store},
};

/// Per-table preprocessing of original metadata and relocated literals.
/// Use NONE, SHUFFLE32, DELTA32 or PACK32. These are reversible byte
/// processing hints over four-byte words, including both halves of co64.
/// They do not change the MP4 byte order or interpret its timestamps.
#[derive(Clone, Copy, Debug)]
pub struct IndexTransforms {
    /// Chunk offsets in stco or co64.
    pub offsets: T,
    /// Explicit per-sample sizes in stsz.
    pub sizes: T,
    /// Sample mapping, time, composition and sync entries.
    pub runs: T,
}

impl Default for IndexTransforms {
    fn default() -> Self {
        Self {
            offsets: T::DELTA32,
            sizes: T::SHUFFLE32,
            runs: T::NONE,
        }
    }
}

impl FileMovie {
    /// Producer map for [Library::retain_planned]. Use a separate block
    /// policy for the coded payload if its cost would outweigh any savings.
    pub fn original_regions(&self, transforms: IndexTransforms) -> Result<RegionMap> {
        self.regions(transforms, self.layout.moov.start)
    }

    fn regions(&self, transforms: IndexTransforms, destination: usize) -> Result<RegionMap> {
        if [transforms.offsets, transforms.sizes, transforms.runs]
            .into_iter()
            .any(|t| !matches!(t, T::NONE | T::DELTA32 | T::SHUFFLE32 | T::PACK32))
        {
            return Err(Error::Invalid("MP4 table transform"));
        }
        let movie = self.layout.moov;
        let mut fields = Vec::new();
        for track in std::iter::once(&self.video).chain(self.audio.as_ref()) {
            let ranges = [
                (track.offsets.span(), transforms.offsets),
                (track.tables.sizes.clone(), transforms.sizes),
            ];
            let runs = track
                .tables
                .runs
                .iter()
                .cloned()
                .map(|r| (r, transforms.runs));
            for (range, method) in ranges.into_iter().chain(runs) {
                if method == T::NONE || range.is_empty() {
                    continue;
                }
                if range.start < movie.start || range.end > movie.end || destination > movie.start {
                    return Err(Error::Invalid("MP4 table bounds"));
                }
                let start = destination + (range.start - movie.start);
                let end = destination + (range.end - movie.start);
                fields.try_reserve(1).map_err(|_| Error::Allocation)?;
                fields.push((start as u64..end as u64, method));
            }
        }
        fields.sort_unstable_by_key(|(r, _)| r.start);
        RegionMap::new(self.source.len, fields)
    }

    /// Keep the chosen recipe layout while transforming the table regions
    /// inside each literal block. Use plain outer encoding options with
    /// no dictionary. An already front-indexed source has no new literals.
    pub fn prepare_grouped<S: Store>(
        &self,
        lib: &mut Library<S>,
        source: Pin,
        approved: Identity,
        options: StreamOptions,
        transforms: IndexTransforms,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        let pieces = self.pieces(source, approved)?;
        if options.encoding.transform != T::NONE || options.encoding.dictionary.is_some() {
            return Err(Error::Invalid("MP4 literal options"));
        }
        let fields = self.regions(transforms, self.layout.ftyp.end)?;
        lib.prepare_view_planned(
            source,
            super::super::playback_spec(self.dimensions().1),
            approved,
            &pieces,
            LiteralPlan {
                block_size: options.block_size,
                choose: &mut |chunk| fields.plan(&chunk, options.encoding),
            },
            authorize,
        )
    }
}
