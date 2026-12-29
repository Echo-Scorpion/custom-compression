//! SIX2 puts the first word of each partition in the directory. Other
//! words share a byte prefix. Equal strides collapse into counted runs.
use super::super::{Input, Search, ordinal};
use super::{Encoded, List, Vocabulary, variable};
use crate::{Error, Result};

struct Body {
    data: Vec<u8>,
    cap: usize,
}
impl Body {
    fn reserve(&mut self, len: usize) -> Result<()> {
        if len > self.cap.saturating_sub(self.data.len()) {
            return Err(Error::Limit("partition or index bytes"));
        }
        self.data.try_reserve(len).map_err(|_| Error::Allocation)
    }
    fn number(&mut self, value: u32) -> Result<()> {
        self.reserve(((32 - value.leading_zeros()).max(1)).div_ceil(7) as usize)?;
        variable(&mut self.data, value);
        Ok(())
    }
    fn name(&mut self, previous: &[u8], word: &[u8]) -> Result<()> {
        let prefix = previous
            .iter()
            .zip(word)
            .take_while(|(a, b)| a == b)
            .count();
        let tail = &word[prefix..];
        self.reserve(2 + tail.len())?;
        self.data.extend([prefix as u8, tail.len() as u8]);
        self.data.extend_from_slice(tail);
        Ok(())
    }
    fn run(&mut self, n: u32, (delta, duration): (u32, Option<u32>)) -> Result<()> {
        self.number(n)?;
        self.number(delta)?;
        if let Some(ms) = duration {
            self.number(ms)?;
        }
        Ok(())
    }
    fn postings(&mut self, list: &List, timed: bool) -> Result<()> {
        self.number(list.count)?;
        if list.count == 1 {
            self.reserve(list.bytes.len())?;
            self.data.extend_from_slice(&list.bytes);
            return Ok(());
        }
        let mut input = Input(&list.bytes);
        let mut step = || -> Result<_> {
            Ok((
                input.variable()?,
                if timed { Some(input.variable()?) } else { None },
            ))
        };
        let mut previous = step()?;
        let mut n = 1;
        for _ in 1..list.count {
            let now = step()?;
            if now != previous {
                self.run(n, previous)?;
                n = 0;
                previous = now;
            }
            n += 1;
        }
        self.run(n, previous)?;
        input.finish()
    }
}

impl Vocabulary {
    pub(super) fn sorted(
        self,
        search: &Search<'_>,
        check: impl Fn() -> Result<()>,
    ) -> Result<Encoded> {
        let limits = search.limits;
        let cap = limits.max_index_bytes.min(u32::MAX as usize);
        let n = self.terms.len();
        let k = usize::from(search.partitions).min(n);
        let mut words = Vec::new();
        words.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
        words.extend(self.terms);
        words.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let first = |part| words[ordinal(part, k, n)].0.as_bytes();
        let offsets = 24..24 + 4 * k;
        let header = offsets.end + (0..k).map(|p| 1 + first(p).len()).sum::<usize>();
        if header > cap {
            return Err(Error::Limit("index bytes"));
        }
        let mut data = Vec::new();
        data.try_reserve_exact(header)
            .map_err(|_| Error::Allocation)?;
        search.write_header(&mut data, self.locations, n, self.postings);
        data.extend_from_slice(&(header as u32).to_le_bytes());
        data.resize(offsets.end, 0);
        for p in 0..k {
            let word = first(p);
            data.push(word.len() as u8);
            data.extend_from_slice(word);
        }
        let mut body = Body { data, cap };
        for p in 0..k {
            check()?;
            body.cap = cap.min(body.data.len().saturating_add(limits.max_partition_bytes));
            let group = &words[ordinal(p, k, n)..ordinal(p + 1, k, n)];
            let mut previous = None;
            for (word, list) in group {
                if let Some(last) = previous {
                    body.name(last, word.as_bytes())?;
                }
                body.postings(list, search.track.is_some())?;
                previous = Some(word.as_bytes());
            }
            let end = body.data.len() as u32;
            let slot = offsets.start + 4 * p;
            body.data[slot..slot + 4].copy_from_slice(&end.to_le_bytes());
        }
        Ok(Encoded {
            bytes: body.data,
            header,
            offsets,
        })
    }
}
