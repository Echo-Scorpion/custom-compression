use super::{
    CompactBinding, CompactLimits,
    recipes::{Recipe, Recipes},
};
use crate::library::manifest::Part;
use crate::{
    Digest, Engine, Error, Result, archive, digest, library::manifest::Manifest, wire::Input,
};
use std::io::{Read, Seek, SeekFrom};

const HEADER: usize = 16;

#[derive(Clone, Copy)]
pub(super) enum Role {
    Dictionary,
    Original,
    Literal(u32),
    Both(u32),
}

pub(super) struct Object {
    pub role: Role,
    pub hash: Digest,
    pub offset: u64,
    pub stored: u32,
    plain: u32,
}

impl Object {
    pub fn part(p: Part, ordinal: usize, role: Role) -> Self {
        Self {
            hash: p.hash,
            stored: p.stored,
            plain: p.len,
            offset: ordinal as u64,
            role,
        }
    }
    pub fn dictionary(&self) -> bool {
        matches!(self.role, Role::Dictionary)
    }
    fn key(&self) -> (bool, Digest) {
        (self.dictionary(), self.hash)
    }
}

pub(super) struct Directory {
    pub raw: Vec<u8>,
    pub objects: Vec<Object>,
    manifest_len: usize,
    recipes: Vec<Recipe>,
    pub file_bytes: u64,
    pub view_bytes: u64,
}

impl CompactLimits {
    fn file_cap(self, engine: &Engine) -> u64 {
        self.max_file_bytes.min(engine.limits().max_stored_bytes)
    }
    fn table_cap(self, engine: &Engine) -> usize {
        self.max_table_bytes.min(engine.limits().max_working_bytes)
    }
    pub(super) fn dir_cap(self, engine: &Engine) -> usize {
        self.max_directory_bytes
            .min(self.table_cap(engine))
            .min(u32::MAX as usize)
            .min(self.file_cap(engine).min(u32::MAX as u64) as usize)
    }
}

fn directory_size(header: &[u8], cap: usize) -> Result<usize> {
    let mut src = Input(header);
    src.expect(b"CCL1")?;
    let n = src.u32()? as usize;
    if n < HEADER || n > cap {
        return Err(Error::Limit("compact directory"));
    }
    Ok(n)
}

impl Directory {
    pub fn encode(manifest: &[u8], cap: usize) -> Result<Vec<u8>> {
        let n = HEADER
            .checked_add(manifest.len())
            .filter(|&n| n <= cap)
            .ok_or(Error::Limit("compact directory"))?;
        let mut raw = crate::buffer(n)?;
        raw[..4].copy_from_slice(b"CCL1");
        raw[4..8].copy_from_slice(&(n as u32).to_le_bytes());
        raw[8..12].copy_from_slice(&(manifest.len() as u32).to_le_bytes());
        raw[HEADER..].copy_from_slice(manifest);
        Ok(raw)
    }

    pub fn open(
        engine: &Engine,
        binding: CompactBinding,
        file: &mut (impl Read + Seek),
        limits: CompactLimits,
    ) -> Result<Self> {
        let size = file.seek(SeekFrom::End(0))?;
        if size > limits.file_cap(engine) {
            return Err(Error::Limit("compact file"));
        }
        if file.seek(SeekFrom::Start(0))? != 0 {
            return Err(Error::Integrity);
        }
        let mut header = [0u8; HEADER];
        archive::read_exact_checked(file, &mut header, || engine.checkpoint())?;
        let n = directory_size(&header, limits.dir_cap(engine))?;
        if n as u64 > size {
            return Err(Error::Integrity);
        }
        let mut raw = crate::buffer(n)?;
        raw[..HEADER].copy_from_slice(&header);
        archive::read_exact_checked(file, &mut raw[HEADER..], || engine.checkpoint())?;
        let mut directory = Self::parse(engine, binding, raw, limits)?;
        if size != directory.file_bytes {
            return Err(Error::Integrity);
        }
        directory.objects.sort_unstable_by_key(Object::key);
        Ok(directory)
    }

