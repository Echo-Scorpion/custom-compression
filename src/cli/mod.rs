use crate::{CodecId, Digest, Engine, Options, StreamOptions, digest};
use std::{
    env,
    ffi::OsString,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    process::ExitCode,
};
use tempfile::NamedTempFile;
mod backup;
mod body;
mod jobs;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const USAGE: &str =
    "ccpack encode INPUT OUTPUT [--codec auto|raw|zstd|lz4] [--level N] [--dictionary FILE]
ccpack decode INPUT OUTPUT --expect SHA256 [--dictionary FILE]
ccpack body-encode INPUT OUTPUT --coding identity|gzip|zstd --level N
ccpack body-decode INPUT OUTPUT --coding identity|gzip|zstd --length N --expect SHA256
ccpack pack INPUT OUTPUT [--block-size BYTES] [encoding options]
ccpack unpack INPUT OUTPUT --expect SHA256 [--dictionary FILE]
ccpack verify INPUT [--expect SHA256] [--dictionary FILE]
ccpack range INPUT OUTPUT START END --root INDEX_ROOT [--dictionary FILE]
ccpack audit STORE PIN_FILE --pin-sha256 PIN_DIGEST [placement options]
ccpack restore STORE PIN_FILE OUTPUT --pin-sha256 PIN_DIGEST [placement options]
For a compact file in place of STORE, use --compact-sha256 DIRECTORY_DIGEST.
Shared source options: --source ORIGINAL --index FILE --index-sha256 INDEX_DIGEST
ccpack job-list INPUT --root INDEX_ROOT --scope HEX --job HEX --generation N
ccpack job-verify INPUT --root INDEX_ROOT --scope HEX --job HEX --generation N
ccpack job-unpack INPUT OUTPUT ENTRY --root INDEX_ROOT --scope HEX --job HEX --generation N
For archive reads, repeat --dictionary FILE for each dependency.
Ranges use half-open byte offsets. Entry numbers start at zero.
Supply job details and generation from a current trusted source.
Existing outputs are never overwritten. Use a trusted destination directory.";

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(s, "{b:02x}").unwrap();
    }
    s
}

fn bounded(engine: &Engine, path: &Path, max: usize) -> Result<Vec<u8>> {
    engine.checkpoint()?;
    bounded_from(engine, File::open(path)?, max)
}

fn bounded_from(engine: &Engine, mut src: impl Read, max: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut scratch = [0; 16384];
    loop {
        // Probe one extra byte at the ceiling, without overflowing the size type.
        let room = max - bytes.len();
        let count = scratch.len().min(room.saturating_add(1));
        let n = crate::archive::fill(engine, &mut src, &mut scratch[..count])?;
        engine.checkpoint()?;
        if n > room {
            return Err("input exceeds configured size".into());
        }
        bytes.try_reserve(n)?;
        bytes.extend_from_slice(&scratch[..n]);
        if n < count {
            return Ok(bytes);
        }
    }
}

fn publish(
    output: &Path,
    action: impl FnOnce(&mut File) -> Result<String>,
    before_publish: impl FnOnce() -> Result<()>,
) -> Result<String> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged = NamedTempFile::new_in(parent)?;
    let receipt = action(staged.as_file_mut())?;
    staged.as_file().sync_all()?;
    before_publish()?;
    staged.persist_noclobber(output)?;
    Ok(receipt)
}

