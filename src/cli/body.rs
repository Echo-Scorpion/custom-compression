//! Complete bounded bodies with explicit, externally agreed coding.
use super::{Command, Result, USAGE, bounded, hex, parse_hex, publish};
use crate::{
    Engine, Identity,
    standard::{self, Coding},
};
use std::{ffi::OsString, path::PathBuf};

pub(super) fn run(
    command: Command,
    mut args: impl Iterator<Item = OsString>,
    engine: Engine,
) -> Result<()> {
    let encode = command == Command::BodyEncode;
    let input = PathBuf::from(args.next().ok_or(USAGE)?);
    let output = PathBuf::from(args.next().ok_or(USAGE)?);
    let (mut coding, mut level, mut digest, mut length) = (None, None, None, None);
    while let Some(flag) = args.next() {
        let value = args.next().ok_or(USAGE)?;
        let value = value.to_str().ok_or(USAGE)?;
        match flag.to_str() {
            Some("--coding") if coding.is_none() => {
                coding = Some(match value {
                    "identity" => Coding::Identity,
                    "gzip" => Coding::Gzip,
                    "zstd" => Coding::Zstd,
                    _ => return Err(USAGE.into()),
                })
            }
            Some("--level") if encode && level.is_none() => level = Some(value.parse()?),
            Some("--expect") if !encode && digest.is_none() => digest = Some(parse_hex(value)?),
            Some("--length") if !encode && length.is_none() => length = Some(value.parse()?),
            _ => return Err(USAGE.into()),
        }
    }
    let coding = coding.ok_or(USAGE)?;
    let limits = engine.limits();
    let cap = if encode {
        standard::original_cap(limits)
    } else {
        standard::encoded_cap(limits)
    };
    let bytes = bounded(&engine, &input, cap)?;
    let (payload, id) = if encode {
        let result = engine.encode_body(&bytes, coding, level.ok_or(USAGE)?)?;
        (result.bytes, result.original)
    } else {
        let expected = Identity {
            len: length.ok_or(USAGE)?,
            digest: digest.ok_or(USAGE)?,
        };
        (engine.decode_body(&bytes, coding, expected)?, expected)
    };
    let receipt = publish(
        &output,
        |out| {
            crate::control::write_all(out, &payload, || engine.checkpoint())?;
            Ok(format!(
                "original-sha256 {}\noriginal-length {}\nwritten {}",
                hex(&id.digest),
                id.len,
                payload.len()
            ))
        },
        || Ok(engine.checkpoint()?),
    )?;
    println!("{receipt}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maximum_limits_never_treat_a_nonempty_file_as_empty() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("one");
        let output = dir.path().join("restored");
        std::fs::write(&input, [1])?;
        let engine = Engine::new(crate::Limits {
            max_encoded_block: usize::MAX,
            max_stored_bytes: u64::MAX,
            ..Default::default()
        });
        let args = [
            input.into_os_string(),
            output.clone().into_os_string(),
            "--coding".into(),
            "identity".into(),
            "--length".into(),
            "0".into(),
            "--expect".into(),
            hex(&crate::digest(&[])).into(),
        ];
        assert!(run(Command::BodyDecode, args.into_iter(), engine).is_err());
        assert!(!output.exists());
        Ok(())
    }
}
