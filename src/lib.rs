//! Bounded lossless compression, verified selective access and portable recovery.

// Exercise the same examples that users copy from the source distribution.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}

#[cfg(all(
    doctest,
    feature = "zstd",
    feature = "lz4",
    feature = "gzip",
    feature = "file-store",
    feature = "cdc"
))]
#[doc = include_str!("../docs/guide.md")]
mod guide {}

#[cfg(feature = "cli")]
pub mod cli;
mod control;
pub mod library;
mod planning;
pub mod policy;
mod sections;
pub mod standard;
mod transform;
mod transient;
pub mod update;
mod wire;
pub use control::Control;
pub use sections::Section;
pub use transform::{Transform, TransformId};
mod archive;
pub use archive::{
    ArchiveFile, ArchiveReader, ArchiveReceipt, RangeRead, SegmentWriter, StreamOptions,
};
mod block;
mod builtin;
#[cfg(feature = "zstd")]
mod zstd_reuse;
#[cfg(feature = "zstd")]
pub use zstd_reuse::ZstdReuseStats;

/// Trusted application code, registered explicitly on an engine.
/// Decode exactly one input and report the number of initialized output bytes.
/// Reject trailers. Bound the method's private allocations independently.
pub trait Codec: Send + Sync + 'static {
    /// Upper bound for the encoded payload. The default assumes no growth.
    fn encoded_bound(&self, original: usize) -> usize {
        original
    }
    fn encode_into(&self, input: &[u8], level: i32, output: &mut [u8]) -> Result<usize>;
    fn decode_into(&self, input: &[u8], output: &mut [u8]) -> Result<usize>;
}
pub use block::{CodecId, Engine, Info, Limits, Method, Options, compress, decompress};
use sha2::{Digest as _, Sha256};

/// SHA-256 over the precise bytes, without any normalization.
pub type Digest = [u8; 32];

pub fn digest(data: &[u8]) -> Digest {
    Sha256::digest(data).into()
}

/// An exact length and digest. Establish trust in these values separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Identity {
    pub len: u64,
    pub digest: Digest,
}

impl Identity {
    pub fn of(data: &[u8]) -> Self {
        Self {
            len: data.len() as u64,
            digest: digest(data),
        }
    }
    pub fn verify(self, data: &[u8]) -> Result<()> {
        if self.len != data.len() as u64 || self.digest != digest(data) {
            return Err(Error::Integrity);
        }
        Ok(())
    }
}

/// An operation rejected its input or could not complete.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("resource limit exceeded for {0}")]
    Limit(&'static str),
    #[error("content verification failed")]
    Integrity,
    #[error("unsupported codec {0:?}")]
    UnknownCodec(CodecId),
    #[error("unavailable standard coding {0:?}")]
    UnavailableCoding(standard::Coding),
    #[error("unsupported transform {0:?}")]
    UnknownTransform(TransformId),
    #[error("the required dictionary is unavailable")]
    MissingDictionary(Digest),
    #[error("method failed: {0}")]
    Codec(&'static str),
    #[error("allocation failed")]
    Allocation,
    #[error("operation cancelled")]
    Cancelled,
    #[error("permission denied")]
    Denied,
    #[error("required object is unavailable")]
    Missing,
    #[error("an immutable key already has different bytes")]
    Conflict,
    #[error("storage or stream error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

fn buffer(len: usize) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| Error::Allocation)?;
    v.resize(len, 0);
    Ok(v)
}
