//! Monotone, bounded edits. Each edit copies an unchanged prefix, removes
//! a run of base bytes, then contributes new literal bytes. The tail is implicit.
use super::{
    Search,
    search::{Alignment, common_suffix, local},
};
use crate::{Engine, Error, Result, wire::Input};
use std::ops::Range;

fn number(mut n: u32, dst: &mut [u8]) -> usize {
    let mut i = 0;
    while n >= 128 {
        dst[i] = (n as u8) | 128;
        n >>= 7;
        i += 1
    }
    dst[i] = n as u8;
    i + 1
}

fn read(src: &mut Input<'_>) -> Result<usize> {
    let mut n = 0u32;
    for shift in [0, 7, 14, 21, 28] {
        let [b] = src.array()?;
        if (shift == 28 && b > 15) || (shift > 0 && b == 0) {
            return Err(Error::Invalid("edit integer"));
        }
        n |= u32::from(b & 127) << shift;
        if b < 128 {
            return Ok(n as usize);
        }
    }
    Err(Error::Invalid("edit integer"))
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a
        .chunks_exact(32)
        .zip(b.chunks_exact(32))
        .take_while(|(x, y)| x == y)
        .count()
        * 32;
    n + a[n..]
        .iter()
        .zip(&b[n..])
        .take_while(|(x, y)| x == y)
        .count()
}

enum Aligned {
    Done,
    Replacement,
    Shift { at: usize, resume: Alignment },
}

#[derive(Clone)]
struct Change {
    source: Range<usize>,
    target: Range<usize>,
}

// A shifted run in an equal-length section may be a real field copied to
// another slot. Compare against the original local scan before keeping it.
// The counter reuses the writer's exact varint, merge and capacity decisions.
#[derive(Clone)]
struct Cursor {
    size: usize,
    previous: usize,
    pending: Option<Change>,
    remaining: u32,
}

struct Builder<'a> {
    target: &'a [u8],
    search: Search,
    body: Option<Vec<u8>>,
    cursor: Cursor,
    displaced: bool,
    limit: usize,
}

