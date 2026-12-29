use super::{Revision, Scope};
use crate::{Digest, Error, Result};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Key {
    Block(Scope, Digest),
    Dictionary(Scope, Digest),
    Manifest(Revision),
    Recipe(Scope, Digest),
}

/// Trusted backend contract. Enforce the read cap before allocation. Creation is
/// atomic and immutable. Return true only for a new object, false for identical
/// existing bytes, and Conflict for any other bytes at that key.
pub trait Store {
    fn get(&self, key: Key, cap: usize) -> Result<Vec<u8>>;
    /// Retrieve a literal required by a view, even when an original has
    /// an identical block. Stores with separate placements must check the
    /// literal copy. Store adapters must forward this method when wrapping one.
    fn get_literal(&self, scope: Scope, hash: Digest, cap: usize) -> Result<Vec<u8>> {
        self.get(Key::Block(scope, hash), cap)
    }
    fn create(&mut self, key: Key, bytes: &[u8]) -> Result<bool>;
}

#[derive(Default)]
pub struct MemoryStore {
    objects: BTreeMap<Key, Vec<u8>>,
}
impl Store for MemoryStore {
    fn get(&self, key: Key, cap: usize) -> Result<Vec<u8>> {
        let bytes = self.objects.get(&key).ok_or(Error::Missing)?;
        if bytes.len() > cap {
            return Err(Error::Limit("stored object"));
        }
        Ok(bytes.clone())
    }
    fn create(&mut self, key: Key, bytes: &[u8]) -> Result<bool> {
        if let Some(old) = self.objects.get(&key) {
            if old != bytes {
                return Err(Error::Conflict);
            }
            return Ok(false);
        }
        self.objects.insert(key, bytes.to_vec());
        Ok(true)
    }
}

impl Key {
    pub fn scope(self) -> Scope {
        match self {
            Self::Block(s, _) | Self::Dictionary(s, _) | Self::Recipe(s, _) => s,
            Self::Manifest(revision) => revision.scope,
        }
    }
}

/// Opt in only when the backend supports an exclusive, consistent inventory
/// throughout review and removal. Include every object in the requested scope
/// exactly once or fail. Removal compares the current contents before unlinking.
/// These administrative methods are for the trusted storage owner only.
pub trait ManagedStore: Store {
    fn scan(&self, scope: Scope, visit: &mut dyn FnMut(Key, u64) -> Result<()>) -> Result<()>;
    fn remove_matching(&mut self, key: Key, expected: crate::Identity) -> Result<()>;
}

impl ManagedStore for MemoryStore {
    fn scan(&self, scope: Scope, visit: &mut dyn FnMut(Key, u64) -> Result<()>) -> Result<()> {
        for (&key, bytes) in &self.objects {
            if key.scope() == scope {
                visit(key, bytes.len() as u64)?;
            }
        }
        Ok(())
    }
    fn remove_matching(&mut self, key: Key, expected: crate::Identity) -> Result<()> {
        expected.verify(self.objects.get(&key).ok_or(Error::Missing)?)?;
        self.objects.remove(&key);
        Ok(())
    }
}

/// Check the complete stored extent without decoding or allocating a whole frame.
pub(super) fn verify_at(
    source: &mut (impl std::io::Read + std::io::Seek),
    start: u64,
    expected: crate::Identity,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    use sha2::{Digest as _, Sha256};
    check()?;
    if source.seek(std::io::SeekFrom::Start(start))? != start {
        return Err(Error::Integrity);
    }
    let mut left = expected.len;
    let mut scratch = [0u8; 32 << 10];
    let mut hash = Sha256::new();
    while left > 0 {
        let n = left.min(scratch.len() as u64) as usize;
        crate::archive::read_exact_checked(source, &mut scratch[..n], &check)?;
        hash.update(&scratch[..n]);
        left -= n as u64;
    }
    if crate::Digest::from(hash.finalize()) != expected.digest {
        return Err(Error::Integrity);
    }
    check()
}
