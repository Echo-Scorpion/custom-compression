use super::{Command, Result, USAGE, hex, parse_hex, publish};
use crate::{
    Engine,
    library::{Access, Current, Job, JobEntry, JobGate, Scope},
};
use std::{
    ffi::OsString,
    fs::File,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

fn id(s: &str) -> Result<u128> {
    if s.is_empty() || s.len() > 32 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("expected a hexadecimal ID of 1 to 32 digits".into());
    }
    Ok(u128::from_str_radix(s, 16)?)
}

/// The operator is already authorized to recover the entire pack. There is no
/// connected permissions service here. Require independently supplied metadata.
pub(super) fn run(
    command: Command,
    mut args: impl Iterator<Item = OsString>,
    engine: Engine,
) -> Result<()> {
    let input = PathBuf::from(args.next().ok_or(USAGE)?);
    let extract = if command == Command::JobUnpack {
        let path = PathBuf::from(args.next().ok_or(USAGE)?);
        let n = args
            .next()
            .ok_or(USAGE)?
            .to_str()
            .ok_or(USAGE)?
            .parse::<usize>()?;
        Some((path, n))
    } else {
        None
    };
    let (mut scope, mut job, mut root, mut generation) = (None, None, None, None);
    while let Some(flag) = args.next() {
        let arg = args.next().ok_or(USAGE)?;
        let value = arg.to_str().ok_or(USAGE)?;
        match flag.to_str() {
            Some("--scope") if scope.is_none() => scope = Some(Scope(id(value)?)),
            Some("--job") if job.is_none() => job = Some(id(value)?),
            Some("--root") if root.is_none() => root = Some(parse_hex(value)?),
            Some("--generation") if generation.is_none() => {
                generation = Some(value.parse::<u64>()?)
            }
            _ => return Err(USAGE.into()),
        }
    }
    let (scope, job, root, generation) = (
        scope.ok_or(USAGE)?,
        job.ok_or(USAGE)?,
        root.ok_or(USAGE)?,
        generation.ok_or(USAGE)?,
    );
    let current = |j: Job| {
        if j.scope != scope || j.id != job {
            return None;
        }
        Some(Current {
            generation,
            now: SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs(),
        })
    };
    let allowed = |_, a| {
        matches!(
            a,
            Access::OfflineOriginal { .. } | Access::OfflineView { .. }
        )
    };
    let mut pack = engine.open_job(
        File::open(input)?,
        root,
        JobGate {
            current: &current,
            authorize: &allowed,
        },
    )?;
    let r = pack.receipt()?;
    if let Some((path, n)) = extract {
        let message = publish(
            &path,
            |stage| {
                let entry = pack.restore_to_staging(n, stage)?;
                Ok(describe(n, entry))
            },
            || {
                engine.checkpoint()?;
                let state = current(r.job).ok_or("job unavailable")?;
                if !r.job.is_current(state) {
                    return Err("job stale".into());
                }
                Ok(())
            },
        )?;
        println!("{message}");
    } else if command == Command::JobVerify {
        let verified = pack.verify()?;
        println!(
            "verified {} entries, {} bytes, root {}",
            verified.entries,
            verified.logical_bytes,
            hex(&verified.root)
        );
    } else {
        println!(
            "scope {:032x} job {:032x} generation {} issued {} expires {}",
            scope.0, job, generation, r.job.issued, r.job.expires
        );
        for i in 0..r.entries as usize {
            println!("{}", describe(i, pack.entry(i)?));
        }
        println!("catalog verified, run job-verify to check all payloads");
    }
    Ok(())
}

fn describe(index: usize, entry: JobEntry) -> String {
    let kind = match entry.view {
        None => "original".to_string(),
        Some(v) => format!(
            "view kind {} fidelity {:?} quality {} recipe {} request {} producer {}",
            v.spec.kind.0,
            v.spec.fidelity,
            v.spec.quality,
            hex(&v.recipe),
            hex(&v.spec.request),
            hex(&v.spec.producer)
        ),
    };
    format!(
        "entry {index} {kind} item {:032x} version {} bytes {} sha256 {}",
        entry.revision.item,
        entry.revision.version,
        entry.output.len,
        hex(&entry.output.digest)
    )
}
