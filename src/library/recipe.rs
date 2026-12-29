use super::{Pin, Revision, manifest::Part};
use crate::{
    Digest, Error, Identity, Limits, Result, digest,
    wire::{self, Input},
};
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ViewKind(pub u16);
impl ViewKind {
    pub const PAGE: Self = Self(1);
    pub const PAGE_GROUP: Self = Self(2);
    pub const MEMBER: Self = Self(3);
    pub const THUMBNAIL: Self = Self(4);
    pub const REGION: Self = Self(5);
    pub const DRAWING: Self = Self(6);
    pub const PLAYBACK: Self = Self(7);
    pub const AUDIO: Self = Self(8);
    pub const WAVEFORM: Self = Self(9);
    pub const CAPTION: Self = Self(10);
    pub const TEXT: Self = Self(11);
    pub const TILE: Self = Self(12);
    pub const POSTER: Self = Self(13);
    pub const SEARCH: Self = Self(14);
}

/// Producer declarations. The host must verify any content-specific guarantee.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Fidelity {
    Preview = 1,
    ExactPixels = 2,
    ExactMember = 3,
    OriginalStreams = 4,
    ExactSamples = 5,
    Derived = 6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ViewSpec {
    pub kind: ViewKind,
    pub fidelity: Fidelity,
    pub quality: u32,
    pub request: Digest,
    pub producer: Digest,
}
impl ViewSpec {
    /// Use an unambiguous request including page numbers, dimensions, offsets or other
    /// selection parameters. Bind the producer to its exact version and configuration.
    pub fn new(kind: ViewKind, fidelity: Fidelity, request: &[u8], producer: &[u8]) -> Self {
        Self {
            kind,
            fidelity,
            quality: 0,
            request: digest(request),
            producer: digest(producer),
        }
    }
    pub fn with_quality(mut self, quality: u32) -> Self {
        self.quality = quality;
        self
    }
    pub(crate) fn write(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.kind.0.to_le_bytes());
        out.push(self.fidelity as u8);
        out.push(0);
        out.extend_from_slice(&self.quality.to_le_bytes());
        out.extend_from_slice(&self.request);
        out.extend_from_slice(&self.producer);
    }
    pub(crate) fn parse(src: &mut Input<'_>) -> Result<Self> {
        let kind = ViewKind(u16::from_le_bytes(src.array()?));
        let [fidelity, reserved] = src.array()?;
        if reserved != 0 {
            return Err(Error::Invalid("view flags"));
        }
        let fidelity = match fidelity {
            1 => Fidelity::Preview,
            2 => Fidelity::ExactPixels,
            3 => Fidelity::ExactMember,
            4 => Fidelity::OriginalStreams,
            5 => Fidelity::ExactSamples,
            6 => Fidelity::Derived,
            _ => return Err(Error::Invalid("view fidelity")),
        };
        Ok(Self {
            kind,
            fidelity,
            quality: src.u32()?,
            request: src.array()?,
            producer: src.array()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ViewPin {
    pub source: Pin,
    pub spec: ViewSpec,
    pub output: Identity,
    pub recipe: Digest,
}

impl Pin {
    pub(crate) fn write(self, dst: &mut Vec<u8>) {
        self.revision.write(dst);
        wire::identity(dst, self.original);
        dst.extend_from_slice(&self.manifest);
    }
    pub(crate) fn parse(src: &mut Input<'_>) -> Result<Self> {
        Ok(Self {
            revision: Revision::parse(src)?,
            original: src.identity()?,
            manifest: src.array()?,
        })
    }
}

/// Instructions from a trusted producer. Never accept these from a view-only client.
#[derive(Clone, Debug)]
pub enum Piece<'a> {
    Source(Range<u64>),
    Literal(&'a [u8]),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Link {
    Source { start: u64, len: u64 },
    Literal(Part),
}
impl Link {
    pub fn len(self) -> u64 {
        match self {
            Self::Source { len, .. } => len,
            Self::Literal(p) => u64::from(p.len),
        }
    }
    pub fn write(self, out: &mut Vec<u8>) {
        match self {
            Self::Source { start, len } => {
                out.push(1);
                out.extend_from_slice(&start.to_le_bytes());
                out.extend_from_slice(&len.to_le_bytes());
            }
            Self::Literal(p) => {
                out.push(2);
                p.write(out);
            }
        }
    }
}

pub(super) const HEADER: usize = 232;
pub(super) fn header(source: Pin, spec: ViewSpec, output: Identity, count: u32, dst: &mut Vec<u8>) {
    dst.extend_from_slice(b"CVR1");
    source.write(dst);
    spec.write(dst);
    wire::identity(dst, output);
    dst.extend_from_slice(&count.to_le_bytes());
}

pub(super) const SOURCE_BYTES: usize = 17;
pub(super) const LITERAL_BYTES: usize = 1 + super::manifest::ENTRY;

/// A bounded recipe cursor. Resolve the source and any supplied view identity
/// before exposing instructions. The full visit must succeed to use its results.
pub(super) struct Record<'a> {
    pub pin: ViewPin,
    pub literals: usize,
    count: usize,
    body: Input<'a>,
    limits: Limits,
}

impl<'a> Record<'a> {
    pub fn pinned(bytes: &'a [u8], pin: ViewPin, limits: Limits) -> Result<Self> {
        Self::read(bytes, pin.source, Some(pin), limits)
    }

    /// The enclosing directory digest has already been verified. This never
    /// grants a consumer access to the described output.
    pub fn in_directory(bytes: &'a [u8], source: Pin, limits: Limits) -> Result<Self> {
        Self::read(bytes, source, None, limits)
    }

    fn read(
        bytes: &'a [u8],
        source: Pin,
        expected: Option<ViewPin>,
        limits: Limits,
    ) -> Result<Self> {
        if bytes.len() > limits.metadata_cap() {
            return Err(Error::Limit("view metadata"));
        }
        let hash = digest(bytes);
        if expected.is_some_and(|p| p.recipe != hash) {
            return Err(Error::Integrity);
        }
        let mut src = Input(bytes);
        src.expect(b"CVR1")?;
        let pin = ViewPin {
            source: Pin::parse(&mut src)?,
            spec: ViewSpec::parse(&mut src)?,
            output: src.identity()?,
            recipe: hash,
        };
        if pin.source != source || expected.is_some_and(|p| p != pin) {
            return Err(Error::Integrity);
        }
        let count = src.u32()?;
        if count > limits.max_chunks
            || count as usize > src.0.len() / SOURCE_BYTES
            || pin.output.len > limits.max_total_bytes
        {
            return Err(Error::Limit("view pieces"));
        }
        let count = count as usize;
        // Only literals occupy more than the minimum instruction length.
        // The lower bound above proves the multiplication and subtraction fit.
        let extra = src.0.len() - count * SOURCE_BYTES;
        let difference = LITERAL_BYTES - SOURCE_BYTES;
        let literals = extra / difference;
        if !extra.is_multiple_of(difference) || literals > count {
            return Err(Error::Invalid("view instruction sizes"));
        }
        Ok(Self {
            pin,
            count,
            literals,
            body: src,
            limits,
        })
    }

    pub fn visit(self, mut take: impl FnMut(Link)) -> Result<()> {
        let Self {
            pin,
            count,
            mut literals,
            body: mut src,
            limits,
        } = self;
        let mut offset = 0u64;
        let mut stored_bytes = (HEADER + src.0.len()) as u64;
        for _ in 0..count {
            let link = match src.array()? {
                [1] => {
                    let start = src.u64()?;
                    let len = src.u64()?;
                    if len == 0
                        || start
                            .checked_add(len)
                            .is_none_or(|n| n > pin.source.original.len)
                    {
                        return Err(Error::Invalid("view range"));
                    }
                    Link::Source { start, len }
                }
                [2] => {
                    // Never exceed a caller's reservation, even on malformed data.
                    literals = literals
                        .checked_sub(1)
                        .ok_or(Error::Invalid("view literal count"))?;
                    let part = Part::parse(&mut src, 0, limits)?;
                    stored_bytes = stored_bytes
                        .checked_add(u64::from(part.stored))
                        .filter(|&n| n <= limits.max_stored_bytes)
                        .ok_or(Error::Limit("view storage"))?;
                    Link::Literal(part)
                }
                _ => return Err(Error::Invalid("view instruction")),
            };
            offset = offset
                .checked_add(link.len())
                .ok_or(Error::Invalid("view coverage"))?;
            take(link);
        }
        if offset != pin.output.len || literals != 0 {
            return Err(Error::Integrity);
        }
        src.finish()
    }
}

pub(super) fn parse(bytes: &[u8], pin: ViewPin, limits: Limits) -> Result<Vec<Link>> {
    let record = Record::pinned(bytes, pin, limits)?;
    let mut out = Vec::new();
    out.try_reserve_exact(record.count)
        .map_err(|_| Error::Allocation)?;
    record.visit(|link| out.push(link))?;
    Ok(out)
}
