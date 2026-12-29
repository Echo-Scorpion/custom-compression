//! A complete site method for long runs in a byte-valued status mask.
//! Use a separately agreed ID. Keep an old, independently written example.
use custom_compression::{Codec, CodecId, Engine, Error, Identity, Options, Result};

const RUNS_V1: CodecId = CodecId(0x9001);
const FIXTURE: &[u8] = include_bytes!("../vectors/site-runs.ccb");

/// Each pair is a positive count followed by one byte value. Split a long
/// run at 255. No dictionary, per-call allocation or retained state.
struct RunPairs;

impl Codec for RunPairs {
    fn encoded_bound(&self, len: usize) -> usize {
        len.saturating_mul(2)
    }

    fn encode_into(&self, input: &[u8], _level: i32, output: &mut [u8]) -> Result<usize> {
        let mut slots = output.as_chunks_mut::<2>().0.iter_mut();
        let mut written = 0;
        for run in input.chunk_by(|a, b| a == b) {
            for part in run.chunks(255) {
                let slot = slots.next().ok_or(Error::Limit("run pair output"))?;
                *slot = [part.len() as u8, part[0]];
                written += 2;
            }
        }
        Ok(written)
    }

    fn decode_into(&self, input: &[u8], output: &mut [u8]) -> Result<usize> {
        let (pairs, tail) = input.as_chunks::<2>();
        if !tail.is_empty() {
            return Err(Error::Invalid("incomplete run pair"));
        }
        let size = output.len();
        let mut remaining = output;
        let mut previous_short = None;
        for &[count, value] in pairs {
            if count == 0 || previous_short == Some(value) {
                return Err(Error::Invalid("noncanonical run"));
            }
            let (run, rest) = remaining
                .split_at_mut_checked(count.into())
                .ok_or(Error::Invalid("run exceeds output"))?;
            run.fill(value);
            remaining = rest;
            previous_short = (count < 255).then_some(value);
        }
        if !remaining.is_empty() {
            return Err(Error::Invalid("missing run bytes"));
        }
        Ok(size)
    }
}

fn site_engine() -> Result<Engine> {
    let mut engine = Engine::default();
    engine.register_codec(RUNS_V1, RunPairs)?;
    Ok(engine)
}

fn main() -> Result<()> {
    let mut approved = [0; 259];
    approved[256..].copy_from_slice(&[1, 1, 7]);
    let identity = Identity::of(&approved);

    // The method number in a file never installs code.
    let portable = Engine::default();
    assert!(matches!(
        portable.decode_verified(FIXTURE, identity),
        Err(Error::UnknownCodec(RUNS_V1))
    ));
    let writer = site_engine()?;
    let block = writer.encode(&approved, Options::require(RUNS_V1))?;
    assert_eq!(block, FIXTURE);
    let reader = site_engine()?;
    let mut scratch = [0; 259];
    let decoded = reader.decode_verified_into(&block, identity, &mut scratch)?;
    assert_eq!(decoded, approved);
    assert!(
        reader
            .decode_verified(&block, Identity::of(b"unapproved"))
            .is_err()
    );

    // Export with a portable method before the last custom decoder is retired.
    let exported = reader.encode(decoded, Options::require(CodecId::STORE))?;
    assert_eq!(portable.decode_verified(&exported, identity)?, approved);

    // A short run can grow. Prefer permits a stored fallback.
    let literal = writer.encode(b"ABC", Options::prefer(RUNS_V1))?;
    assert_eq!(writer.inspect(&literal)?.codec, CodecId::STORE);
    println!(
        "checked {} original bytes, {} site bytes, {} portable bytes",
        approved.len(),
        block.len(),
        exported.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_fixture_and_portable_exit() {
        main().unwrap();
    }

    #[test]
    fn reject_ambiguous_and_wrong_sized_runs() {
        for malformed in [
            &[0, 6][..],
            &[1],
            &[3, 7],
            &[1, 7],
            &[1, 7, 1, 7],
            &[2, 1, 0, 2],
        ] {
            assert!(RunPairs.decode_into(malformed, &mut [0; 2]).is_err());
        }
        assert!(RunPairs.encode_into(b"xy", 0, &mut [0; 3]).is_err());
    }

    #[test]
    fn boundaries_obey_the_declared_bound_and_recover_exactly() {
        for n in [0, 1, 2, 254, 255, 256, 509, 510, 511, 4097] {
            for input in [vec![5; n], (0..n).map(|i| (i % 3) as u8).collect()] {
                let mut out = vec![0; RunPairs.encoded_bound(n)];
                let used = RunPairs.encode_into(&input, 0, &mut out).unwrap();
                let mut decoded = vec![0; n];
                assert_eq!(RunPairs.decode_into(&out[..used], &mut decoded).unwrap(), n);
                assert_eq!(input, decoded);
            }
        }
    }
}
