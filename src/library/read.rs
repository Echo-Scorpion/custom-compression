use super::{Access, Authorize, Key, Library, Pin, Store, delivery::Reference, manifest::Manifest};
use crate::{Error, RangeRead, Result, digest};
use std::{borrow::Cow, ops::Range};

pub(super) struct Decoder<'a> {
    engine: Cow<'a, crate::Engine>,
    pub fetched: u64,
}
impl<'a> Decoder<'a> {
    pub(super) fn decode_cow<'f>(&self, frame: &'f [u8]) -> Result<Cow<'f, [u8]>> {
        self.engine.decode_cow(frame)
    }
    pub fn new(engine: &'a crate::Engine) -> Self {
        Self {
            engine: Cow::Borrowed(engine),
            fetched: 0,
        }
    }
}

pub struct Reader<'a, S> {
    pub(super) library: &'a Library<S>,
    pub(super) pin: Pin,
    pub(super) authorize: &'a Authorize<'a>,
}

#[derive(Debug)]
pub struct VerifiedOriginal {
    pub(super) pin: Pin,
    pub(super) bytes: Vec<u8>,
}
impl VerifiedOriginal {
    pub fn pin(&self) -> Pin {
        self.pin
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}
impl AsRef<[u8]> for VerifiedOriginal {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl<S: Store> Reader<'_, S> {
    pub(super) fn check(&self, action: Access) -> Result<()> {
        self.library
            .check(self.pin.revision, action, self.authorize)
    }
    pub(super) fn open(&self, action: Access) -> Result<Manifest> {
        self.open_with_table_limit(action, usize::MAX)
    }
    pub(super) fn open_with_table_limit(
        &self,
        action: Access,
        max_table_bytes: usize,
    ) -> Result<Manifest> {
        self.check(action)?;
        let manifest = self.library.manifest(self.pin, max_table_bytes)?;
        self.check(action)?;
        Ok(manifest)
    }
    pub(super) fn frame(
        &self,
        manifest: &Manifest,
        decoder: &mut Decoder<'_>,
        part: Reference,
        action: Access,
    ) -> Result<Vec<u8>> {
        self.check(action)?;
        let scope = self.pin.revision.scope;
        let store = &self.library.store;
        let cap = part.stored as usize;
        let frame = if part.literal {
            store.get_literal(scope, part.hash, cap)?
        } else {
            store.get(Key::Block(scope, part.hash), cap)?
        };
        if frame.len() != part.stored as usize || digest(&frame) != part.hash {
            return Err(Error::Integrity);
        }
        let info = decoder.engine.inspect(&frame)?;
        if info.original.len != u64::from(part.len) {
            return Err(Error::Integrity);
        }
        if let Some(id) = info.dictionary {
            if part.literal {
                return Err(Error::Invalid("dictionary-backed literal"));
            }
            let size = manifest.dictionary_size(&id)?;
            if info.dictionary_bytes.is_none() {
                self.check(action)?;
                let key = Key::Dictionary(self.pin.revision.scope, id);
                let bytes = self.library.store.get(key, size)?;
                if bytes.len() != size || decoder.engine.to_mut().add_dictionary(&bytes)? != id {
                    return Err(Error::Integrity);
                }
                decoder.fetched += size as u64;
            } else if info.dictionary_bytes != Some(size) {
                return Err(Error::Integrity);
            }
        }
        Ok(frame)
    }
    pub(super) fn part(
        &self,
        manifest: &Manifest,
        decoder: &mut Decoder<'_>,
        part: Reference,
        action: Access,
    ) -> Result<Vec<u8>> {
        let frame = self.frame(manifest, decoder, part, action)?;
        let bytes = decoder.engine.decode(&frame)?;
        self.check(action)?;
        Ok(bytes)
    }
    pub fn read_range(&self, range: Range<u64>) -> Result<RangeRead> {
        let r = self.read_range_in(range, &mut super::Session::default())?;
        Ok(RangeRead {
            bytes: r.bytes,
            chunks: r.stats.chunks as usize,
            stored_bytes: r.stats.stored_bytes,
            dependency_bytes: r.stats.dependency_bytes,
        })
    }
    /// Stage into a private sink. Discard all bytes if permission is withdrawn or any step fails.
    pub fn restore_to_staging(&self, stage: impl std::io::Write) -> Result<crate::Identity> {
        Ok(self
            .complete_to_staging(&mut super::Session::default(), stage)?
            .original)
    }
    /// Materialize a complete original within the in-memory output cap.
    pub fn restore(&self) -> Result<VerifiedOriginal> {
        Ok(self.complete(&mut super::Session::default())?.original)
    }
}