fn parse_hex(value: &str) -> Result<Digest> {
    crate::wire::digest_from_hex(value).ok_or_else(|| "expected 64 hexadecimal digits".into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Encode,
    Decode,
    BodyEncode,
    BodyDecode,
    Pack,
    Unpack,
    Verify,
    Range,
    Audit,
    Restore,
    JobList,
    JobVerify,
    JobUnpack,
}
fn run(mut engine: Engine) -> Result<()> {
    let mut args = env::args_os().skip(1);
    let mode = args.next().ok_or(USAGE)?;
    if mode == "--help" || mode == "-h" {
        println!("{USAGE}");
        return Ok(());
    }
    let mode = match mode.to_str() {
        Some("encode") => Command::Encode,
        Some("body-encode") => Command::BodyEncode,
        Some("body-decode") => Command::BodyDecode,
        Some("pack") => Command::Pack,
        Some("decode") => Command::Decode,
        Some("unpack") => Command::Unpack,
        Some("verify") => Command::Verify,
        Some("range") => Command::Range,
        Some("restore") => Command::Restore,
        Some("audit") => Command::Audit,
        Some("job-verify") => Command::JobVerify,
        Some("job-list") => Command::JobList,
        Some("job-unpack") => Command::JobUnpack,
        _ => return Err(USAGE.into()),
    };
    match mode {
        Command::BodyEncode | Command::BodyDecode => return body::run(mode, args, engine),
        Command::Restore | Command::Audit => return backup::run(mode, args, engine),
        Command::JobList | Command::JobUnpack | Command::JobVerify => {
            return jobs::run(mode, args, engine);
        }
        _ => {}
    }
    let encoding = matches!(mode, Command::Encode | Command::Pack);
    let input = PathBuf::from(args.next().ok_or(USAGE)?);
    let output = if mode == Command::Verify {
        None
    } else {
        Some(PathBuf::from(args.next().ok_or(USAGE)?))
    };
    let mut root = None;
    let mut block_size = StreamOptions::default().block_size;
    let range = if mode == Command::Range {
        let mut next_offset =
            || -> Result<u64> { Ok(args.next().ok_or(USAGE)?.to_str().ok_or(USAGE)?.parse()?) };
        Some(next_offset()?..next_offset()?)
    } else {
        None
    };
    let mut options = Options::default();
    let mut expected = None;
    let mut flags = std::collections::BTreeSet::<OsString>::new();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or(USAGE)?;
        let reusable = flag == "--dictionary"
            && matches!(mode, Command::Unpack | Command::Verify | Command::Range);
        if !reusable && !flags.insert(flag.clone()) {
            return Err("duplicate option".into());
        }
        match flag.to_str() {
            Some("--expect") if !encoding && mode != Command::Range => {
                expected = Some(parse_hex(value.to_str().ok_or(USAGE)?)?)
            }
            Some("--root") if mode == Command::Range => {
                root = Some(parse_hex(value.to_str().ok_or(USAGE)?)?)
            }
            Some("--block-size") if mode == Command::Pack => {
                block_size = value.to_str().ok_or(USAGE)?.parse()?
            }
            Some("--codec") if encoding => {
                options.method = match value.to_str() {
                    Some("auto") => Options::default().method,
                    Some("raw") => Options::require(CodecId::STORE).method,
                    Some("zstd") => Options::require(CodecId::ZSTD).method,
                    Some("lz4") => Options::require(CodecId::LZ4).method,
                    _ => return Err(USAGE.into()),
                }
            }
            Some("--level") if encoding => options.level = value.to_str().ok_or(USAGE)?.parse()?,
            Some("--dictionary") => {
                let data = bounded(&engine, Path::new(&value), engine.limits().max_dictionary)?;
                options.dictionary = Some(engine.add_dictionary(&data)?);
            }
            _ => return Err(USAGE.into()),
        }
    }
    if matches!(mode, Command::Decode | Command::Unpack) && expected.is_none() {
        return Err("a trusted --expect SHA256 is required for recovery".into());
    }
    let verify = |d: Digest| -> Result<String> {
        if expected.is_some_and(|value| d != value) {
            return Err("original identity mismatch".into());
        }
        Ok(hex(&d))
    };
    let summary = |report: crate::ArchiveReceipt| -> Result<String> {
        Ok(format!(
            "original-sha256 {}\nindex-root {}\noriginal-bytes {}\narchive-bytes {}\nblocks {}",
            verify(report.original.digest)?,
            hex(&report.root),
            report.original.len,
            report.stored_len,
            report.blocks
        ))
    };
    if mode == Command::Verify {
        let report = engine.unpack_to_staging(File::open(input)?, std::io::sink(), None)?;
        let evidence = if expected.is_none() {
            "internal consistency only"
        } else {
            "trusted digest matched"
        };
        println!("{}\nverification {}", summary(report)?, evidence);
        return Ok(());
    }
    let receipt = publish(
        &output.ok_or(USAGE)?,
        |dest| {
            if mode == Command::Pack {
                return summary(engine.pack(
                    File::open(input)?,
                    dest,
                    StreamOptions {
                        block_size,
                        encoding: options,
                    },
                )?);
            }
            if mode == Command::Unpack {
                return summary(engine.unpack_to_staging(File::open(input)?, dest, None)?);
            }
            if let Some(range) = range {
                let mut reader = engine.open_archive(File::open(input)?, root.ok_or(USAGE)?)?;
                let part = reader.read_range(range)?;
                crate::control::write_all(dest, &part.bytes, || engine.checkpoint())?;
                return Ok(format!(
                    "range-bytes {}\nblocks {}\nblock-storage-bytes {}",
                    part.bytes.len(),
                    part.chunks,
                    part.stored_bytes
                ));
            }
            let data = bounded(
                &engine,
                &input,
                if encoding {
                    engine.limits().max_block
                } else {
                    engine.limits().max_encoded_block
                },
            )?;
            let (body, sha) = if encoding {
                (engine.encode(&data, options)?, hex(&digest(&data)))
            } else {
                let plain = engine.decode(&data)?;
                let sha = verify(digest(&plain))?;
                (plain, sha)
            };
            crate::control::write_all(dest, &body, || engine.checkpoint())?;
            Ok(format!("original-sha256 {sha}\nwritten {}", body.len()))
        },
        || Ok(engine.checkpoint()?),
    )?;
    println!("{receipt}");
    Ok(())
}

/// Run the optional command-line adapter using the process arguments. Register only trusted methods.
pub fn execute(engine: Engine) -> ExitCode {
    match run(engine) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ccpack: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_stops_a_bounded_read_before_retrying() {
        struct Cancel(crate::Control, bool, bool);
        impl Read for Cancel {
            fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
                assert!(!self.1, "retried");
                self.1 = true;
                self.0.cancel();
                if self.2 {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                bytes[0] = 7;
                Ok(1)
            }
        }
        for interrupted in [true, false] {
            let control = crate::Control::default();
            let engine = Engine::default().with_control(control.clone());
            let e = bounded_from(&engine, Cancel(control, false, interrupted), 12).unwrap_err();
            assert!(matches!(
                e.downcast_ref::<crate::Error>(),
                Some(crate::Error::Cancelled)
            ));
        }
    }
    #[test]
    fn read_ceiling_is_inclusive_at_the_word_limit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("one");
        std::fs::write(&path, [7])?;
        assert!(bounded(&Engine::default(), &path, 0).is_err());
        for bound in [1, usize::MAX - 1, usize::MAX] {
            assert_eq!(
                bounded(&Engine::default(), &path, bound)?,
                [7],
                "limit {bound}"
            );
        }
        Ok(())
    }
}
