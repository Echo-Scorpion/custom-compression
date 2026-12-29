//! Bind exact matches found by a trusted format producer to an independently approved result.
use crate::{Error, FormatLimits, Result};
use custom_compression::{
    Identity, StreamOptions,
    library::{Authorize, Library, Piece, Pin, Prepared, Store, ViewSpec},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shared {
    pub source: usize,
    pub target: usize,
    pub len: usize,
}

pub struct Plan<'a> {
    source: Identity,
    target: Identity,
    pieces: Vec<Piece<'a>>,
    reused: u64,
}
impl<'a> Plan<'a> {
    /// Matches must be sorted by target position and disjoint in the result.
    /// The same authorized source span may occur more than once.
    pub fn from_matches(
        source: &[u8],
        approved: &'a [u8],
        matches: &[Shared],
        limits: FormatLimits,
    ) -> Result<Self> {
        limits.check_input(source)?;
        limits.check_output(approved.len())?;
        if matches.len() > limits.max_parts {
            return Err(Error::Limit("shared ranges"));
        }
        let mut pieces = Vec::new();
        let mut push = |p| {
            if pieces.len() >= limits.max_parts {
                return Err(Error::Limit("view pieces"));
            }
            pieces.try_reserve(1).map_err(|_| Error::Allocation)?;
            pieces.push(p);
            Ok(())
        };
        let mut reused = 0;
        let mut pos = 0;
        for m in matches {
            let end = m
                .source
                .checked_add(m.len)
                .filter(|n| *n <= source.len())
                .ok_or(Error::Invalid("source span"))?;
            let next = m
                .target
                .checked_add(m.len)
                .filter(|n| *n <= approved.len())
                .ok_or(Error::Invalid("view span"))?;
            if m.target < pos || m.len == 0 {
                return Err(Error::Invalid("overlapping or empty span"));
            }
            if source[m.source..end] != approved[m.target..next] {
                return Err(Error::Integrity);
            }
            if pos != m.target {
                push(Piece::Literal(&approved[pos..m.target]))?
            }
            push(Piece::Source(m.source as u64..end as u64))?;
            pos = next;
            reused += m.len as u64;
        }
        if pos < approved.len() {
            push(Piece::Literal(&approved[pos..]))?
        }
        Ok(Self {
            source: Identity::of(source),
            target: Identity::of(approved),
            pieces,
            reused,
        })
    }
    pub fn source(&self) -> Identity {
        self.source
    }
    pub fn target(&self) -> Identity {
        self.target
    }
    pub fn reused(&self) -> u64 {
        self.reused
    }
    pub fn pieces(&self) -> &[Piece<'a>] {
        &self.pieces
    }
    pub fn prepare<S: Store>(
        &self,
        lib: &mut Library<S>,
        source: Pin,
        spec: ViewSpec,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        let options = lib.view_options();
        self.prepare_with(lib, source, spec, options, authorize)
    }
    /// Apply the supplied encoding only to new literal pieces.
    pub fn prepare_with<S: Store>(
        &self,
        lib: &mut Library<S>,
        source: Pin,
        spec: ViewSpec,
        options: StreamOptions,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        if source.original != self.source {
            return Err(Error::Integrity);
        }
        lib.prepare_view_with(source, spec, self.target, &self.pieces, options, authorize)
    }
}

/// Owned output of a checked adapter. Inspect and approve the actual bytes before preparation.
pub struct GeneratedView<'a> {
    pub(crate) source: &'a [u8],
    pub(crate) target: Vec<u8>,
    pub(crate) matches: Vec<Shared>,
    pub(crate) spec: ViewSpec,
    pub(crate) limits: FormatLimits,
}
impl GeneratedView<'_> {
    pub fn bytes(&self) -> &[u8] {
        &self.target
    }
    pub fn spec(&self) -> ViewSpec {
        self.spec
    }
    pub fn prepare<S: Store>(
        &self,
        library: &mut Library<S>,
        pin: Pin,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        let options = library.view_options();
        self.prepare_with(library, pin, options, authorize)
    }
    /// Customize random-access granularity without changing output or fidelity.
    pub fn prepare_with<S: Store>(
        &self,
        library: &mut Library<S>,
        pin: Pin,
        options: StreamOptions,
        authorize: &Authorize<'_>,
    ) -> Result<Prepared> {
        Plan::from_matches(self.source, &self.target, &self.matches, self.limits)?
            .prepare_with(library, pin, self.spec, options, authorize)
    }
}
