use crate::{Engine, Result};

/// Writer-only settings for finding a matching run beyond the short local
/// anchors. Shared across all sections of one patch. Exhaustion is ordinary
/// fallback, never a reason to trust a shorter or unverified match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Search {
    /// Positions to consider at the start of each changed interval, per side.
    /// Zero keeps only the original local search.
    pub window: u16,
    /// Total additional probes (table inserts, lookups and predictions).
    /// Each lookup checks at most one candidate of 128 bytes. Set to zero
    /// to disable the optional search. This excludes the local comparison.
    pub probes: u32,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            window: 2048,
            probes: 32 * 1024,
        }
    }
}

/// Beginning of a verified matching run in each input.
#[derive(Clone, Copy)]
pub(super) struct Alignment {
    pub source: usize,
    pub target: usize,
}

const SLOTS: usize = 256;
const EMPTY: u16 = u16::MAX;
const MATCH: usize = 24;
// Require more evidence than local anchors for larger or unexpected shifts.
const CONFIRM: usize = 128;

impl Search {
    /// Use only short local anchors and the ordinary equal-width scan.
    pub const LOCAL: Self = Self {
        window: 0,
        probes: 0,
    };

    pub(super) fn bounded(self, room: usize) -> Self {
        if self.window == 0 || self.probes == 0 || room < std::mem::size_of::<[u16; SLOTS]>() {
            Self::LOCAL
        } else {
            self
        }
    }

    /// Repeated edits in one section often have similar displacements.
    /// Check just beyond the last edit widths, first on that displacement
    /// and then up to 32 bytes either side. No prior bytes are retained.
    fn predict(&mut self, old: &[u8], new: &[u8], last: Alignment) -> Option<Alignment> {
        const RADIUS: usize = 32;
        let limit = usize::from(self.window);
        let i = last.source.checked_add(RADIUS).filter(|&x| x < limit)?;
        let center = last.target.checked_add(RADIUS).filter(|&x| x < limit)?;
        let source = old.get(i..i + CONFIRM)?;
        for delta in 0..=RADIUS * 2 {
            let j = if delta.is_multiple_of(2) {
                center - delta / 2
            } else {
                center + delta.div_ceil(2)
            };
            if j >= limit {
                continue;
            }
            let Some(bytes) = new.get(j..j + CONFIRM) else {
                continue;
            };
            self.probes = self.probes.checked_sub(1)?;
            if bytes == source {
                return Some(extend(old, new, (i, j)));
            }
        }
        None
    }

    pub(super) fn shift(
        &mut self,
        engine: &Engine,
        old: &[u8],
        new: &[u8],
        previous: &mut Option<Alignment>,
    ) -> Result<Option<Alignment>> {
        if let Some(hint) = previous.take()
            && let Some(hit) = self.predict(old, new, hint)
        {
            *previous = Some(hit);
            return Ok(*previous);
        }
        if let Some(hit) = local(old, new) {
            return Ok(Some(hit));
        }
        *previous = self.find(engine, old, new)?;
        Ok(*previous)
    }

    /// Sample a short prefix of the previous response, then check every
    /// target position in the window. A collision can hide a match.
    pub(super) fn find(
        &mut self,
        engine: &Engine,
        old: &[u8],
        new: &[u8],
    ) -> Result<Option<Alignment>> {
        if self.probes == 0 || self.window == 0 || old.len() < CONFIRM || new.len() < CONFIRM {
            return Ok(None);
        }
        let positions = usize::from(self.window);
        let prior = (old.len() - CONFIRM + 1).min(positions);
        let stride = prior.div_ceil(SLOTS / 2).max(8);
        let count = prior.div_ceil(stride) as u32;
        if count >= self.probes {
            self.probes = 0;
            return Ok(None);
        }
        self.probes -= count;
        let mut table = [EMPTY; SLOTS];
        for i in (0..prior).step_by(stride).rev() {
            table[bucket(&old[i..])] = i as u16;
        }
        let scan = (new.len() - CONFIRM + 1)
            .min(positions)
            .min(self.probes as usize);
        let mut closest = None;
        let mut distance = positions;
        for j in 0..scan {
            // Nothing farther along the target can be a nearer alignment.
            if j >= distance {
                break;
            }
            if j.is_multiple_of(1024) {
                engine.checkpoint()?;
            }
            self.probes -= 1;
            let i = usize::from(table[bucket(&new[j..])]);
            if i < distance && old[i..i + CONFIRM] == new[j..j + CONFIRM] {
                distance = i.max(j);
                // Repeated fixed fields can match at many displacements.
                // Keep the normal equal-width scan if alignment has already
                // recovered by the later of these two positions.
                if old.len() == new.len()
                    && old[distance..distance + CONFIRM] == new[distance..distance + CONFIRM]
                {
                    return Ok(None);
                }
                closest = Some((i, j));
            }
        }
        // Extend only the selected match, so collisions never cause repeated
        // backward scans. Literal gaps and verified equal runs stay monotone.
        Ok(closest.map(|hit| extend(old, new, hit)))
    }
}

fn extend(old: &[u8], new: &[u8], (i, j): (usize, usize)) -> Alignment {
    let back = common_suffix(&old[..i], &new[..j]);
    Alignment {
        source: i - back,
        target: j - back,
    }
}

fn bucket(bytes: &[u8]) -> usize {
    let word = u64::from_le_bytes(bytes[..8].try_into().unwrap());
    (word.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize
}

pub(super) fn common_suffix(a: &[u8], b: &[u8]) -> usize {
    let n = a
        .rchunks_exact(32)
        .zip(b.rchunks_exact(32))
        .take_while(|(x, y)| x == y)
        .count()
        * 32;
    n + a[..a.len() - n]
        .iter()
        .rev()
        .zip(b[..b.len() - n].iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
}

/// Sample a few anchors just past a mismatch. Only accept a verified run of at
/// least 24 bytes. Every hit advances both cursors by at least that much.
pub(super) fn local(old: &[u8], new: &[u8]) -> Option<Alignment> {
    if new.len() < MATCH {
        return None;
    }
    for at in [0usize, 4, 12, 24, 48, 96, 160] {
        let needle = old.get(at..at + MATCH)?;
        let hi = (at + 64).min(new.len() - MATCH);
        let lo = at.saturating_sub(64);
        if lo > hi {
            break;
        }
        let index = if new.get(at..at + MATCH) == Some(needle) {
            at
        } else {
            let Some(i) = (lo..=hi)
                .find(|&n| new[n..n + 8] == needle[..8] && new[n + 8..n + MATCH] == needle[8..])
            else {
                continue;
            };
            i
        };
        return Some(extend(old, new, (at, index)));
    }
    None
}
