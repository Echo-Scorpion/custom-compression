//! Optional, transient updates between independently authorized responses.
//! A self-contained copy stays available for first use, recovery and resynchronization.
//! Neither a stamp nor a version grants access to the earlier or later response.

use crate::{
    Digest, Engine, Error, Identity, Limits, Options, Result, digest, transient, wire::Input,
};
use std::borrow::Cow;
mod edits;
mod search;
pub use search::Search;

const HEADER: usize = 40;
const CHECK: usize = 4;
const EDITS: u32 = 0;
const COMPRESSED: u32 = 1;
const REPLACEMENT: u32 = 2;

/// Canonical request context, application revision and exact output.
/// Bind selection to the scope, access epoch, schema, stream and ordered membership.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub selection: Digest,
    pub revision: u64,
    pub content: Identity,
}
impl Version {
    /// Identifies the state the recipient has confirmed. This is public metadata.
    pub fn stamp(self) -> Digest {
        let mut material = [0; 84];
        material[..4].copy_from_slice(b"CCV1");
        material[4..36].copy_from_slice(&self.selection);
        material[36..44].copy_from_slice(&self.revision.to_le_bytes());
        material[44..52].copy_from_slice(&self.content.len.to_le_bytes());
        material[52..].copy_from_slice(&self.content.digest);
        digest(&material)
    }
    fn transition(self, next: Version) -> Result<Digest> {
        if self.selection != next.selection || next.revision <= self.revision {
            return Err(Error::Conflict);
        }
        let mut material = [0; 68];
        material[..4].copy_from_slice(b"CCU1");
        material[4..36].copy_from_slice(&self.stamp());
        material[36..].copy_from_slice(&next.stamp());
        Ok(digest(&material))
    }
}

/// A complete, immutable response, scoped to its approved selection.
pub struct Base<'a> {
    version: Version,
    bytes: &'a [u8],
    lengths: Vec<usize>,
}

fn size(n: u64, limits: Limits) -> Result<usize> {
    let len = usize::try_from(n).map_err(|_| Error::Limit("update size"))?;
    if n > limits.max_total_bytes
        || n > limits.max_read_work
        || len > limits.max_range_bytes
        || len > limits.max_block
        || len > u32::MAX as usize
        || len > limits.max_working_bytes
    {
        return Err(Error::Limit("update size"));
    }
    Ok(len)
}

fn packet_size(n: usize, target: usize, limits: Limits) -> Result<()> {
    if n < HEADER + CHECK
        || n > limits.max_encoded_block
        || n as u64 > limits.max_stored_bytes
        || target > n.saturating_mul(limits.max_expansion)
    {
        return Err(Error::Limit("update packet"));
    }
    Ok(())
}

impl<'a> Base<'a> {
    /// Call on already approved immutable bytes. The host owns semantics and authorization.
    pub fn capture(
        engine: &Engine,
        selection: Digest,
        revision: u64,
        bytes: &'a [u8],
    ) -> Result<Self> {
        engine.checkpoint()?;
        size(bytes.len() as u64, engine.limits())?;
        let content = Identity::of(bytes);
        engine.checkpoint()?;
        Ok(Self {
            version: Version {
                selection,
                revision,
                content,
            },
            bytes,
            lengths: Vec::new(),
        })
    }

    /// Confirm the exact previously accepted bytes before the first update.
    pub fn open(engine: &Engine, bytes: &'a [u8], expected: Version) -> Result<Self> {
        let state = Self::capture(engine, expected.selection, expected.revision, bytes)?;
        if state.version.content != expected.content {
            return Err(Error::Integrity);
        }
        Ok(state)
    }

    /// Supply lengths of up to 4096 adjacent nonempty sections, in logical
    /// order. Only the writer needs them. Different counts use a whole comparison.
    pub fn with_sections(mut self, lengths: impl IntoIterator<Item = usize>) -> Result<Self> {
        self.lengths.clear();
        let mut remaining = self.bytes.len();
        for n in lengths {
            if self.lengths.len() >= 4096 {
                return Err(Error::Limit("update sections"));
            }
            if n == 0 || n > remaining {
                return Err(Error::Invalid("update section"));
            }
            remaining -= n;
            self.lengths.try_reserve(1).map_err(|_| Error::Allocation)?;
            self.lengths.push(n);
        }
        if remaining != 0 {
            return Err(Error::Invalid("update coverage"));
        }
        Ok(self)
    }
    pub fn version(&self) -> Version {
        self.version
    }

    /// Prepare an update only for a confirmed base of the same ordered selection.
    /// Send the independently trusted target version through the application.
    pub fn patch(
        &self,
        engine: &Engine,
        next: &Base<'_>,
        acknowledged: Digest,
        options: Options,
    ) -> Result<Vec<u8>> {
        self.patch_with_search(engine, next, acknowledged, options, Search::default())
    }

