//! Reuse unchanged bytes of the movie box when relocation is necessary.
use super::super::Offsets;
use super::FileMovie;
use crate::{Error, Result, boundaries};
use custom_compression::{
    Identity,
    library::{Piece, Pin},
};
use std::ops::Range;

/// The bytes of the approved playback output are identical across
/// strategies. Choose the strategy before asking for retention boundaries.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IndexStorage {
    /// Keep the entire relocated movie box together for quick startup.
    #[default]
    Whole,
    /// Reuse the original metadata surrounding the shifted chunk offsets.
    /// More pieces can increase access costs on a cold start.
    OffsetTables,
}

impl Offsets {
    pub(super) fn span(&self) -> Range<usize> {
        // The complete row array was checked against the enclosing box.
        self.start..self.start + self.width * self.count
    }
}

fn merge(
    left: impl Iterator<Item = usize>,
    right: impl Iterator<Item = usize>,
) -> impl Iterator<Item = usize> {
    let mut left = left.peekable();
    let mut right = right.peekable();
    std::iter::from_fn(move || match (left.peek(), right.peek()) {
        (Some(x), Some(y)) if x <= y => left.next(),
        (_, Some(_)) => right.next(),
        _ => left.next(),
    })
}

impl FileMovie {
    /// Set both the index alignment and the shape of the new playback recipe.
    /// If the original is already front-indexed it needs no new literals.
    pub fn with_index_storage(mut self, storage: IndexStorage) -> Self {
        self.storage = storage;
        self
    }

    fn tables(&self) -> impl Iterator<Item = Range<usize>> {
        let first = self.video.offsets.span();
        let second = self.audio.as_ref().map(|a| a.offsets.span());
        let (a, b) = match second {
            Some(other) if other.start < first.start => (other, Some(first)),
            s => (first, s),
        };
        std::iter::once(a).chain(b)
    }

    /// Producer-only original byte spans of the local offset entries, in
    /// ascending order. Each table consists of four- or eight-byte entries.
    pub fn offset_tables(&self) -> impl Iterator<Item = Range<u64>> {
        self.tables().map(|r| r.start as u64..r.end as u64)
    }

    /// Split the original at restart points and the media payload edges.
    /// With [IndexStorage::OffsetTables], isolate the offset tables too.
    /// Use a block size divisible by four for four-byte lane transforms.
    pub fn boundaries(&self, block: usize, max_chunks: usize) -> Result<Vec<u64>> {
        self.boundaries_for(self.video.media_ends(self.layout.mdat), block, max_chunks)
    }

    /// Isolate the complete first-frame window of every restart, including
    /// any audio lead-in. Split long spans between them at the block limit.
    /// Useful for frequent jumps to restart points without requiring small
    /// blocks for the entire movie. Overlapping windows share chunks.
    pub fn restart_boundaries(&self, block: usize, max_chunks: usize) -> Result<Vec<u64>> {
        // Physical audio can follow all video packets, even when the
        // audio track ends early. The first video-only window can end
        // *before* an earlier window that included audio.
        let samples = &self.video.samples;
        let cutoff = self.audio.as_ref().map_or(0, |audio| {
            samples
                .iter()
                .position(|s| s.sync && !self.video.has_audio_at(audio, s))
                .unwrap_or(samples.len())
        });
        let (with_audio, silent) = samples.split_at(cutoff);
        let spans = || {
            with_audio
                .iter()
                .filter(|s| s.sync)
                .map(|s| self.video.packet_span(self.audio.as_ref(), s, s))
        };
        let sound = merge(spans().map(|r| r.start), spans().map(|r| r.end));
        let video = silent
            .iter()
            .filter(|s| s.sync)
            .flat_map(|s| [s.range.start, s.range.end]);
        let points = merge(sound, video);
        let media = self.layout.media();
        self.boundaries_for(
            [media.start].into_iter().chain(points).chain([media.end]),
            block,
            max_chunks,
        )
    }

    fn boundaries_for(
        &self,
        media: impl Iterator<Item = usize>,
        block: usize,
        max_chunks: usize,
    ) -> Result<Vec<u64>> {
        let tables = self
            .tables()
            .filter(|_| self.storage == IndexStorage::OffsetTables)
            .flat_map(|r| [r.start, r.end]);
        let len = self.source.len as usize;
        if self.front_indexed() {
            boundaries(len, tables.chain(media), block, max_chunks)
        } else {
            boundaries(len, media.chain(tables), block, max_chunks)
        }
    }

    pub(super) fn pieces(&self, source: Pin, approved: Identity) -> Result<Vec<Piece<'_>>> {
        if source.original != self.source || approved != self.playback {
            return Err(Error::Integrity);
        }
        if self.front_indexed() {
            return Ok(vec![Piece::Source(0..self.source.len)]);
        }
        let first = self.layout.ftyp.end as u64;
        let movie = self.layout.moov;
        let mut pieces = Vec::new();
        pieces.try_reserve_exact(7).map_err(|_| Error::Allocation)?;
        pieces.push(Piece::Source(0..first));
        match self.storage {
            IndexStorage::Whole => pieces.push(Piece::Literal(&self.relocated)),
            IndexStorage::OffsetTables => {
                let mut at = movie.start;
                for span in self.tables() {
                    if span.start < at || span.end > movie.end {
                        return Err(Error::Invalid("MP4 offset table order"));
                    }
                    if span.start > at {
                        pieces.push(Piece::Source(at as u64..span.start as u64));
                    }
                    let table = &self.relocated[span.start - movie.start..span.end - movie.start];
                    pieces.push(Piece::Literal(table));
                    at = span.end;
                }
                if at < movie.end {
                    pieces.push(Piece::Source(at as u64..movie.end as u64));
                }
            }
        }
        pieces.push(Piece::Source(first..movie.start as u64));
        Ok(pieces)
    }
}
