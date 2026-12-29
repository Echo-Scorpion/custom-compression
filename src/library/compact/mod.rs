//! Read-only placement of one exact layout in a single seekable file.
mod index;
mod recipes;
mod stage;

use super::{Key, Pin, Store};
use crate::{Control, Digest, Engine, Error, Result, archive};
use index::Directory;
use std::{
    io::{Read, Seek, SeekFrom},
    sync::Mutex,
};

fn reserve_table<T>(table: &mut Vec<T>, extra: usize, cap: usize) -> Result<()> {
    let max = cap / size_of::<T>();
    if extra > max.saturating_sub(table.len()) {
        return Err(Error::Limit("compact tables"));
    }
    table
        .try_reserve_exact(extra)
        .map_err(|_| Error::Allocation)?;
    if table.capacity() > max {
        return Err(Error::Limit("compact tables"));
    }
    Ok(())
}

/// Keep this in a protected catalog separately from the file. No access is implied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactBinding {
    pub pin: Pin,
    /// SHA-256 of the complete CCL1 directory, including its header.
    pub directory: Digest,
}

/// Placement caps. The ordinary limits on blocks, manifests and reads still apply.
#[derive(Clone, Copy, Debug)]
pub struct CompactLimits {
    pub max_file_bytes: u64,
    pub max_views: usize,
    /// Total logical output of all selected views, including repeats.
    pub max_view_bytes: u64,
    /// Source store bytes fetched for staging, including any dual-role copies.
    pub max_input_bytes: u64,
    /// Cumulative block bytes decoded during staging verification.
    pub max_decoded_bytes: u64,
    pub max_directory_bytes: usize,
    /// Directory, temporary parsed tables and lookup tables during construction.
    pub max_table_bytes: usize,
}
impl Default for CompactLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 80 << 30,
            max_views: 64,
            max_view_bytes: 64 << 30,
            max_input_bytes: 160 << 30,
            max_decoded_bytes: 128 << 30,
            max_directory_bytes: 16 << 20,
            max_table_bytes: 64 << 20,
        }
    }
}

/// A freshly written and read-back layout. Make the private file durable and
/// recheck authority before publishing the file and protected catalog together.
#[derive(Clone, Copy, Debug)]
pub struct CompactLayout {
    pub binding: CompactBinding,
    pub directory_bytes: usize,
    pub file_bytes: u64,
    /// Distinct dictionary and frame objects, excluding metadata.
    pub objects: usize,
    pub input_bytes: u64,
    pub view_bytes: u64,
    pub decoded_bytes: u64,
}

/// Privileged read-only backend. Keep the file immutable. Share one serialized
/// cursor or open independent handles. Consumers should receive approved output
/// from Library, never unrestricted access to this backend or file.
pub struct CompactStore<R> {
    binding: CompactBinding,
    directory: Directory,
    file: Mutex<R>,
    control: Option<Control>,
}

impl<R: Read + Seek> CompactStore<R> {
    /// Verify metadata and exact file length. Library checks individual
    /// dependencies as they are used. This operation reads no block payload.
    pub fn open(
        engine: &Engine,
        binding: CompactBinding,
        mut file: R,
        limits: CompactLimits,
    ) -> Result<Self> {
        engine.checkpoint()?;
        let directory = Directory::open(engine, binding, &mut file, limits)?;
        engine.checkpoint()?;
        Ok(Self {
            binding,
            directory,
            file: Mutex::new(file),
            control: engine.control(),
        })
    }

    /// Retained vector capacities. Excludes the caller's file and in-flight reads.
    pub fn table_capacity_bytes(&self) -> usize {
        self.directory.capacity()
    }

    /// Privileged physical audit. Check the directory and every stored object,
    /// even if no recent read used it. The return value is the full file length.
    /// For logical recovery also restore the original and each approved view.
    pub fn verify_storage(&self) -> Result<u64> {
        use super::store::verify_at;
        self.check()?;
        let mut file = self
            .file
            .lock()
            .map_err(|_| Error::Invalid("compact cursor"))?;
        let size = self.directory.file_bytes;
        if file.seek(SeekFrom::End(0))? != size {
            return Err(Error::Integrity);
        }
        let check = || self.check();
        verify_at(
            &mut *file,
            0,
            crate::Identity {
                len: self.directory.raw.len() as u64,
                digest: self.binding.directory,
            },
            check,
        )?;
        for object in &self.directory.objects {
            verify_at(
                &mut *file,
                object.offset,
                crate::Identity {
                    len: object.stored.into(),
                    digest: object.hash,
                },
                check,
            )?;
        }
        if file.seek(SeekFrom::End(0))? != size {
            return Err(Error::Integrity);
        }
        self.check()?;
        Ok(size)
    }

    fn check(&self) -> Result<()> {
        self.control.as_ref().map_or(Ok(()), Control::check)
    }

    fn fetch(&self, offset: u64, size: usize, cap: usize) -> Result<Vec<u8>> {
        if size > cap {
            return Err(Error::Limit("stored object"));
        }
        let mut file = self
            .file
            .lock()
            .map_err(|_| Error::Invalid("compact cursor"))?;
        self.check()?;
        if file.seek(SeekFrom::Start(offset))? != offset {
            return Err(Error::Integrity);
        }
        let mut bytes = crate::buffer(size)?;
        archive::read_exact_checked(&mut *file, &mut bytes, || self.check())?;
        self.check()?;
        Ok(bytes)
    }
}

impl<R: Read + Seek> Store for CompactStore<R> {
    fn get(&self, key: Key, cap: usize) -> Result<Vec<u8>> {
        self.check()?;
        let rev = self.binding.pin.revision;
        if key.scope() != rev.scope {
            return Err(Error::Missing);
        }
        match key {
            Key::Manifest(r) if r == rev => self.directory.manifest(cap),
            Key::Recipe(_, hash) => self.directory.recipe(hash, cap),
            Key::Block(_, hash) | Key::Dictionary(_, hash) => {
                let obj = self
                    .directory
                    .object(hash, matches!(key, Key::Dictionary(..)))?;
                self.fetch(obj.offset, obj.stored as usize, cap)
            }
            _ => Err(Error::Missing),
        }
    }

    fn create(&mut self, _: Key, _: &[u8]) -> Result<bool> {
        Err(Error::Denied)
    }
}
