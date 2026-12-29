use super::{SourceBinding, SourceLayout, SourceLimits, SourceStats, index};
use crate::{
    Digest, Error, Identity, Result, control,
    library::{
        Access, Key, Reader, Store, ViewPin,
        delivery::{Delivery, Reference},
        manifest::Manifest,
        read::Decoder,
        recipe::{self, Link},
    },
};
use sha2::{Digest as _, Sha256};
use std::{borrow::Cow, io::Write};

impl<S: Store> Reader<'_, S> {
    /// Verify a complete revision and stage its raw bytes and supplemental
    /// objects in fresh, private destinations. Requires Retain and Original
    /// throughout, plus the corresponding View grant for each selected
    /// recipe. No unselected recipes are copied. Discard all outputs on error.
    pub fn stage_source(
        &self,
        sink: impl Write,
        extra: &mut impl Store,
        views: &[ViewPin],
        limits: SourceLimits,
    ) -> Result<SourceLayout> {
        let grants = |r, action| {
            (self.authorize)(r, Access::Retain)
                && (self.authorize)(r, Access::Original)
                && (action == Access::Original || (self.authorize)(r, action))
        };
        let reader = self.library.reader(self.pin, &grants);
        reader.check(Access::Original)?;
        if self.pin.original.len > limits.max_decoded_bytes || views.len() > limits.max_views {
            return Err(Error::Limit("source staging"));
        }
        let mut view_bytes = 0u64;
        for &view in views {
            reader.check_view_access(view)?;
            view_bytes = view_bytes
                .checked_add(view.output.len)
                .filter(|&n| n <= limits.max_view_bytes)
                .ok_or(Error::Limit("source view output"))?;
        }
        let engine = &self.library.engine;
        let super::LoadedManifest {
            raw,
            parsed: manifest,
            span_budget,
        } = limits.load(engine, self.pin, &self.library.store, || {
            reader.check(Access::Original)
        })?;
        let mut stage = Stage {
            reader: &reader,
            extra,
            stats: SourceStats {
                view_bytes,
                ..SourceStats::default()
            },
            limits,
        };
        let index = stage.original(&manifest, sink)?;
        let binding = SourceBinding {
            pin: self.pin,
            index: Identity::of(&index),
        };
        // Check that the resulting table will fit under the same limits on open.
        index::table(engine, &manifest, binding, &index, span_budget)?;
        for &view in views {
            stage.view(&manifest, view)?;
        }
        drop(manifest);
        for &view in views {
            reader.check_view_access(view)?;
        }
        stage.save(Access::Original, Key::Manifest(self.pin.revision), &raw)?;
        for &view in views {
            reader.check_view_access(view)?;
        }
        Ok(SourceLayout {
            binding,
            index,
            stats: stage.stats,
        })
    }
}

struct Stage<'a, 'r, S, D> {
    reader: &'a Reader<'r, S>,
    extra: &'a mut D,
    stats: SourceStats,
    limits: SourceLimits,
}

impl<S: Store, D: Store> Stage<'_, '_, S, D> {
    fn save(&mut self, action: Access, key: Key, bytes: &[u8]) -> Result<()> {
        self.stats.offered_bytes = self
            .stats
            .offered_bytes
            .checked_add(bytes.len() as u64)
            .filter(|&n| n <= self.limits.max_supplement_bytes)
            .ok_or(Error::Limit("source supplement"))?;
        self.reader.check(action)?;
        if self.extra.create(key, bytes)? {
            self.stats.added_bytes += bytes.len() as u64;
        }
        self.reader.check(action)
    }

    fn copy(&mut self, action: Access, key: Key, size: u32, hash: Digest) -> Result<()> {
        self.reader.check(action)?;
        let store = &self.reader.library.store;
        let bytes = match key {
            Key::Block(scope, id) => store.get_literal(scope, id, size as usize)?,
            _ => store.get(key, size as usize)?,
        };
        Identity {
            len: u64::from(size),
            digest: hash,
        }
        .verify(&bytes)?;
        self.save(action, key, &bytes)
    }

    fn view(&mut self, manifest: &Manifest, view: ViewPin) -> Result<()> {
        let reader = self.reader;
        reader.check_view_access(view)?;
        let scope = reader.pin.revision.scope;
        let action = Access::View(view.recipe);
        let key = Key::Recipe(scope, view.recipe);
        let bounds = reader.library.engine.limits();
        let raw = reader.library.store.get(key, bounds.metadata_cap())?;
        let links = recipe::parse(&raw, view, bounds)?;
        reader.check(action)?;
        let remaining = self.limits.max_decoded_bytes - self.stats.decoded_bytes;
        let mut read = Delivery::new(reader, action, Cow::Borrowed(manifest)).within(remaining);
        read.verify_links(&links, view.output, |_, _| Ok(()))?;
        self.stats.decoded_bytes += read.stats.decoded_bytes;
        drop(read);
        for link in links {
            if let Link::Literal(p) = link {
                // Keep literal dependencies explicit even if the original has
                // an identical block. Offline view recovery needs no source lookup.
                self.copy(action, Key::Block(scope, p.hash), p.stored, p.hash)?;
            }
        }
        self.save(action, key, &raw)
    }

    fn original(&mut self, manifest: &Manifest, mut sink: impl Write) -> Result<Vec<u8>> {
        let reader = self.reader;
        let engine = &reader.library.engine;
        let pin = reader.pin;
        let action = Access::Original;
        let mut index = index::Builder::new(
            pin.manifest,
            manifest.parts.len(),
            self.limits.index_cap(engine),
        )?;
        for &(id, len) in &manifest.dictionaries {
            // A preconfigured decoder must not hide a missing stored dependency.
            self.copy(action, Key::Dictionary(pin.revision.scope, id), len, id)?;
        }
        let mut decoder = Decoder::new(engine);
        let mut hash = Sha256::new();
        for (i, &part) in manifest.parts.iter().enumerate() {
            let frame = reader.frame(manifest, &mut decoder, Reference::source(part), action)?;
            let plain = decoder.decode_cow(&frame)?;
            reader.check(action)?;
            if matches!(plain, Cow::Borrowed(_)) {
                index.add(i as u32, &frame)?;
                self.stats.mapped_chunks += 1;
            } else {
                self.save(action, Key::Block(pin.revision.scope, part.hash), &frame)?;
            }
            hash.update(&plain);
            control::write_all(&mut sink, &plain, || reader.check(action))?;
            self.stats.source_bytes += plain.len() as u64;
        }
        if self.stats.source_bytes != pin.original.len
            || Digest::from(hash.finalize()) != pin.original.digest
        {
            return Err(Error::Integrity);
        }
        self.stats.decoded_bytes = self.stats.source_bytes;
        reader.check(action)?;
        sink.flush()?;
        reader.check(action)?;
        Ok(index.finish())
    }
}
