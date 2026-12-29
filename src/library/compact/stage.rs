use super::index::{Object, Role};
use super::{CompactBinding, CompactLayout, CompactLimits, CompactStore, Directory};
use crate::{
    Error, Identity, Result, control, digest,
    library::{Access, Key, Library, Reader, Session, Store, ViewPin},
};
use std::io::{Read, Seek, SeekFrom, Write};

struct InputBudget(u64);
impl InputBudget {
    fn read(&mut self, cap: usize, get: impl FnOnce(usize) -> Result<Vec<u8>>) -> Result<Vec<u8>> {
        let bytes = get(self.0.min(cap as u64) as usize)?;
        self.0 = self
            .0
            .checked_sub(bytes.len() as u64)
            .ok_or(Error::Limit("compact input"))?;
        Ok(bytes)
    }
}

impl<S: Store> Reader<'_, S> {
    /// Stage in an empty private file with read and write access. Check the
    /// stored output again through a freshly opened reader. Discard on error.
    pub fn stage_compact(
        &self,
        file: &mut (impl Read + Write + Seek),
        views: &[ViewPin],
        limits: CompactLimits,
    ) -> Result<CompactLayout> {
        let grants = |r, action| {
            (self.authorize)(r, Access::Retain)
                && (self.authorize)(r, Access::Original)
                && (action == Access::Original || (self.authorize)(r, action))
        };
        let pin = self.pin;
        let reader = self.library.reader(pin, &grants);
        let check = || reader.check(Access::Original);
        check()?;
        if views.len() > limits.max_views || views.len() > u32::MAX as usize {
            return Err(Error::Limit("compact views"));
        }
        let check_all = || {
            check()?;
            for &view in views {
                reader.check_view_access(view)?;
            }
            Ok::<(), Error>(())
        };
        check_all()?;
        if file.seek(SeekFrom::End(0))? != 0 {
            return Err(Error::Conflict);
        }
        let engine = &self.library.engine;
        let mut input = InputBudget(limits.max_input_bytes);
        let cap = limits.dir_cap(engine);
        let manifest = input.read(cap.min(engine.limits().metadata_cap()), |n| {
            self.library.store.get(Key::Manifest(pin.revision), n)
        })?;
        check()?;
        let mut raw = Directory::encode(&manifest, cap)?;
        drop(manifest);
        Directory::collect_views(&mut raw, &reader, views, cap, &mut input)?;
        let binding = CompactBinding {
            pin,
            directory: digest(&raw),
        };
        let directory = Directory::parse(engine, binding, raw, limits)?;
        let directory_bytes = directory.raw.len();
        let file_bytes = directory.file_bytes;
        let objects = directory.objects.len();
        let view_bytes = directory.view_bytes;
        control::write_all(file, &directory.raw, check_all)?;
        for o in &directory.objects {
            o.copy(&reader, views, file, &mut input)?;
        }
        drop(directory);
        file.flush()?;
        check()?;
        let compact = CompactStore::open(engine, binding, &mut *file, limits)?;
        // Preloaded dictionaries in the producer must not hide missing or
        // damaged dictionaries in the independently recoverable file.
        for o in compact.directory.objects.iter().filter(|o| o.dictionary()) {
            check()?;
            let data = compact.get(
                Key::Dictionary(pin.revision.scope, o.hash),
                o.stored as usize,
            )?;
            Identity {
                len: o.stored.into(),
                digest: o.hash,
            }
            .verify(&data)?;
        }
        let verified = Library::new(engine.clone(), compact);
        let audit = verified.reader(pin, &grants);
        let mut decoded_bytes = 0;
        for selection in std::iter::once(None).chain(views.iter().copied().map(Some)) {
            let (stats, _) = audit.visit(
                selection,
                &mut Session::default(),
                limits.max_decoded_bytes - decoded_bytes,
                |_, _, _| Ok(()),
            )?;
            decoded_bytes += stats.decoded_bytes;
        }
        check_all()?;
        Ok(CompactLayout {
            binding,
            directory_bytes,
            file_bytes,
            objects,
            view_bytes,
            decoded_bytes,
            input_bytes: limits.max_input_bytes - input.0,
        })
    }
}

impl Directory {
    fn collect_views<S: Store>(
        raw: &mut Vec<u8>,
        reader: &Reader<'_, S>,
        views: &[ViewPin],
        cap: usize,
        input: &mut InputBudget,
    ) -> Result<()> {
        let bounds = reader.library.engine.limits();
        for &view in views {
            reader.check_view_access(view)?;
            let available = cap
                .checked_sub(raw.len())
                .and_then(|n| n.checked_sub(4))
                .ok_or(Error::Limit("compact directory"))?;
            let recipe = input.read(available.min(bounds.metadata_cap()), |cap| {
                reader
                    .library
                    .store
                    .get(Key::Recipe(reader.pin.revision.scope, view.recipe), cap)
            })?;
            if recipe.len() > available {
                return Err(Error::Integrity);
            }
            crate::library::recipe::Record::pinned(&recipe, view, bounds)?;
            reader.check_view_access(view)?;
            raw.try_reserve_exact(4 + recipe.len())
                .map_err(|_| Error::Allocation)?;
            if raw.capacity() > cap {
                return Err(Error::Limit("compact directory"));
            }
            raw.extend_from_slice(&(recipe.len() as u32).to_le_bytes());
            raw.extend_from_slice(&recipe);
        }
        let len = raw.len() as u32;
        raw[4..8].copy_from_slice(&len.to_le_bytes());
        raw[12..16].copy_from_slice(&(views.len() as u32).to_le_bytes());
        Ok(())
    }
}

impl Object {
    fn copy<S: Store>(
        &self,
        reader: &Reader<'_, S>,
        views: &[ViewPin],
        file: &mut impl Write,
        input: &mut InputBudget,
    ) -> Result<()> {
        let scope = reader.pin.revision.scope;
        let store = &reader.library.store;
        let expected = Identity {
            len: self.stored.into(),
            digest: self.hash,
        };
        let cap = self.stored as usize;
        let block = Key::Block(scope, self.hash);
        let action = match self.role {
            Role::Dictionary | Role::Original => Access::Original,
            Role::Literal(i) | Role::Both(i) => Access::View(views[i as usize].recipe),
        };
        let check = || reader.check(action);
        check()?;
        let data = match self.role {
            Role::Dictionary => {
                input.read(cap, |n| store.get(Key::Dictionary(scope, self.hash), n))?
            }
            Role::Original => input.read(cap, |n| store.get(block, n))?,
            Role::Literal(_) | Role::Both(_) => {
                if matches!(self.role, Role::Both(_)) {
                    expected.verify(&input.read(cap, |n| store.get(block, n))?)?;
                    check()?;
                }
                input.read(cap, |n| store.get_literal(scope, self.hash, n))?
            }
        };
        expected.verify(&data)?;
        control::write_all(file, &data, check)
    }
}
