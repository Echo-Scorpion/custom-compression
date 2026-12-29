//! Seekable input for progressive MP4 files, with bounded working buffers.
mod catalog;
mod regions;
pub use regions::IndexTransforms;
mod index;
pub use index::IndexStorage;
mod io;
mod scan;
use super::{Budget, Layout, PlaybackIndex, Track, tracks};
use crate::{Error, Result};
use catalog::Catalog;
use custom_compression::{
    Control, Identity, StreamOptions,
    library::{Authorize, Library, Pin, Prepared, Store},
};
use io::Io;
use std::io::{Read, Seek, Write};

/// Per-operation limits for a separately authorized movie producer.
/// Limit the operating system resources of the worker separately.
#[derive(Clone, Copy, Debug)]
pub struct MovieLimits {
    /// Equal length of the original and full playback, in bytes.
    pub max_file_bytes: u64,
    /// Maximum size of the movie box, including its header.
    pub max_movie_bytes: usize,
    /// Count of parsed boxes across the file and movie tables.
    pub max_boxes: usize,
    /// Sum of sample counts across both tracks.
    pub max_samples: usize,
    /// Maximum area of the declared video frame.
    pub max_pixels: u64,
    /// Stop on excessively large individual coded video samples.
    pub max_video_packet_bytes: usize,
    /// Total length-prefixed AVC units.
    pub max_nal_units: usize,
    /// Aggregate logical charge for parsing tables, metadata and scan buffer.
    pub max_work_bytes: u64,
    /// Total successful input bytes, including inspection before the scan.
    pub max_read_bytes: u64,
    /// Total calls to read, seek, write or flush, including retries.
    pub max_operations: u64,
    /// Maximum bytes requested per read or write, and scan buffer size.
    pub step_bytes: usize,
}
impl Default for MovieLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 8 << 30,
            max_movie_bytes: 16 << 20,
            max_boxes: 16_384,
            max_samples: 1_000_000,
            max_pixels: 32_000_000,
            max_video_packet_bytes: 32 << 20,
            max_nal_units: 4_000_000,
            max_work_bytes: 128 << 20,
            max_read_bytes: (8 << 30) + (17 << 20),
            max_operations: 1_000_000,
            step_bytes: 4 << 20,
        }
    }
}

/// Work performed during inspection and staging, excluding the backing
/// store, caller's source and sink, process overhead and view preparation.
#[derive(Clone, Copy, Default, Debug)]
#[non_exhaustive]
pub struct MovieStats {
    pub boxes: usize,
    pub samples: usize,
    /// Largest coded video packet, without allocating a packet buffer.
    pub video_packet_bytes: usize,
    pub read_bytes: u64,
    pub output_bytes: u64,
    pub operations: u64,
    pub nal_units: usize,
    /// Logical parser and I/O allocation charge, not a process memory measurement.
    pub work_bytes: u64,
    pub buffer_bytes: usize,
    pub movie_bytes: usize,
}

/// A checked movie plan without the media payload. Track offsets refer to
/// the original. Keep the plan private until the host approves the result.
///
/// ```
/// use compression_formats::{Result, video::{FileMovie,MovieLimits,IndexStorage}};
/// use custom_compression::{Control,Engine,Identity,library::*};
/// use std::{io::Cursor,time::Duration};
///
/// # fn main()->Result<()> {
/// // Small generated test files stand in for host-approved files and identities.
/// let original=include_bytes!("../../vectors/tail.mp4");
/// let approved=Identity::of(include_bytes!("../../vectors/front.mp4"));
/// let id=Identity::of(original);
/// let plan=FileMovie::open(&mut Cursor::new(original),id,MovieLimits::default(),&Control::default())?
///     .with_index_storage(IndexStorage::OffsetTables);
/// let rev=Revision{scope:Scope(1),item:8,version:2};
/// let author=|r,a|r==rev && matches!(a, Access::Original|Access::Retain|Access::Prepare);
/// let mut lib=Library::new(Engine::default(),MemoryStore::default());
/// let ends=plan.boundaries(256<<10,1024)?;
/// let stored=lib.retain(rev,original.as_slice(),Retention{
///     boundary:Boundary::Ends(&ends),expected:Some(id),..Default::default()
/// },&author)?;
/// let view=plan.prepare(&mut lib,stored.pin,approved,&author)?.pin;
/// let index=plan.into_playback_index()?;
/// assert_eq!(index.identity(),view.output);
/// // In production ask the host for the current grant on every call.
/// let grant=|r,a|r==rev && a==Access::View(view.recipe);
/// let mut stream=lib.reader(stored.pin,&grant)
///     .into_view_file(view,Session::default(),1<<20)?;
/// for range in index.seek(Duration::from_millis(84))?.ranges(true) {
///     let verified=stream.read_range(range)?;
///     assert!(!verified.bytes.is_empty());
/// }
/// # Ok(()) }
/// ```
pub struct FileMovie {
    source: Identity,
    playback: Identity,
    layout: Layout,
    storage: IndexStorage,
    video: Track,
    audio: Option<Track>,
    relocated: Vec<u8>,
    stats: MovieStats,
}

