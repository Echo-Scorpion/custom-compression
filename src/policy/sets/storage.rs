//! Convert a flat inventory into one charge per distinct set of owners.
use super::{Memory, Object, Representation, WIDTH, members};
use crate::{Engine, Error, Result};

struct Claim {
    object: Object,
    owner: u64, // zero denotes independently required storage
}
#[derive(Clone, Copy)]
struct Charge {
    owners: u64,
    bytes: u128,
}

pub(super) struct Storage {
    pub required: u128,
    pub full: [u128; WIDTH],
    already_required: [u128; WIDTH],
    charges: Vec<Charge>,
}

impl Storage {
    pub fn new(
        engine: &Engine,
        memory: &mut Memory,
        catalog: &[Representation<'_>],
        always: &[Object],
        count: usize,
    ) -> Result<Self> {
        let mut claims = memory.vector(count)?;
        let mut charges = memory.vector(count + catalog.len())?;
        let mut already_required = [0u128; WIDTH];
        let mut full = [0u128; WIDTH];
        for (owner, objects) in std::iter::once((0, always)).chain(
            catalog
                .iter()
                .enumerate()
                .map(|(i, r)| (1u64 << i, r.objects)),
        ) {
            for &object in objects {
                if claims.len().is_multiple_of(256) {
                    engine.checkpoint()?;
                }
                claims.push(Claim { object, owner });
            }
        }
        // There are at most usize::MAX charges of at most u64::MAX each.
        // Deduplication and pruning cannot increase that sum.
        for (i, r) in catalog.iter().enumerate() {
            full[i] = u128::from(r.unique_bytes);
            charges.push(Charge {
                owners: 1 << i,
                bytes: full[i],
            });
        }
        let key = |c: &Claim| (c.object.scope, c.object.identity.digest);
        claims.sort_unstable_by_key(key);
        let mut required = 0;
        for group in claims.chunk_by(|a, b| key(a) == key(b)) {
            engine.checkpoint()?;
            let len = group[0].object.identity.len;
            let bytes = u128::from(len);
            let mut owners = 0u64;
            let mut mandatory = false;
            for c in group {
                if c.object.identity.len != len {
                    return Err(Error::Invalid("object length"));
                }
                owners |= c.owner;
                mandatory |= c.owner == 0;
            }
            for i in members(owners) {
                full[i] += bytes;
                if mandatory {
                    already_required[i] += bytes;
                }
            }
            if mandatory {
                required += bytes;
            } else {
                charges.push(Charge { owners, bytes });
            }
        }
        // Equal owner masks have exactly the same effect on every candidate set.
        charges.sort_unstable_by_key(|c| c.owners);
        let mut used = 0;
        for i in 0..charges.len() {
            let cost = charges[i];
            if cost.bytes == 0 {
                continue;
            }
            if used > 0 && charges[used - 1].owners == cost.owners {
                charges[used - 1].bytes += cost.bytes;
            } else {
                charges[used] = cost;
                used += 1;
            }
        }
        charges.truncate(used);
        engine.checkpoint()?;
        Ok(Self {
            required,
            full,
            already_required,
            charges,
        })
    }

    pub fn single(&self, index: usize) -> u128 {
        self.required + (self.full[index] - self.already_required[index])
    }

    pub fn owner_sets(&self) -> impl Iterator<Item = u64> + '_ {
        self.charges.iter().map(|charge| charge.owners)
    }
    pub fn terms(&self) -> usize {
        self.charges.len()
    }
    pub fn total(&self, selected: u64) -> u128 {
        self.required
            + self
                .charges
                .iter()
                .filter(|c| c.owners & selected != 0)
                .map(|c| c.bytes)
                .sum::<u128>()
    }
}
