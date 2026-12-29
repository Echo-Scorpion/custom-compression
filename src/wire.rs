use crate::{Error, Identity, Result};

/// A bounded slice cursor. Lengths must still be checked against application limits.
pub(crate) struct Input<'a>(pub &'a [u8]);
impl<'a> Input<'a> {
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let (part, rest) = self
            .0
            .split_at_checked(n)
            .ok_or(Error::Invalid("truncated metadata"))?;
        self.0 = rest;
        Ok(part)
    }
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.bytes(N)?.try_into().unwrap())
    }
    pub fn expect(&mut self, magic: &[u8]) -> Result<()> {
        if self.bytes(magic.len())? != magic {
            return Err(Error::Invalid("metadata version"));
        }
        Ok(())
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    pub fn u128(&mut self) -> Result<u128> {
        Ok(u128::from_le_bytes(self.array()?))
    }
    pub fn identity(&mut self) -> Result<Identity> {
        Ok(Identity {
            len: self.u64()?,
            digest: self.array()?,
        })
    }
    pub fn finish(self) -> Result<()> {
        if !self.0.is_empty() {
            return Err(Error::Invalid("metadata trailer"));
        }
        Ok(())
    }
}
pub(crate) fn identity(dst: &mut Vec<u8>, id: Identity) {
    dst.extend_from_slice(&id.len.to_le_bytes());
    dst.extend_from_slice(&id.digest);
}

#[cfg(feature = "file-store")]
pub(crate) fn digest_from_hex(s: &str) -> Option<crate::Digest> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(key)
}
