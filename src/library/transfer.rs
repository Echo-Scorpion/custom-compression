//! Ordered, transient delivery of approved results to a remote recipient.
//!
//! Protect each request, receipt and acknowledgment in the host transport.
//! Use a fresh public starting identifier per recipient, policy and source.
//! Never make stored originals depend on these messages or client caches.

use super::{Authorize, Library, Pin, ReadStats, Selection, Session, Store};
use crate::{
    Digest, Engine, Error, Identity, Limits, Options, Result, digest, transient, wire::Input,
};
use std::collections::VecDeque;

const HEADER: usize = 40;
const PLAIN: u32 = 0;
const BLOCK: u32 = 1;

/// Bind this to the exact request in an independently authenticated channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub head: Digest,
    pub output: Identity,
}

impl Receipt {
    pub fn to_bytes(self) -> [u8; 72] {
        let mut bytes = [0; 72];
        bytes[..32].copy_from_slice(&self.head);
        bytes[32..40].copy_from_slice(&self.output.len.to_le_bytes());
        bytes[40..].copy_from_slice(&self.output.digest);
        bytes
    }
    /// Parse only a receipt already authenticated and bound to the right
    /// request by your host. These bytes are not self-authenticating.
    pub fn from_authenticated(bytes: &[u8]) -> Result<Self> {
        let mut input = Input(bytes);
        let result = Self {
            head: input.array()?,
            output: input.identity()?,
        };
        input.finish()?;
        Ok(result)
    }
}

/// Release only after a final host access check. Keep stats on the server.
pub struct Message {
    pub receipt: Receipt,
    pub packet: Vec<u8>,
    pub stats: ReadStats,
    /// Number of eight-byte instruction records before optional compression.
    pub instructions: u32,
    /// CCT1 and any CCB1 header and checksum, excluding the receipt.
    pub framing_bytes: usize,
}

/// Private state for one recipient and one pinned revision. Drop on revocation.
pub struct Sender {
    source: Pin,
    head: Digest,
    session: Session,
}

fn output_len(output: Identity, limits: Limits) -> Result<usize> {
    let n = usize::try_from(output.len).map_err(|_| Error::Limit("transfer output"))?;
    if n > limits.max_range_bytes
        || output.len > limits.max_total_bytes
        || output.len > limits.max_read_work
    {
        return Err(Error::Limit("transfer output"));
    }
    Ok(n)
}

fn packet_len(n: usize, limits: Limits) -> Result<()> {
    if n < HEADER || n > limits.max_encoded_block || n as u64 > limits.max_stored_bytes {
        return Err(Error::Limit("transfer packet"));
    }
    Ok(())
}

