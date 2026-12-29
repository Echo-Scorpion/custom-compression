//! Progressive AVC MP4 navigation. One video, optional AAC, self-contained contiguous media.
//! A seek is an access optimization for a fully approved playback view, not a redaction boundary.
mod aac;
mod file;
pub use file::{FileMovie, IndexStorage, IndexTransforms, MovieLimits, MovieStats};
mod atoms;
mod packets;
mod tables;
use crate::{Error, FormatLimits, Result};
use atoms::{Atom, Budget, Header, list, one, word};
use packets::Packets;
use std::ops::Range;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Sample {
    pub range: Range<usize>,
    pub pts: i64,
    pub dts: i64,
    pub duration: u32,
    pub sync: bool,
}
struct Offsets {
    start: usize,
    width: usize,
    count: usize,
}
#[derive(PartialEq, Eq)]
enum Description {
    Video((u16, u16)),
    Audio(Vec<u8>),
}
impl Description {
    fn dimensions(&self) -> Option<(u16, u16)> {
        match self {
            Self::Video(size) => Some(*size),
            Self::Audio(_) => None,
        }
    }
}
pub struct Track {
    timescale: u32,
    movie_ticks: u64,
    samples: Vec<Sample>,
    description: Description,
    offsets: Offsets,
    tables: tables::SampleTables,
    presentation: Vec<usize>,
}
impl Track {
    pub fn timescale(&self) -> u32 {
        self.timescale
    }
    /// Samples in decode order. Timestamps are in track ticks relative to the edit.
    pub fn samples(&self) -> &[Sample] {
        &self.samples
    }
    fn media_ends(&self, mdat: Header) -> impl Iterator<Item = usize> {
        let offsets = self
            .samples
            .iter()
            .filter(|s| s.sync)
            .map(|s| s.range.start);
        [mdat.payload].into_iter().chain(offsets).chain([mdat.end])
    }
    pub fn presentation_order(&self) -> &[usize] {
        &self.presentation
    }
}

pub struct Movie<'a> {
    source: &'a [u8],
    moov: Header,
    ftyp: Header,
    mdat: Header,
    video: Track,
    audio: Option<Track>,
    limits: FormatLimits,
}

struct Layout {
    ftyp: Header,
    moov: Header,
    mdat: Header,
}

impl Layout {
    fn read(headers: impl IntoIterator<Item = Header>, len: usize) -> Result<Self> {
        let (mut first, mut index, mut data) = (None, None, None);
        for header in headers {
            let slot = match &header.kind {
                b"ftyp" => &mut first,
                b"moov" => &mut index,
                b"mdat" => &mut data,
                b"free" => continue,
                _ => return Err(Error::Invalid("unsupported MP4 layout")),
            };
            if slot.replace(header).is_some() {
                return Err(Error::Invalid("duplicate MP4 box"));
            }
        }
        let ftyp = first.ok_or(Error::Invalid("missing MP4 file type"))?;
        let moov = index.ok_or(Error::Invalid("missing MP4 movie"))?;
        let mdat = data.ok_or(Error::Invalid("missing MP4 media"))?;
        let brands = ftyp.end - ftyp.payload;
        if ftyp.start != 0
            || brands < 8
            || !brands.is_multiple_of(4)
            || (moov.start != ftyp.end && moov.end != len)
            || mdat.payload == mdat.end
        {
            return Err(Error::Invalid("unsupported MP4 layout"));
        }
        Ok(Self { ftyp, moov, mdat })
    }

    fn media(&self) -> Range<usize> {
        self.mdat.payload..self.mdat.end
    }
}

fn tracks(
    moov: Atom<'_>,
    media: Range<usize>,
    budget: &mut Budget,
    max_pixels: u64,
) -> Result<(Track, Option<Track>)> {
    let children = moov.children(budget, &[b"mvhd", b"trak", b"udta"])?;
    let movie = tables::clock(one(&children, b"mvhd")?)?;
    let (mut v, mut a) = (None, None);
    let mut previous_id = 0;
    for &atom in children.iter().filter(|b| &b.header.kind == b"trak") {
        let (id, track) = tables::read(atom, media.clone(), budget, movie)?;
        // At most two tracks are accepted, one of each kind.
        if id == 0 || id == previous_id {
            return Err(Error::Invalid("MP4 track identifier"));
        }
        previous_id = id;
        let slot = if track.description.dimensions().is_some() {
            &mut v
        } else {
            &mut a
        };
        if slot.replace(track).is_some() {
            return Err(Error::Invalid("duplicate media track"));
        }
    }
    let video = v.ok_or(Error::Invalid("missing video"))?;
    let longest = a.as_ref().map_or(video.movie_ticks, |audio| {
        audio.movie_ticks.max(video.movie_ticks)
    });
    if movie.1.abs_diff(longest) > 1 {
        return Err(Error::Invalid("MP4 movie duration"));
    }
    let (w, h) = video.description.dimensions().unwrap();
    if u64::from(w) * u64::from(h) > max_pixels {
        return Err(Error::Limit("video area"));
    }

    let audio = a.as_ref().map_or(&[][..], |t| t.samples.as_slice());
    coverage(media, &video.samples, audio)?;
    Ok((video, a))
}