impl Builder<'_> {
    fn counter(&self, cursor: Cursor) -> Self {
        Self {
            target: self.target,
            search: Search::LOCAL,
            body: None,
            cursor,
            displaced: false,
            limit: self.limit,
        }
    }
    /// Forgo a patch when the instruction budget runs out or its raw
    /// description would be larger than the entire replacement.
    fn flush(&mut self) -> Result<bool> {
        let Some(change) = self.cursor.pending.take() else {
            return Ok(true);
        };
        if self.cursor.remaining == 0 {
            return Ok(false);
        }
        self.cursor.remaining -= 1;
        let mut prefix = [0u8; 15];
        let mut n = number(
            (change.source.start - self.cursor.previous) as u32,
            &mut prefix,
        );
        n += number(change.source.len() as u32, &mut prefix[n..]);
        n += number(change.target.len() as u32, &mut prefix[n..]);
        let literal = &self.target[change.target];
        let Some(end) = self
            .cursor
            .size
            .checked_add(n)
            .and_then(|s| s.checked_add(literal.len()))
            .filter(|s| *s <= self.limit)
        else {
            return Ok(false);
        };
        if let Some(body) = &mut self.body {
            if body.capacity() < end {
                let capacity = end
                    .max(body.capacity().saturating_mul(2))
                    .max(64)
                    .min(self.limit);
                body.try_reserve_exact(capacity - body.len())
                    .map_err(|_| Error::Allocation)?;
            }
            body.extend_from_slice(&prefix[..n]);
            body.extend_from_slice(literal);
        }
        self.cursor.size = end;
        self.cursor.previous = change.source.end;
        Ok(true)
    }

    fn change(&mut self, source: Range<usize>, target: Range<usize>) -> Result<bool> {
        // It costs at least three bytes to start a new instruction.
        if let Some(prev) = &mut self.cursor.pending
            && source.start - prev.source.end <= 3
        {
            prev.source.end = source.end;
            prev.target.end = target.end;
            return Ok(true);
        }
        if !self.flush()? {
            return Ok(false);
        }
        self.cursor.pending = Some(Change { source, target });
        Ok(true)
    }

    fn section(
        &mut self,
        engine: &Engine,
        old: &[u8],
        source_start: usize,
        target_start: usize,
        new_len: usize,
    ) -> Result<bool> {
        engine.checkpoint()?;
        let new = &self.target[target_start..target_start + new_len];
        if old == new {
            return Ok(true);
        }
        let prefix = common_prefix(old, new);
        let suffix = common_suffix(&old[prefix..], &new[prefix..]);
        let old = &old[..old.len() - suffix];
        let new = &new[..new.len() - suffix];
        self.displaced = false;
        let before = self.cursor.clone();
        let run =
            |writer: &mut Self| writer.scan(engine, old, new, prefix, source_start, target_start);
        let usable = run(self)?;
        if !self.displaced {
            return Ok(usable);
        }

        // Include any pending instruction in both prices, even if it began
        // in a preceding section. A short alternative can also rescue an
        // attempt that exhausted the script or instruction limit.
        let mut shifted = self.counter(self.cursor.clone());
        let mut local = self.counter(before.clone());
        if usable && shifted.flush()? {
            local.limit = shifted.cursor.size;
        }
        if run(&mut local)? && local.flush()? {
            if let Some(bytes) = &mut self.body {
                bytes.truncate(before.size);
            }
            self.cursor = before;
            let budget = std::mem::replace(&mut self.search, Search::LOCAL);
            let result = run(self);
            self.search = budget;
            return result;
        }
        Ok(usable)
    }

    fn scan(
        &mut self,
        engine: &Engine,
        old: &[u8],
        new: &[u8],
        prefix: usize,
        source_start: usize,
        target_start: usize,
    ) -> Result<bool> {
        let (mut source_pos, mut target_pos) = (prefix, prefix);
        let mut previous = None;
        loop {
            let (source_tail, target_tail) = (&old[source_pos..], &new[target_pos..]);
            if source_tail.is_empty() && target_tail.is_empty() {
                return Ok(true);
            }
            let equal = source_tail.len() == target_tail.len();
            let numeric =
                equal && (source_tail.len() < 48 || source_tail[8..16] == target_tail[8..16]);
            let shifted = if !equal {
                self.search
                    .shift(engine, source_tail, target_tail, &mut previous)?
            } else if numeric {
                None
            } else {
                local(source_tail, target_tail)
            };
            let (at, resume) = match shifted {
                Some(hit) => (0, hit),
                None if equal => match self.equal_width(
                    engine,
                    source_tail,
                    source_start + source_pos,
                    target_start + target_pos,
                )? {
                    Aligned::Done => return Ok(true),
                    Aligned::Replacement => return Ok(false),
                    Aligned::Shift { at, resume } => (at, resume),
                },
                None => {
                    return self.change(
                        source_start + source_pos..source_start + old.len(),
                        target_start + target_pos..target_start + new.len(),
                    );
                }
            };
            if !self.change(
                source_start + source_pos + at..source_start + source_pos + resume.source,
                target_start + target_pos + at..target_start + target_pos + resume.target,
            )? {
                return Ok(false);
            }
            engine.checkpoint()?;
            let same = common_prefix(&source_tail[resume.source..], &target_tail[resume.target..]);
            source_pos += resume.source + same;
            target_pos += resume.target + same;
        }
    }

    fn equal_width(
        &mut self,
        engine: &Engine,
        old: &[u8],
        source_start: usize,
        target_start: usize,
    ) -> Result<Aligned> {
        let mut look_for_shift = self.search.probes > 0;
        let bytes = &self.target[target_start..target_start + old.len()];
        let (prior, tail) = old.as_chunks::<8>();
        let (new, rest) = bytes.as_chunks::<8>();
        for (i, (&x, &y)) in prior.iter().zip(new).enumerate() {
            if i % 8192 == 0 {
                engine.checkpoint()?;
            }
            let diff = u64::from_le_bytes(x) ^ u64::from_le_bytes(y);
            if diff != 0 {
                let lo = i * 8 + diff.trailing_zeros() as usize / 8;
                // Four differing words in a row can be an insert followed
                // by a later deletion of the same length.
                if look_for_shift
                    && prior.len() - i >= 4
                    && (1..4).all(|k| prior[i + k] != new[i + k])
                {
                    look_for_shift = false;
                    if let Some(hit) = self.search.find(engine, &old[lo..], &bytes[lo..])?
                        && hit.source != hit.target
                    {
                        self.displaced = true;
                        return Ok(Aligned::Shift {
                            at: lo,
                            resume: Alignment {
                                source: lo + hit.source,
                                target: lo + hit.target,
                            },
                        });
                    }
                }
                let hi = i * 8 + 8 - diff.leading_zeros() as usize / 8;
                if !self.change(
                    source_start + lo..source_start + hi,
                    target_start + lo..target_start + hi,
                )? {
                    return Ok(Aligned::Replacement);
                }
            }
        }
        let start = prior.len() * 8;
        for (i, (old, new)) in tail.iter().zip(rest).enumerate() {
            let at = start + i;
            if old != new
                && !self.change(
                    source_start + at..source_start + at + 1,
                    target_start + at..target_start + at + 1,
                )?
            {
                return Ok(Aligned::Replacement);
            }
        }
        Ok(Aligned::Done)
    }
}

