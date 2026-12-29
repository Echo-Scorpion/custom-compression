//! Bounded, fallible scratch and result allocation for offline planners.
use crate::{Engine, Error, Result};

// Conservative cumulative vector charge. Count earlier scratch even after release.
pub(crate) struct Memory {
    remaining: usize,
    reason: &'static str,
}
impl Memory {
    pub(crate) fn new(engine: &Engine, label: &'static str) -> Self {
        Self {
            remaining: engine.limits().max_working_bytes,
            reason: label,
        }
    }
    pub(crate) fn vector<T>(&mut self, len: usize) -> Result<Vec<T>> {
        let cap = self.remaining / size_of::<T>().max(1);
        if len > cap {
            return Err(Error::Limit(self.reason));
        }
        let mut v = Vec::new();
        v.try_reserve_exact(len).map_err(|_| Error::Allocation)?;
        if v.capacity() > cap {
            return Err(Error::Limit(self.reason));
        }
        self.remaining -= v.capacity() * size_of::<T>();
        Ok(v)
    }
}
