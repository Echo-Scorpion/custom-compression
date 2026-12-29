use super::super::{Input, Location, MAX_TERM, Search, SearchResult, ordinal};
use super::{Directory, canonical};
use crate::{Error, Result};
use std::ops::Range;

pub(super) struct Keys {
    bytes: Vec<u8>,
    spans: Vec<Range<usize>>,
}
impl Keys {
    pub(super) fn capacity_bytes(&self) -> usize {
        self.bytes.capacity().saturating_add(
            self.spans
                .capacity()
                .saturating_mul(size_of::<Range<usize>>()),
        )
    }

    pub(super) fn read(src: &mut Input<'_>, groups: usize) -> Result<Self> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(src.0.len())
            .map_err(|_| Error::Allocation)?;
        let mut spans = Vec::new();
        spans
            .try_reserve_exact(groups)
            .map_err(|_| Error::Allocation)?;
        let mut previous = "";
        for _ in 0..groups {
            let len = src.byte()? as usize;
            let key = std::str::from_utf8(src.take(len)?)
                .map_err(|_| Error::Invalid("search separator"))?;
            if key <= previous || !canonical(key) {
                return Err(Error::Invalid("separator order"));
            }
            let start = bytes.len();
            bytes.extend_from_slice(key.as_bytes());
            spans.push(start..bytes.len());
            previous = key;
        }
        Ok(Self { bytes, spans })
    }

    pub(super) fn select(&self, target: &str) -> Option<usize> {
        self.spans
            .partition_point(|r| &self.bytes[r.clone()] <= target.as_bytes())
            .checked_sub(1)
    }

    pub(super) fn lookup(
        &self,
        search: &Search<'_>,
        directory: &Directory,
        data: &[u8],
        part: usize,
        target: &str,
        out: &mut SearchResult,
    ) -> Result<()> {
        let mut input = Input(data);
        let n = directory.terms as usize;
        let k = self.spans.len();
        let terms = ordinal(part + 1, k, n) - ordinal(part, k, n);
        let mut word = [0u8; MAX_TERM];
        let first = &self.bytes[self.spans[part].clone()];
        let upper = self.spans.get(part + 1).map(|r| &self.bytes[r.clone()]);
        word[..first.len()].copy_from_slice(first);
        let mut len = first.len();
        let mut postings = 0u32;
        for i in 0..terms {
            if i != 0 {
                let prefix = input.byte()? as usize;
                let size = input.byte()? as usize;
                if prefix > len || size == 0 || prefix + size > MAX_TERM {
                    return Err(Error::Invalid("word length"));
                }
                let suffix = input.take(size)?;
                // The exact common prefix must end at the first differing byte.
                if prefix < len && suffix[0] <= word[prefix] {
                    return Err(Error::Invalid("key order"));
                }
                len = prefix + size;
                word[prefix..len].copy_from_slice(suffix);
                let name =
                    std::str::from_utf8(&word[..len]).map_err(|_| Error::Invalid("key UTF-8"))?;
                if !canonical(name) || upper.is_some_and(|end| name.as_bytes() >= end) {
                    return Err(Error::Invalid("partition key"));
                }
            }
            let count = input.variable()?;
            if count == 0 || count > directory.locations {
                return Err(Error::Invalid("posting count"));
            }
            postings = postings
                .checked_add(count)
                .filter(|&p| p <= directory.postings - (n - terms) as u32)
                .ok_or(Error::Invalid("partition count"))?;
            read_list(
                &mut input,
                count,
                search,
                (&word[..len] == target.as_bytes()).then_some(&mut *out),
            )?;
        }
        directory.reconcile(terms as u32, postings)?;
        input.finish()
    }
}

// Validate an entire run with checked arithmetic. Materialize only the
// requested term's visible addresses up to the caller's hit limit.
fn read_list(
    src: &mut Input<'_>,
    count: u32,
    search: &Search<'_>,
    mut output: Option<&mut SearchResult>,
) -> Result<()> {
    let mut remaining = count;
    let mut previous = 0u32;
    let mut last = None;
    while remaining > 0 {
        let n = if count == 1 { 1 } else { src.variable()? };
        let delta = src.variable()?;
        let duration = if search.track.is_some() {
            src.variable()?
        } else {
            0
        };
        if n == 0
            || n > remaining
            || last == Some((delta, duration))
            || (search.track.is_some() && duration == 0)
        {
            return Err(Error::Invalid("location run"));
        }
        let width = delta
            .checked_add(duration)
            .filter(|&w| w > 0)
            .ok_or(Error::Invalid("address stride"))?;
        let end = width
            .checked_mul(n)
            .and_then(|len| previous.checked_add(len))
            .ok_or(Error::Invalid("address overflow"))?;
        if search
            .track
            .is_some_and(|track| u64::from(end) > track.duration_ms())
        {
            return Err(Error::Invalid("cue after end"));
        }
        if let Some(out) = output.as_deref_mut() {
            let limit = search.limits.max_hits;
            let take = (n as usize).min(limit - out.locations.len());
            let mut pos = previous;
            for _ in 0..take {
                pos += width;
                out.push(
                    if duration == 0 {
                        Location::Page(pos)
                    } else {
                        Location::Interval {
                            start_ms: u64::from(pos - duration),
                            end_ms: u64::from(pos),
                        }
                    },
                    limit,
                )?;
            }
            out.truncated |= take < n as usize;
        }
        last = Some((delta, duration));
        previous = end;
        remaining -= n;
    }
    Ok(())
}
