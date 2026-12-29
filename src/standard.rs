//! Interchange with standard readers for one bounded, complete body.
//! The host chooses an offered coding, authenticates the expected identity,
//! and supplies all framing and request context. No automatic negotiation.

use crate::{Engine, Error, Identity, Limits, Result};
#[cfg(feature = "gzip")]
mod gzip;
#[cfg(feature = "zstd")]
mod zstandard;
use std::{borrow::Cow, time::Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Coding {
    Identity,
    Zstd,
    Gzip,
}
impl Coding {
    /// Whether this build has the requested reader and writer.
    pub fn available(self) -> bool {
        match self {
            Self::Identity => true,
            Self::Zstd => cfg!(feature = "zstd"),
            Self::Gzip => cfg!(feature = "gzip"),
        }
    }
}

/// A complete body in the selected format. The host establishes trust in the original
/// and the chosen coding outside this byte slice.
#[derive(Debug)]
pub struct Body<'a> {
    pub coding: Coding,
    pub original: Identity,
    pub bytes: Cow<'a, [u8]>,
}

pub(crate) fn original_cap(limits: Limits) -> usize {
    limits
        .max_block
        .min(limits.max_range_bytes)
        .min(u32::MAX as usize)
        .min(
            usize::try_from(limits.max_total_bytes.min(limits.max_read_work)).unwrap_or(usize::MAX),
        )
}

pub(crate) fn encoded_cap(limits: Limits) -> usize {
    limits
        .max_encoded_block
        .min(usize::try_from(limits.max_stored_bytes).unwrap_or(usize::MAX))
}

fn original(limits: Limits, len: u64) -> Result<usize> {
    if len > original_cap(limits) as u64 {
        return Err(Error::Limit("original body"));
    }
    Ok(len as usize)
}

fn workspace(limits: Limits, method: Coding, n: usize) -> Result<()> {
    if !method.available() {
        return Err(Error::UnavailableCoding(method));
    }
    if method != Coding::Identity && n > limits.max_working_bytes {
        return Err(Error::Limit("body scratch"));
    }
    Ok(())
}
#[cfg(any(feature = "zstd", feature = "gzip"))]
fn capacity(limits: Limits) -> usize {
    limits.max_working_bytes.min(encoded_cap(limits))
}

fn wire(limits: Limits, plain: usize, encoded: usize) -> Result<()> {
    if encoded > encoded_cap(limits) {
        return Err(Error::Limit("encoded body"));
    }
    if plain > encoded.max(1).saturating_mul(limits.max_expansion) {
        return Err(Error::Limit("body expansion"));
    }
    Ok(())
}

impl Engine {
    /// Request a single exact coding. Use level zero with identity.
    pub fn encode_body<'a>(&self, bytes: &'a [u8], coding: Coding, level: i32) -> Result<Body<'a>> {
        let timer = Instant::now();
        self.check_time(timer)?;
        original(self.limits(), bytes.len() as u64)?;
        workspace(self.limits(), coding, bytes.len())?;
        let body = match coding {
            #[cfg(feature = "gzip")]
            Coding::Gzip => Cow::Owned(gzip::encode(bytes, level, capacity(self.limits()))?),
            #[cfg(not(feature = "gzip"))]
            Coding::Gzip => return Err(Error::UnavailableCoding(coding)),
            #[cfg(feature = "zstd")]
            Coding::Zstd => Cow::Owned(zstandard::encode(
                self,
                bytes,
                level,
                capacity(self.limits()),
            )?),
            #[cfg(not(feature = "zstd"))]
            Coding::Zstd => return Err(Error::UnavailableCoding(coding)),
            Coding::Identity if level == 0 => Cow::Borrowed(bytes),
            Coding::Identity => return Err(Error::Invalid("identity level")),
        };
        wire(self.limits(), bytes.len(), body.len())?;
        let original = Identity::of(bytes);
        self.check_time(timer)?;
        Ok(Body {
            coding,
            original,
            bytes: body,
        })
    }

    /// Validate a complete body against an independent length and digest.
    pub fn decode_body<'a>(
        &self,
        bytes: &'a [u8],
        coding: Coding,
        expected: Identity,
    ) -> Result<Cow<'a, [u8]>> {
        let timer = Instant::now();
        self.check_time(timer)?;
        let n = original(self.limits(), expected.len)?;
        wire(self.limits(), n, bytes.len())?;
        workspace(self.limits(), coding, n)?;
        let data = match coding {
            #[cfg(feature = "gzip")]
            Coding::Gzip => Cow::Owned(gzip::decode(bytes, n)?),
            #[cfg(not(feature = "gzip"))]
            Coding::Gzip => return Err(Error::UnavailableCoding(coding)),
            #[cfg(feature = "zstd")]
            Coding::Zstd => Cow::Owned(zstandard::decode(self, bytes, n)?),
            #[cfg(not(feature = "zstd"))]
            Coding::Zstd => return Err(Error::UnavailableCoding(coding)),
            Coding::Identity => Cow::Borrowed(bytes),
        };
        expected.verify(&data)?;
        self.check_time(timer)?;
        Ok(data)
    }
}