// Each track is already strictly ordered by byte offset. Check the merge
// directly without another table of sample references.
fn coverage(media: Range<usize>, mut video: &[Sample], mut audio: &[Sample]) -> Result<()> {
    let mut end = media.start;
    while !video.is_empty() || !audio.is_empty() {
        let sample = if video.first().is_some_and(|s| s.range.start == end) {
            video.split_off_first()
        } else {
            audio.split_off_first()
        };
        let sample = sample
            .filter(|s| s.range.start == end)
            .ok_or(Error::Invalid("MP4 packet coverage"))?;
        end = sample.range.end;
    }
    if end != media.end {
        return Err(Error::Invalid("unused media"));
    }
    Ok(())
}

impl<'a> Movie<'a> {
    pub fn open(source: &'a [u8], limits: FormatLimits) -> Result<Self> {
        limits.check_input(source)?;
        let mut budget = Budget {
            atoms: limits.max_parts,
            samples: limits.max_parts,
            aux: limits.max_decoded_bytes,
        };
        let top = list(source, 0, &mut budget)?;
        let layout = Layout::read(top.iter().map(|b| b.header), source.len())?;
        let (video, a) = tracks(
            one(&top, b"moov")?,
            layout.media(),
            &mut budget,
            limits.max_pixels,
        )?;
        let Layout { ftyp, mdat, moov } = layout;
        let mut packets = Packets::new(&video.samples, mdat.payload, usize::MAX);
        packets.push(&source[mdat.payload..mdat.end])?;
        packets.finish()?;
        Ok(Self {
            source,
            moov,
            ftyp,
            mdat,
            video,
            audio: a,
            limits,
        })
    }
    pub fn video(&self) -> &Track {
        &self.video
    }
    pub fn audio(&self) -> Option<&Track> {
        self.audio.as_ref()
    }
    pub fn dimensions(&self) -> (u16, u16) {
        self.video.description.dimensions().unwrap()
    }
    pub fn front_indexed(&self) -> bool {
        self.moov.start < self.mdat.start
    }
}

use crate::{GeneratedView, Shared, boundaries};
use custom_compression::library::{Fidelity, ViewKind, ViewSpec};

fn playback_spec(height: u16) -> ViewSpec {
    ViewSpec::new(
        ViewKind::PLAYBACK,
        Fidelity::OriginalStreams,
        b"mp4-front-all-tracks-and-metadata",
        b"mp4-relocate-v1",
    )
    .with_quality(u32::from(height))
}

impl Offsets {
    fn relocate(&self, moov: Header, out: &mut [u8]) -> Result<()> {
        let delta = moov.end - moov.start;
        for i in 0..self.count {
            let pos = self.start - moov.start + i * self.width;
            let entry = out
                .get_mut(pos..pos + self.width)
                .ok_or(Error::Invalid("MP4 relocation"))?;
            if self.width == 4 {
                let old = word(entry, 0)?;
                let shift = u32::try_from(delta).map_err(|_| Error::Limit("MP4 chunk offset"))?;
                entry.copy_from_slice(
                    &old.checked_add(shift)
                        .ok_or(Error::Limit("MP4 stco overflow"))?
                        .to_be_bytes(),
                );
            } else {
                let old = atoms::long(entry, 0)?;
                entry.copy_from_slice(
                    &old.checked_add(delta as u64)
                        .ok_or(Error::Limit("MP4 co64 overflow"))?
                        .to_be_bytes(),
                );
            }
        }
        Ok(())
    }
}
impl<'a> Movie<'a> {
    /// Keep index and media separate. Align additional boundaries with restart points.
    pub fn boundaries(&self, block: usize) -> Result<Vec<u64>> {
        boundaries(
            self.source.len(),
            self.video.media_ends(self.mdat),
            block,
            self.limits.max_parts,
        )
    }
    /// Move only a final movie box. Update every local chunk reference and keep all tracks,
    /// metadata and media. For a restricted audience authorize a separately approved proxy.
    pub fn fast_start(&self) -> Result<GeneratedView<'a>> {
        let n = self.source.len();
        self.limits.check_output(n)?;
        let mut target = Vec::new();
        target.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
        let matches = if self.front_indexed() {
            target.extend_from_slice(self.source);
            vec![Shared {
                source: 0,
                target: 0,
                len: n,
            }]
        } else {
            let first = self.ftyp.end;
            target.extend_from_slice(&self.source[..first]);
            target.extend_from_slice(&self.source[self.moov.start..]);
            for track in std::iter::once(&self.video).chain(self.audio.iter()) {
                track.offsets.relocate(self.moov, &mut target[first..])?;
            }
            let pos = target.len();
            target.extend_from_slice(&self.source[first..self.moov.start]);
            vec![
                Shared {
                    source: 0,
                    target: 0,
                    len: first,
                },
                Shared {
                    source: first,
                    target: pos,
                    len: n - pos,
                },
            ]
        };
        let spec = playback_spec(self.dimensions().1);
        Ok(GeneratedView {
            source: self.source,
            target,
            matches,
            spec,
            limits: self.limits,
        })
    }
}

