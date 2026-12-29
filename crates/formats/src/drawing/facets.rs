use super::RECORD;
use crate::{Error, Result};
use custom_compression::{Transform, TransformId};

pub const FACETS: TransformId = TransformId(0x8201);

/// Difference successive *bit patterns* of like components within 50-byte facet records.
/// Separate the significance bytes of each component. The last two attribute bytes
/// are just separated, so even unknown extension values pass through unchanged.
pub struct FacetDelta;
impl Transform for FacetDelta {
    fn forward(&self, input: &[u8], out: &mut [u8]) -> Result<usize> {
        if !input.len().is_multiple_of(RECORD) || out.len() < input.len() {
            return Err(Error::Invalid("facet rows"));
        }
        let n = input.len() / RECORD;
        let mut prev = [0u32; 12];
        for (i, row) in input.chunks_exact(RECORD).enumerate() {
            for (j, word) in row[..48].chunks_exact(4).enumerate() {
                let value = u32::from_le_bytes(word.try_into().unwrap());
                let bytes = value.wrapping_sub(prev[j]).to_le_bytes();
                prev[j] = value;
                for k in 0..4 {
                    out[(4 * j + k) * n + i] = bytes[k];
                }
            }
            for k in 48..50 {
                out[k * n + i] = row[k];
            }
        }
        Ok(input.len())
    }
    fn reverse(&self, input: &[u8], out: &mut [u8]) -> Result<usize> {
        if !input.len().is_multiple_of(RECORD) || out.len() < input.len() {
            return Err(Error::Invalid("facet lanes"));
        }
        let n = input.len() / RECORD;
        let mut prev = [0u32; 12];
        for (i, row) in out[..input.len()].chunks_exact_mut(RECORD).enumerate() {
            for (j, word) in row[..48].chunks_exact_mut(4).enumerate() {
                let bytes = std::array::from_fn(|k| input[(4 * j + k) * n + i]);
                prev[j] = prev[j].wrapping_add(u32::from_le_bytes(bytes));
                word.copy_from_slice(&prev[j].to_le_bytes());
            }
            for k in 48..50 {
                row[k] = input[k * n + i];
            }
        }
        Ok(input.len())
    }
}