    pub fn parse(
        engine: &Engine,
        binding: CompactBinding,
        raw: Vec<u8>,
        limits: CompactLimits,
    ) -> Result<Self> {
        if digest(&raw) != binding.directory {
            return Err(Error::Integrity);
        }
        let mut src = Input(&raw[8..]);
        let manifest_len = src.u32()? as usize;
        let views = src.u32()? as usize;
        let remaining = limits
            .table_cap(engine)
            .checked_sub(raw.capacity())
            .ok_or(Error::Limit("compact tables"))?;
        let manifest = Manifest::parse(
            src.bytes(manifest_len)?,
            binding.pin,
            engine.limits(),
            remaining,
        )?;
        let count = manifest.dictionaries.len() + manifest.parts.len();
        let mut objects = Vec::new();
        super::reserve_table(
            &mut objects,
            count,
            remaining - manifest.table_capacity_bytes(),
        )?;
        for &(hash, stored) in &manifest.dictionaries {
            engine.checkpoint()?;
            objects.push(Object {
                hash,
                stored,
                offset: objects.len() as u64,
                plain: 0,
                role: Role::Dictionary,
            });
        }
        for part in &manifest.parts {
            engine.checkpoint()?;
            objects.push(Object::part(*part, objects.len(), Role::Original));
        }
        drop(manifest);
        let (recipes, view_bytes) = Recipes {
            prefix: &raw,
            start: HEADER + manifest_len,
            count: views,
            source: binding.pin,
        }
        .collect(engine, limits, &mut objects, remaining)?;
        // First occurrences define body order. Build the lookup from existing
        // declarations without accepting a second set of offsets from disk.
        objects.sort_unstable_by_key(|o| (o.key(), o.offset));
        for p in objects.windows(2) {
            if p[0].key() == p[1].key() && (p[0].stored, p[0].plain) != (p[1].stored, p[1].plain) {
                return Err(Error::Integrity);
            }
        }
        objects.dedup_by(|next, first| {
            if first.key() != next.key() {
                return false;
            }
            // A source-backed input can have different physical dependencies
            // for the same frame. Check both when retaining that frame once.
            if let (Role::Original, Role::Literal(i)) = (first.role, next.role) {
                first.role = Role::Both(i);
            }
            true
        });
        objects.sort_unstable_by_key(|o| o.offset);
        let mut file_bytes = raw.len() as u64;
        for o in &mut objects {
            o.offset = file_bytes;
            file_bytes = file_bytes
                .checked_add(u64::from(o.stored))
                .filter(|&n| n <= limits.file_cap(engine))
                .ok_or(Error::Limit("compact file"))?;
        }
        engine.checkpoint()?;
        Ok(Self {
            raw,
            manifest_len,
            recipes,
            objects,
            file_bytes,
            view_bytes,
        })
    }

    pub fn capacity(&self) -> usize {
        self.raw.capacity()
            + self.objects.capacity() * size_of::<Object>()
            + self.recipes.capacity() * size_of::<Recipe>()
    }

    pub fn object(&self, hash: Digest, dictionary: bool) -> Result<&Object> {
        let i = self
            .objects
            .binary_search_by_key(&(dictionary, hash), Object::key)
            .map_err(|_| Error::Missing)?;
        Ok(&self.objects[i])
    }

    pub fn manifest(&self, cap: usize) -> Result<Vec<u8>> {
        Self::copy(&self.raw[HEADER..HEADER + self.manifest_len], cap)
    }

    pub fn recipe(&self, hash: Digest, cap: usize) -> Result<Vec<u8>> {
        let i = self
            .recipes
            .binary_search_by_key(&hash, |v| v.hash)
            .map_err(|_| Error::Missing)?;
        let r = &self.recipes[i];
        let start = r.start as usize;
        Self::copy(&self.raw[start..start + r.len as usize], cap)
    }

    fn copy(data: &[u8], cap: usize) -> Result<Vec<u8>> {
        if data.len() > cap {
            return Err(Error::Limit("stored object"));
        }
        let mut out = crate::buffer(data.len())?;
        out.copy_from_slice(data);
        Ok(out)
    }
}