mod seek;
pub use seek::{PlaybackIndex, SeekWindow};

fn same_time(a: &Sample, x: u32, b: &Sample, y: u32) -> bool {
    i128::from(a.pts) * i128::from(y) == i128::from(b.pts) * i128::from(x)
        && u64::from(a.duration) * u64::from(y) == u64::from(b.duration) * u64::from(x)
}

impl<'a> Movie<'a> {
    /// Accept an independently approved viewing copy. Check every presentation time,
    /// aspect ratio and audio packet. The host must establish visual correspondence
    /// and task-specific legibility before granting access.
    pub fn preview(
        &self,
        bytes: &[u8],
        approved: custom_compression::Identity,
        producer: &[u8],
    ) -> Result<GeneratedView<'a>> {
        self.limits.check_output(bytes.len())?;
        approved.verify(bytes)?;
        let other = Movie::open(bytes, self.limits)?;
        let (w, h) = self.dimensions();
        let (tw, th) = other.dimensions();
        if producer.is_empty()
            || producer.len() > 4096
            || !other.front_indexed()
            || tw > w
            || th > h
            || u32::from(w) * u32::from(th) != u32::from(tw) * u32::from(h)
            || self.video.samples.len() != other.video.samples.len()
        {
            return Err(Error::Invalid("video preview shape"));
        }
        let (v, p) = (&self.video, &other.video);
        for (&i, &j) in v.presentation.iter().zip(&p.presentation) {
            if !same_time(&v.samples[i], v.timescale, &p.samples[j], p.timescale) {
                return Err(Error::Invalid("video preview times"));
            }
        }
        match (&self.audio, &other.audio) {
            (None, None) => {}
            (Some(a), Some(b))
                if a.samples.len() == b.samples.len() && a.description == b.description =>
            {
                for (x, y) in a.samples.iter().zip(&b.samples) {
                    if !same_time(x, a.timescale, y, b.timescale)
                        || self.source[x.range.clone()] != bytes[y.range.clone()]
                    {
                        return Err(Error::Invalid("preview audio mismatch"));
                    }
                }
            }
            _ => return Err(Error::Invalid("preview track mismatch")),
        }
        let spec = ViewSpec::new(
            ViewKind::PLAYBACK,
            Fidelity::Preview,
            b"mp4-viewing-copy-v1",
            producer,
        )
        .with_quality(u32::from(th));
        let mut target = Vec::new();
        target
            .try_reserve_exact(bytes.len())
            .map_err(|_| Error::Allocation)?;
        target.extend_from_slice(bytes);
        Ok(GeneratedView {
            source: self.source,
            target,
            matches: Vec::new(),
            spec,
            limits: self.limits,
        })
    }
}

#[cfg(feature = "images")]
impl<'a> Movie<'a> {
    /// Bind an approved poster to the source frame. The trusted producer supplies its pixels.
    pub fn poster(
        &self,
        time: std::time::Duration,
        bytes: &[u8],
        approved: custom_compression::Identity,
        producer: &[u8],
    ) -> Result<GeneratedView<'a>> {
        self.limits.check_output(bytes.len())?;
        let (frame, _) = self.video.lookup(time)?;
        approved.verify(bytes)?;
        if producer.is_empty() || producer.len() > 4096 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        {
            return Err(Error::Invalid("poster input"));
        }
        let image = crate::images::Raster::decode(bytes, self.limits)?;
        let (w, h) = self.dimensions();
        if image.size() != (u32::from(w), u32::from(h)) {
            return Err(Error::Invalid("poster dimensions"));
        }
        let mut key = self.video.samples[frame].pts.to_le_bytes().to_vec();
        key.extend_from_slice(&self.video.timescale.to_le_bytes());
        let spec = ViewSpec::new(ViewKind::POSTER, Fidelity::Preview, &key, producer)
            .with_quality(u32::from(h));
        Ok(GeneratedView {
            source: self.source,
            target: bytes.to_vec(),
            matches: Vec::new(),
            spec,
            limits: self.limits,
        })
    }
}
