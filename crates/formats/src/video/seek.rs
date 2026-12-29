use super::{Movie, Track};
use crate::{Error, Result};
use custom_compression::Identity;
use std::{ops::Range, time::Duration};

/// Detach navigation metadata from the in-memory media once, at ingestion.
/// Keep with the matching approved view pin. A different output requires a new index.
pub struct PlaybackIndex {
    id: Identity,
    video: Track,
    audio: Option<Track>,
    restart: Vec<usize>,
    prefix: Range<u64>,
    index: Option<Range<u64>>,
}

/// Initialization bytes and a continuous span that covers a video restart through
/// the target packet, with preceding audio when available. Decode in sample order
/// and drain delayed frames. These are file ranges, not an independent movie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeekWindow {
    pub prefix: Range<u64>,
    pub index: Option<Range<u64>>,
    pub data: Range<u64>,
    pub pts: i64,
    pub restart: usize,
    pub target: usize,
}
impl SeekWindow {
    /// Include initialization for a cold decoder. A warm decoder may retain the index.
    pub fn ranges(&self, cold: bool) -> impl Iterator<Item = Range<u64>> + '_ {
        cold.then(|| self.prefix.clone())
            .into_iter()
            .chain(self.index.iter().filter(move |_| cold).cloned())
            .chain([self.data.clone()])
    }
}

impl Movie<'_> {
    pub fn into_index(self) -> PlaybackIndex {
        let restart = self.video.restarts().collect();
        let index = (!self.front_indexed()).then_some(self.moov.start as u64..self.moov.end as u64);
        PlaybackIndex {
            id: Identity::of(self.source),
            video: self.video,
            audio: self.audio,
            restart,
            prefix: 0..self.mdat.payload as u64,
            index,
        }
    }
}

impl PlaybackIndex {
    pub(super) fn front(
        id: Identity,
        mut video: Track,
        mut audio: Option<Track>,
        media: usize,
        delta: usize,
    ) -> Result<Self> {
        let shift = |at: usize| {
            at.checked_add(delta)
                .filter(|&n| n as u64 <= id.len)
                .ok_or(Error::Invalid("MP4 shifted offset"))
        };
        if delta != 0 {
            for track in std::iter::once(&mut video).chain(audio.iter_mut()) {
                for sample in &mut track.samples {
                    sample.range = shift(sample.range.start)?..shift(sample.range.end)?;
                }
            }
        }
        let mut restart = Vec::new();
        restart
            .try_reserve_exact(video.samples.iter().filter(|s| s.sync).count())
            .map_err(|_| Error::Allocation)?;
        restart.extend(video.restarts());
        Ok(Self {
            id,
            video,
            audio,
            restart,
            prefix: 0..shift(media)? as u64,
            index: None,
        })
    }

    /// The index itself and the allocated capacity of all owned buffers,
    /// including sample tables, presentation order and restart positions.
    /// Excludes allocator overhead, media, player state and initialization bytes.
    pub fn capacity_bytes(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.restart.capacity().saturating_mul(size_of::<usize>()))
            .saturating_add(self.video.heap_bytes())
            .saturating_add(self.audio.as_ref().map_or(0, Track::heap_bytes))
    }

    pub fn identity(&self) -> Identity {
        self.id
    }
    pub fn video(&self) -> &Track {
        &self.video
    }
    pub fn audio(&self) -> Option<&Track> {
        self.audio.as_ref()
    }
    pub fn seek(&self, time: Duration) -> Result<SeekWindow> {
        let v = &self.video;
        let (target, _) = v.lookup(time)?;
        let sample = &v.samples[target];
        let restart = self.restart[self.restart.partition_point(|&i| i <= target) - 1];
        let first = &v.samples[restart];
        let span = v.packet_span(self.audio.as_ref(), first, sample);
        Ok(SeekWindow {
            prefix: self.prefix.clone(),
            index: self.index.clone(),
            data: span.start as u64..span.end as u64,
            pts: sample.pts,
            restart,
            target,
        })
    }
}

impl Track {
    fn heap_bytes(&self) -> usize {
        let extra = match &self.description {
            super::Description::Audio(data) => data.capacity(),
            super::Description::Video(_) => 0,
        };
        self.samples
            .capacity()
            .saturating_mul(size_of::<super::Sample>())
            .saturating_add(
                self.presentation
                    .capacity()
                    .saturating_mul(size_of::<usize>()),
            )
            .saturating_add(extra)
    }

    fn restarts(&self) -> impl Iterator<Item = usize> {
        self.samples
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.sync.then_some(i))
    }

    /// Audio starts at or before zero and has no gaps. At the end of the
    /// last sample, even the lead-in packets are no longer needed.
    pub(super) fn has_audio_at(&self, audio: &Track, first: &super::Sample) -> bool {
        audio.samples.last().is_some_and(|last| {
            (i128::from(last.pts) + i128::from(last.duration)) * i128::from(self.timescale)
                > i128::from(first.pts) * i128::from(audio.timescale)
        })
    }
    pub(super) fn packet_span(
        &self,
        audio: Option<&Track>,
        first: &super::Sample,
        sample: &super::Sample,
    ) -> Range<usize> {
        let mut start = first.range.start;
        let mut tail = sample.range.end;
        if let Some(track) = audio
            && self.has_audio_at(track, first)
        {
            let time = |n: i64| i128::from(n) * i128::from(self.timescale);
            let begin_tick = i128::from(first.pts) * i128::from(track.timescale);
            let end_tick = (i128::from(sample.pts) + i128::from(sample.duration))
                * i128::from(track.timescale);
            let at = track.samples.partition_point(|s| time(s.pts) <= begin_tick);
            let last = track.samples.partition_point(|s| time(s.pts) < end_tick);
            let begin = at.saturating_sub(2);
            if begin < last {
                start = start.min(track.samples[begin].range.start);
                tail = tail.max(track.samples[last - 1].range.end);
            }
        }
        start..tail
    }

    pub(super) fn lookup(&self, time: Duration) -> Result<(usize, i64)> {
        let v = self;
        let tick = i64::try_from(time.as_nanos() * u128::from(v.timescale) / 1_000_000_000)
            .map_err(|_| Error::Invalid("video time"))?;
        let pos = v
            .presentation
            .partition_point(|&i| v.samples[i].pts <= tick);
        let target = v.presentation[pos.checked_sub(1).ok_or(Error::Invalid("video time"))?];
        let sample = &v.samples[target];
        let end = sample
            .pts
            .checked_add(i64::from(sample.duration))
            .ok_or(Error::Limit("video time"))?;
        if tick >= end {
            return Err(Error::Invalid("video time"));
        }
        Ok((target, end))
    }
}