    /// Choose a writer search budget. All settings use the same wire
    /// format, prior acknowledgment and complete receiver validation.
    pub fn patch_with_search(
        &self,
        engine: &Engine,
        next: &Base<'_>,
        acknowledged: Digest,
        options: Options,
        search: Search,
    ) -> Result<Vec<u8>> {
        engine.checkpoint()?;
        let limits = engine.limits();
        size(self.version.content.len, limits)?;
        let n = size(next.version.content.len, limits)?;
        if self.version.stamp() != acknowledged {
            return Err(Error::Conflict);
        }
        let transition = self.version.transition(next.version)?;
        let diff = if self.version.content == next.version.content {
            Some(Vec::new())
        } else {
            if limits.max_chunks == 0 {
                return Err(Error::Limit("edit count"));
            }
            edits::build(engine, self, next, search)?
        };
        let (mode, body) = match diff.as_deref() {
            Some(script)
                if n <= script
                    .len()
                    .saturating_add(HEADER + CHECK)
                    .saturating_mul(limits.max_expansion) =>
            {
                (EDITS, script)
            }
            _ if limits.max_chunks == 0 => return Err(Error::Limit("edit count")),
            _ => (REPLACEMENT, next.bytes),
        };
        let encoded = if mode == EDITS && body.len() > limits.max_working_bytes - n {
            if matches!(options.method, crate::Method::Require(id) if id != crate::CodecId::STORE) {
                return Err(Error::Limit("update scratch"));
            }
            transient::check_options(engine, body.len(), options)?;
            None
        } else {
            transient::compress(engine, body, options, n as u64, HEADER + CHECK)?
        };
        let (mode, body) = if let Some(frame) = encoded.as_deref() {
            (mode | COMPRESSED, frame)
        } else {
            (mode, body)
        };
        let total = body
            .len()
            .checked_add(HEADER + CHECK)
            .ok_or(Error::Limit("update packet"))?;
        packet_size(total, n, limits)?;
        let mut packet = Vec::new();
        packet
            .try_reserve_exact(total)
            .map_err(|_| Error::Allocation)?;
        packet.extend_from_slice(b"CCU1");
        packet.extend_from_slice(&mode.to_le_bytes());
        packet.extend_from_slice(&transition);
        packet.extend_from_slice(body);
        packet.extend_from_slice(&crc32fast::hash(&packet).to_le_bytes());
        engine.checkpoint()?;
        Ok(packet)
    }

    /// Verify prior and target state, reconstruct privately and run the current validator.
    /// The old bytes are immutable. Replace application state only after complete success.
    pub fn apply(
        &self,
        engine: &Engine,
        packet: &[u8],
        expected: Version,
        validate: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<Cow<'a, [u8]>> {
        engine.checkpoint()?;
        let limits = engine.limits();
        size(self.version.content.len, limits)?;
        let n = size(expected.content.len, limits)?;
        packet_size(packet.len(), n, limits)?;
        let transition = self.version.transition(expected)?;
        let (message, crc) = packet.split_at(packet.len() - CHECK);
        if crc32fast::hash(message).to_le_bytes() != crc {
            return Err(Error::Integrity);
        }
        let mut src = Input(message);
        src.expect(b"CCU1")?;
        let mode = src.u32()?;
        if src.array::<32>()? != transition {
            return Err(Error::Conflict);
        }
        let compressed = mode & COMPRESSED != 0;
        let result = match mode & !COMPRESSED {
            EDITS => {
                let cap = if limits.max_chunks == 0 {
                    0
                } else {
                    limits.max_intermediate.min(limits.max_block)
                };
                let decoded;
                let script = if compressed {
                    decoded = transient::decode(
                        engine,
                        src.0,
                        cap.min(limits.max_working_bytes - n),
                        None,
                    )?;
                    &decoded[..]
                } else {
                    if src.0.len() > cap {
                        return Err(Error::Limit("update script"));
                    }
                    src.0
                };
                if script.is_empty() {
                    if self.version.content != expected.content {
                        return Err(Error::Integrity);
                    }
                    Cow::Borrowed(self.bytes)
                } else {
                    let data = edits::apply(engine, self.bytes, script, n)?;
                    expected.content.verify(&data)?;
                    Cow::Owned(data)
                }
            }
            REPLACEMENT => {
                if limits.max_chunks == 0 {
                    return Err(Error::Limit("edit count"));
                }
                if compressed {
                    Cow::Owned(transient::decode(engine, src.0, n, Some(expected.content))?)
                } else {
                    expected.content.verify(src.0)?;
                    let mut out = Vec::new();
                    out.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
                    out.extend_from_slice(src.0);
                    Cow::Owned(out)
                }
            }
            _ => return Err(Error::Invalid("update mode")),
        };
        engine.checkpoint()?;
        validate(&result)?;
        engine.checkpoint()?;
        Ok(result)
    }
}
