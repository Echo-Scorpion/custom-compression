//! Single-writer local object directory for a trusted private filesystem.
use super::{Key, ManagedStore, Revision, Scope, Store};
use crate::{Digest, Error, Result, buffer};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

/// The host must provide exclusive, trusted control of the directory. Keep it
/// separate from shared folders, public file servers and user uploads.
pub struct FileStore {
    root: PathBuf,
    _lock: File,
}
fn hex(bytes: &Digest) -> String {
    use std::fmt::Write;
    let mut value = String::with_capacity(64);
    for b in bytes {
        write!(value, "{b:02x}").unwrap()
    }
    value
}

fn file_name(key: Key) -> String {
    match key {
        Key::Block(scope, digest) => format!("{:032x}.b.{}", scope.0, hex(&digest)),
        Key::Dictionary(scope, digest) => format!("{:032x}.d.{}", scope.0, hex(&digest)),
        Key::Recipe(scope, digest) => format!("{:032x}.v.{}", scope.0, hex(&digest)),
        Key::Manifest(r) => format!("{:032x}.r.{:032x}.{:016x}", r.scope.0, r.item, r.version),
    }
}

fn regular(path: &Path) -> Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() => Ok(Some(info.len())),
        Ok(_) => Err(Error::Invalid("non-regular object")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl FileStore {
    /// Open a directory and acquire an exclusive cooperative lock until drop.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        fs::create_dir_all(path.as_ref())?;
        Self::lock(path.as_ref(), true)
    }
    /// Require an existing directory and lock file. Nothing is created on open.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        Self::lock(path.as_ref(), false)
    }
    fn lock(path: &Path, create: bool) -> Result<Self> {
        let root = path.canonicalize()?;
        let name = root.join(".library.lock");
        regular(&name)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(create)
            .create(create)
            .truncate(false)
            .open(name)?;
        lock.try_lock().map_err(io::Error::from)?;
        Ok(Self { root, _lock: lock })
    }
    fn sync(&self) -> Result<()> {
        #[cfg(unix)]
        File::open(&self.root)?.sync_all()?;
        Ok(())
    }
}

impl Store for FileStore {
    fn get(&self, key: Key, cap: usize) -> Result<Vec<u8>> {
        let path = self.root.join(file_name(key));
        let n = regular(&path)?.ok_or(Error::Missing)?;
        if n > cap as u64 {
            return Err(Error::Limit("stored object"));
        }
        let mut file = File::open(path)?;
        let mut bytes = buffer(n as usize)?;
        file.read_exact(&mut bytes)?;
        if file.read(&mut [0])? != 0 {
            return Err(Error::Integrity);
        }
        Ok(bytes)
    }
    fn create(&mut self, key: Key, bytes: &[u8]) -> Result<bool> {
        let path = self.root.join(file_name(key));
        if let Some(n) = regular(&path)? {
            if n != bytes.len() as u64 || self.get(key, bytes.len())? != bytes {
                return Err(Error::Conflict);
            }
            return Ok(false);
        }
        let mut stage = NamedTempFile::new_in(&self.root)?;
        stage.write_all(bytes)?;
        stage.as_file().sync_all()?;
        stage.persist_noclobber(path).map_err(|e| e.error)?;
        self.sync()?;
        Ok(true)
    }
}

fn scoped_key(scope: Scope, name: &str) -> Option<Key> {
    let (_, body) = name.split_once('.')?;
    let (kind, value) = body.split_once('.')?;
    let key = match kind {
        "b" => Key::Block(scope, crate::wire::digest_from_hex(value)?),
        "d" => Key::Dictionary(scope, crate::wire::digest_from_hex(value)?),
        "v" => Key::Recipe(scope, crate::wire::digest_from_hex(value)?),
        "r" => {
            let (id, ver) = value.split_once('.')?;
            Key::Manifest(Revision {
                scope,
                item: u128::from_str_radix(id, 16).ok()?,
                version: u64::from_str_radix(ver, 16).ok()?,
            })
        }
        _ => return None,
    };
    (file_name(key) == name).then_some(key)
}

impl ManagedStore for FileStore {
    fn scan(&self, scope: Scope, visit: &mut dyn FnMut(Key, u64) -> Result<()>) -> Result<()> {
        let prefix = format!("{:032x}.", scope.0);
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .as_encoded_bytes()
                .get(..prefix.len())
                .is_none_or(|start| !start.eq_ignore_ascii_case(prefix.as_bytes()))
            {
                continue;
            }
            let key = name
                .to_str()
                .and_then(|s| scoped_key(scope, s))
                .ok_or(Error::Invalid("unknown scoped object"))?;
            let n = regular(&entry.path())?.ok_or(Error::Missing)?;
            visit(key, n)?;
        }
        Ok(())
    }
    fn remove_matching(&mut self, key: Key, expected: crate::Identity) -> Result<()> {
        let cap = usize::try_from(expected.len).map_err(|_| Error::Limit("object length"))?;
        expected.verify(&self.get(key, cap)?)?;
        fs::remove_file(self.root.join(file_name(key)))?;
        self.sync()
    }
}