impl FileMovie {
    /// Inspect, verify and plan with the same checks as [Self::stage],
    /// discarding the staging output. Approval is still required.
    pub fn open(
        src: &mut (impl Read + Seek),
        expected: Identity,
        limits: MovieLimits,
        control: &Control,
    ) -> Result<Self> {
        Self::stage(src, expected, limits, control, &mut std::io::sink())
    }

    /// The entire interleaved media payload in the producer's original.
    /// Use with [Self::boundaries] to select a separate compression policy
    /// for the metadata. This range conveys no read permission.
    pub fn media_range(&self) -> std::ops::Range<u64> {
        self.layout.mdat.payload as u64..self.layout.mdat.end as u64
    }

    /// Prepare a view only after independent approval of the complete
    /// output. Original and producer access are required throughout.
    pub fn prepare<S: Store>(
        &self,
        lib: &mut Library<S>,
        source: Pin,
        approved: Identity,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        self.prepare_with(lib, source, approved, lib.view_options(), authorize)
    }

    /// Configure the encoding and granularity of the relocated movie box.
    /// Media bytes always come from the pinned original.
    pub fn prepare_with<S: Store>(
        &self,
        lib: &mut Library<S>,
        source: Pin,
        approved: Identity,
        options: StreamOptions,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        lib.prepare_view_with(
            source,
            super::playback_spec(self.dimensions().1),
            approved,
            &self.pieces(source, approved)?,
            options,
            authorize,
        )
    }

    /// Detach offsets for the playback output. Check the resulting identity
    /// against the approved view before serving any ranges.
    pub fn into_playback_index(self) -> Result<PlaybackIndex> {
        PlaybackIndex::front(
            self.playback,
            self.video,
            self.audio,
            self.layout.mdat.payload,
            self.relocated.len(),
        )
    }

    /// Check a complete seekable input against a trusted original and emit
    /// the full front-indexed version. Rewinds before use. The sink must be
    /// new and private. Discard all of it on any error, including flush.
    /// The caller must be authorized to handle the entire original.
    pub fn stage(
        src: &mut (impl Read + Seek),
        expected: Identity,
        limits: MovieLimits,
        control: &Control,
        out: &mut impl Write,
    ) -> Result<Self> {
        control.check()?;
        if expected.len > limits.max_file_bytes || limits.step_bytes == 0 {
            return Err(Error::Limit("MP4 file or step size"));
        }
        let len = usize::try_from(expected.len).map_err(|_| Error::Limit("MP4 address space"))?;
        let mut io = Io {
            limits,
            control,
            stats: MovieStats::default(),
        };
        io.length(src, expected.len)?;
        let mut budget = Budget {
            atoms: limits.max_boxes,
            samples: limits.max_samples,
            aux: limits.max_work_bytes,
        };
        let mut catalog = catalog::locate(&mut io, src, len, &mut budget)?;
        let layout = &catalog.layout;
        control.check()?;
        let (video, audio) = tracks(
            layout.moov.bind(&catalog.movie)?,
            layout.media(),
            &mut budget,
            limits.max_pixels,
        )?;
        io.stats.samples = limits.max_samples - budget.samples;
        io.stats.boxes = limits.max_boxes - budget.atoms;
        io.stats.video_packet_bytes = video
            .samples
            .iter()
            .map(|s| s.range.len())
            .max()
            .unwrap_or(0);
        if io.stats.video_packet_bytes > limits.max_video_packet_bytes {
            return Err(Error::Limit("MP4 video packet bytes"));
        }
        let moving = layout.moov.start > layout.mdat.start;
        if moving {
            for track in std::iter::once(&video).chain(audio.iter()) {
                control.check()?;
                track.offsets.relocate(layout.moov, &mut catalog.movie)?;
            }
        }
        control.check()?;
        let mut buffer = catalog::buffer(limits.step_bytes.min(len), &mut budget)?;
        let playback = catalog.scan(&mut io, src, out, expected, &video, &mut buffer)?;
        io.stats.work_bytes = limits.max_work_bytes - budget.aux;
        io.stats.buffer_bytes = buffer.capacity();
        io.stats.movie_bytes = catalog.movie.capacity();
        control.check()?;
        Ok(Self {
            source: expected,
            playback,
            layout: catalog.layout,
            storage: IndexStorage::default(),
            video,
            audio,
            relocated: if moving { catalog.movie } else { Vec::new() },
            stats: io.stats,
        })
    }
    pub fn original(&self) -> Identity {
        self.source
    }
    pub fn playback(&self) -> Identity {
        self.playback
    }
    pub fn front_indexed(&self) -> bool {
        self.relocated.is_empty()
    }
    pub fn dimensions(&self) -> (u16, u16) {
        self.video.description.dimensions().unwrap()
    }
    pub fn video(&self) -> &Track {
        &self.video
    }
    pub fn audio(&self) -> Option<&Track> {
        self.audio.as_ref()
    }
    pub fn stats(&self) -> MovieStats {
        self.stats
    }
}
