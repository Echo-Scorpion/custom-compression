//! Read only existing objects using a separately trusted, host-supplied pin.
use super::{Command, Result, USAGE, bounded, hex, parse_hex, publish};
use crate::{
    Engine, Identity,
    library::{
        Access, CompactBinding, CompactLimits, CompactStore, FileStore, Library, Selection,
        Session, SourceBinding, SourceLimits, SourceStore, Store,
    },
};
use std::{
    ffi::OsString,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

pub(super) fn run(
    command: Command,
    mut args: impl Iterator<Item = OsString>,
    engine: Engine,
) -> Result<()> {
    let root = PathBuf::from(args.next().ok_or(USAGE)?);
    let pin = PathBuf::from(args.next().ok_or(USAGE)?);
    let output = if command == Command::Restore {
        Some(PathBuf::from(args.next().ok_or(USAGE)?))
    } else {
        None
    };
    if args.next().ok_or(USAGE)? != "--pin-sha256" {
        return Err(USAGE.into());
    }
    let expected = parse_hex(args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?)?;
    let selected = Selection::from_bytes(&bounded(&engine, &pin, 260)?, expected)?;
    let Some(flag) = args.next() else {
        return recover(
            engine,
            &root,
            selected,
            output,
            FileStore::open_existing(&root)?,
        );
    };
    if flag == "--compact-sha256" {
        let directory = parse_hex(args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?)?;
        if args.next().is_some() {
            return Err(USAGE.into());
        }
        if !root.symlink_metadata()?.is_file() {
            return Err("expected regular compact file".into());
        }
        let binding = CompactBinding {
            pin: selected.source(),
            directory,
        };
        let store = CompactStore::open(
            &engine,
            binding,
            File::open(&root)?,
            CompactLimits::default(),
        )?;
        store.verify_storage()?;
        return recover(engine, &root, selected, output, store);
    }
    if flag != "--source" {
        return Err(USAGE.into());
    }
    let raw = PathBuf::from(args.next().ok_or(USAGE)?);
    if args.next().ok_or(USAGE)? != "--index" {
        return Err(USAGE.into());
    }
    let index = PathBuf::from(args.next().ok_or(USAGE)?);
    if args.next().ok_or(USAGE)? != "--index-sha256" {
        return Err(USAGE.into());
    }
    let digest = parse_hex(args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?)?;
    if args.next().is_some() {
        return Err(USAGE.into());
    }
    if !raw.symlink_metadata()?.is_file() || !index.symlink_metadata()?.is_file() {
        return Err("expected regular source and index files".into());
    }
    let limits = SourceLimits::default();
    let bytes = bounded(&engine, &index, limits.index_cap(&engine))?;
    let binding = SourceBinding {
        pin: selected.source(),
        index: Identity {
            len: bytes.len() as u64,
            digest,
        },
    };
    let store = SourceStore::open(
        &engine,
        binding,
        &bytes,
        File::open(raw)?,
        FileStore::open_existing(&root)?,
        limits,
    )?;
    store.verify_source()?;
    recover(engine, &root, selected, output, store)
}

fn recover(
    engine: Engine,
    root: &Path,
    selected: Selection,
    output: Option<PathBuf>,
    store: impl Store,
) -> Result<()> {
    let source = selected.source();
    let (kind, action) = match selected {
        Selection::Original(_) => ("original", Access::Original),
        Selection::View(pin) => ("view", Access::View(pin.recipe)),
    };
    let library = Library::new(engine.clone(), store);
    let allowed = |revision, request| revision == source.revision && request == action;
    let reader = library.reader(source, &allowed);
    let stage = |out: &mut dyn Write| -> Result<String> {
        match selected {
            Selection::Original(_) => {
                reader.restore_to_staging(out)?;
            }
            Selection::View(pin) => {
                reader.view_to_staging(pin, &mut Session::default(), out)?;
            }
        }
        let id = selected.output();
        Ok(format!(
            "verified {kind} version {} bytes {} sha256 {}",
            source.revision.version,
            id.len,
            hex(&id.digest)
        ))
    };
    let result = if let Some(output) = output {
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        if parent.canonicalize()?.starts_with(root.canonicalize()?) {
            return Err("output must be outside the object store".into());
        }
        publish(&output, |out| stage(out), || Ok(engine.checkpoint()?))?
    } else {
        stage(&mut std::io::sink())?
    };
    println!("{result}");
    Ok(())
}