pub(super) fn build(
    engine: &Engine,
    base: &super::Base<'_>,
    next: &super::Base<'_>,
    search: Search,
) -> Result<Option<Vec<u8>>> {
    let (old, new) = (base.bytes, next.bytes);
    let limits = engine.limits();
    let mut writer = Builder {
        target: new,
        search: search.bounded(limits.max_working_bytes - new.len()),
        body: Some(Vec::new()),
        cursor: Cursor {
            size: 0,
            previous: 0,
            pending: None,
            remaining: limits.max_chunks,
        },
        displaced: false,
        limit: new.len().saturating_sub(1).min(limits.max_intermediate),
    };
    if base.lengths.is_empty() || base.lengths.len() != next.lengths.len() {
        if !writer.section(engine, old, 0, 0, new.len())? {
            return Ok(None);
        }
    } else {
        let (mut source_start, mut target_start) = (0, 0);
        for (&source_len, &target_len) in base.lengths.iter().zip(&next.lengths) {
            if !writer.section(
                engine,
                &old[source_start..source_start + source_len],
                source_start,
                target_start,
                target_len,
            )? {
                return Ok(None);
            }
            source_start += source_len;
            target_start += target_len;
        }
    }
    if !writer.flush()? {
        return Ok(None);
    }
    Ok(writer.body)
}

pub(super) fn apply(engine: &Engine, base: &[u8], body: &[u8], n: usize) -> Result<Vec<u8>> {
    let limits = engine.limits();
    let mut source = Input(base);
    let mut script = Input(body);
    let mut remaining = limits.max_chunks;
    let mut out = Vec::new();
    out.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
    while !script.0.is_empty() {
        engine.checkpoint()?;
        remaining = remaining.checked_sub(1).ok_or(Error::Limit("edit count"))?;
        let copy = read(&mut script)?;
        let skip = read(&mut script)?;
        let insert = read(&mut script)?;
        if (skip == 0 && insert == 0) || copy > n - out.len() || insert > n - out.len() - copy {
            return Err(Error::Invalid("edit coverage"));
        }
        out.extend_from_slice(source.bytes(copy)?);
        source.bytes(skip)?;
        out.extend_from_slice(script.bytes(insert)?);
    }
    if source.0.len() != n - out.len() {
        return Err(Error::Invalid("edit tail"));
    }
    out.extend_from_slice(source.0);
    Ok(out)
}