fn expansion(n: u64, stored: usize, limits: Limits) -> Result<()> {
    if n > stored.max(1).saturating_mul(limits.max_expansion) as u64 {
        return Err(Error::Limit("transfer expansion"));
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Previous {
    start: usize,
    len: u32,
    distance: u32,
}
impl Previous {
    fn merge(self, len: u32, distance: u32, limits: Limits) -> Option<Self> {
        let adjacent = if distance == 0 {
            self.distance == 0
        } else {
            self.distance.checked_sub(self.len) == Some(distance)
        };
        if !adjacent {
            return None;
        }
        let len = self.len.checked_add(len)?;
        if distance != 0 {
            expansion(len.into(), 8, limits).ok()?;
        }
        Some(Self { len, ..self })
    }
}

struct Instructions {
    body: Vec<u8>,
    limits: Limits,
    remaining: u32,
    last: Option<Previous>,
}
impl Instructions {
    fn append(&mut self, data: &[u8], back: Option<u64>) -> Result<()> {
        let Some(mut distance) = back else {
            return self.write(data, None);
        };
        let maximum = 8usize.saturating_mul(self.limits.max_expansion);
        if maximum == 0 {
            return Err(Error::Limit("transfer expansion"));
        }
        // A copy has only eight stored bytes. Splitting and bounding mergers
        // keeps even a single large cache hit within the decoded size limit.
        for piece in data.chunks(maximum) {
            self.write(piece, Some(distance))?;
            distance = distance
                .checked_sub(piece.len() as u64)
                .ok_or(Error::Integrity)?;
        }
        Ok(())
    }
    fn write(&mut self, data: &[u8], back: Option<u64>) -> Result<()> {
        let len = u32::try_from(data.len()).map_err(|_| Error::Limit("transfer piece"))?;
        let distance =
            u32::try_from(back.unwrap_or(0)).map_err(|_| Error::Limit("transfer window"))?;
        if len == 0 || (back.is_some() && distance < len) {
            return Err(Error::Integrity);
        }
        let literal = if distance == 0 { data } else { &[] };
        // Suppress internal boundaries between adjacent literals and between
        // consecutive copies from the same immutable span of visible history.
        let combined = self
            .last
            .and_then(|prev| prev.merge(len, distance, self.limits));
        if combined.is_none() {
            self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or(Error::Limit("transfer instructions"))?;
        }
        let end = self
            .body
            .len()
            .checked_add(if combined.is_some() { 0 } else { 8 })
            .and_then(|n| n.checked_add(literal.len()))
            .filter(|n| *n <= self.limits.max_block)
            .ok_or(Error::Limit("transfer instructions"))?;
        if end > self.body.capacity() {
            let new = end
                .max(self.body.capacity().saturating_mul(2))
                .min(self.limits.max_block);
            self.body
                .try_reserve_exact(new - self.body.len())
                .map_err(|_| Error::Allocation)?;
        }
        if let Some(previous) = combined {
            self.body[previous.start..previous.start + 4]
                .copy_from_slice(&previous.len.to_le_bytes());
            self.last = combined;
        } else {
            self.last = Some(Previous {
                start: self.body.len(),
                len,
                distance,
            });
            self.body.extend_from_slice(&len.to_le_bytes());
            self.body.extend_from_slice(&distance.to_le_bytes());
        }
        self.body.extend_from_slice(literal);
        Ok(())
    }
    fn packet(
        mut self,
        engine: &Engine,
        head: Digest,
        options: Options,
        output: u64,
    ) -> Result<(Vec<u8>, usize)> {
        let mode = if let Some(frame) = transient::compress(engine, &self.body, options, output, 0)?
        {
            self.body = frame;
            BLOCK
        } else {
            PLAIN
        };
        let len = self
            .body
            .len()
            .checked_add(HEADER)
            .ok_or(Error::Limit("transfer packet"))?;
        packet_len(len, self.limits)?;
        let mut packet = Vec::new();
        packet
            .try_reserve_exact(len)
            .map_err(|_| Error::Allocation)?;
        packet.extend_from_slice(b"CCT1");
        packet.extend_from_slice(&mode.to_le_bytes());
        packet.extend_from_slice(&head);
        packet.extend_from_slice(&self.body);
        let framing = if mode == BLOCK {
            HEADER + crate::block::HEADER + crate::block::CHECK
        } else {
            HEADER
        };
        Ok((packet, framing))
    }
}

impl Sender {
    pub fn new(source: Pin, start: Digest, history_bytes: u32, entries: usize) -> Self {
        Self {
            source,
            head: start,
            session: Session::sending(history_bytes, entries),
        }
    }
    /// Retained literal payload bytes. Keep these counters private.
    pub fn history_bytes(&self) -> usize {
        self.session.bytes()
    }
    pub fn entries(&self) -> usize {
        self.session.entries()
    }
    /// The caller supplies the authenticated head from the recipient.
    /// Drop this sender if delivery is uncertain and no approved retransmit is possible.
    pub fn send<S: Store>(
        &mut self,
        library: &Library<S>,
        target: Selection,
        acknowledged: Digest,
        options: Options,
        authorize: &Authorize<'_>,
    ) -> Result<Message> {
        let source = self.source;
        let head = self.head;
        let reader = library.reader(source, authorize);
        let msg = self.session.run(source, |session| {
            if acknowledged != head || target.source() != source {
                return Err(Error::Conflict);
            }
            let limits = library.engine.limits();
            let output = target.output();
            output_len(output, limits)?;
            let mut instructions = Instructions {
                body: Vec::new(),
                limits,
                remaining: limits.max_chunks,
                last: None,
            };
            let (stats, action) = reader.visit(
                target.view(),
                session,
                limits.max_read_work,
                |_, bytes, back| instructions.append(bytes, back),
            )?;
            let count = limits.max_chunks - instructions.remaining;
            let (packet, framing_bytes) =
                instructions.packet(&library.engine, head, options, output.len)?;
            expansion(output.len, packet.len() - HEADER, limits)?;
            let receipt = Receipt {
                head: digest(&packet),
                output,
            };
            reader.check(action)?;
            Ok(Message {
                receipt,
                packet,
                stats,
                instructions: count,
                framing_bytes,
            })
        })?;
        self.head = msg.receipt.head;
        Ok(msg)
    }
}

/// Private state on the client. The window must be at least as large as the sender's.
/// A failed packet never advances the acknowledgment or replaces verified history.
pub struct Receiver {
    head: Digest,
    history: VecDeque<u8>,
    capacity: usize,
}
impl Receiver {
    pub fn new(start: Digest, history_bytes: u32) -> Self {
        Self {
            head: start,
            history: VecDeque::new(),
            capacity: history_bytes as usize,
        }
    }
    pub fn head(&self) -> Digest {
        self.head
    }
    pub fn history_bytes(&self) -> usize {
        self.history.len()
    }

    fn copy(&self, out: &mut Vec<u8>, fresh: &[u8], distance: usize, len: usize) -> Result<()> {
        if distance < len || distance > self.capacity {
            return Err(Error::Invalid("transfer distance"));
        }
        let from_previous = distance.saturating_sub(fresh.len());
        let start = self
            .history
            .len()
            .checked_sub(from_previous)
            .ok_or(Error::Integrity)?;
        let old = from_previous.min(len);
        if old != 0 {
            let (left, right) = self.history.as_slices();
            let first = old.min(left.len().saturating_sub(start));
            if first != 0 {
                out.extend_from_slice(&left[start..start + first]);
            }
            if old > first {
                let offset = start.saturating_sub(left.len());
                out.extend_from_slice(&right[offset..offset + (old - first)]);
            }
        }
        if old < len {
            let offset = fresh.len().saturating_sub(distance);
            out.extend_from_slice(&fresh[offset..offset + (len - old)]);
        }
        Ok(())
    }

    fn commit(&mut self, fresh: &[u8]) -> Result<()> {
        let add = &fresh[fresh.len().saturating_sub(self.capacity)..];
        let keep = self.history.len().min(self.capacity - add.len());
        let needed = keep + add.len();
        if needed > self.history.capacity() {
            let size = needed
                .max(self.history.capacity().saturating_mul(2))
                .min(self.capacity);
            self.history
                .try_reserve_exact(size - self.history.len())
                .map_err(|_| Error::Allocation)?;
        }
        self.history.drain(..self.history.len() - keep);
        self.history.extend(add);
        Ok(())
    }

    /// Validate the complete response against the protected receipt before exposing
    /// any bytes. Enforce current authorization separately in the host.
    pub fn accept(&mut self, engine: &Engine, expected: Receipt, packet: &[u8]) -> Result<Vec<u8>> {
        engine.checkpoint()?;
        let limits = engine.limits();
        let n = output_len(expected.output, limits)?;
        packet_len(packet.len(), limits)?;
        expansion(expected.output.len, packet.len() - HEADER, limits)?;
        if digest(packet) != expected.head {
            return Err(Error::Integrity);
        }
        let mut src = Input(packet);
        src.expect(b"CCT1")?;
        let mode = src.u32()?;
        if src.array::<32>()? != self.head {
            return Err(Error::Conflict);
        }
        let decoded;
        match mode {
            PLAIN => {}
            BLOCK => {
                decoded = transient::decode(engine, src.0, limits.max_block, None)?;
                src = Input(&decoded);
            }
            _ => return Err(Error::Invalid("transfer encoding")),
        }
        if src.0.len() > limits.max_block {
            return Err(Error::Limit("transfer instructions"));
        }
        let mut out = Vec::new();
        let mut fresh: Option<Vec<u8>> = None;
        out.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
        let max_fresh = src.0.len().min(n);
        let mut remaining = limits.max_chunks;
        while !src.0.is_empty() {
            engine.checkpoint()?;
            remaining = remaining
                .checked_sub(1)
                .ok_or(Error::Limit("transfer instructions"))?;
            let len = src.u32()? as usize;
            let distance = src.u32()? as usize;
            if len == 0 || len > n - out.len() {
                return Err(Error::Invalid("transfer output"));
            }
            if distance == 0 {
                let bytes = src.bytes(len)?;
                out.extend_from_slice(bytes);
                if let Some(fresh) = &mut fresh {
                    fresh.extend_from_slice(bytes);
                }
            } else {
                // Until the first copy, the output itself is the literal history.
                let pool = match &mut fresh {
                    Some(bytes) => bytes,
                    None => {
                        let mut bytes = Vec::new();
                        bytes
                            .try_reserve_exact(max_fresh)
                            .map_err(|_| Error::Allocation)?;
                        bytes.extend_from_slice(&out);
                        fresh.insert(bytes)
                    }
                };
                self.copy(&mut out, pool, distance, len)?;
            }
        }
        expected.output.verify(&out)?;
        engine.checkpoint()?;
        self.commit(fresh.as_deref().unwrap_or(&out))?;
        self.head = expected.head;
        Ok(out)
    }
}
