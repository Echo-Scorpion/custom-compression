//! Strict, single-disk classic ZIP subset. No extraction to filesystem paths.
//! Structure is checked on open. Payload length and CRC are checked on member read.
use crate::{Error, FormatLimits, Result, boundaries};
use flate2::{Decompress, FlushDecompress, Status};
use std::{collections::BTreeSet, ops::Range};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Method {
    Stored,
    Deflated,
}
impl Method {
    fn wire_code(self) -> u8 {
        match self {
            Self::Stored => 0,
            Self::Deflated => 8,
        }
    }
}

#[derive(Debug)]
pub struct Package<'a> {
    members: Vec<Member<'a>>,
    bytes: &'a [u8],
    limits: FormatLimits,
}
#[derive(Debug)]
pub struct Member<'a> {
    name: &'a str,
    method: Method,
    flags: u16,
    local: usize,
    range: Range<usize>,
    data: &'a [u8],
    plain: usize,
    crc: u32,
}

fn u16le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes(b[i..i + 2].try_into().unwrap())
}
fn u32le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn take<'a>(src: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (part, rest) = src
        .split_at_checked(len)
        .ok_or(Error::Invalid("truncated ZIP"))?;
    *src = rest;
    Ok(part)
}
fn extra(mut src: &[u8]) -> Result<()> {
    while !src.is_empty() {
        let field = take(&mut src, 4)?;
        if matches!(u16le(field, 0), 1 | 0x9901 | 0x7075) {
            return Err(Error::Invalid("unsupported ZIP extension"));
        }
        take(&mut src, usize::from(u16le(field, 2)))?;
    }
    Ok(())
}

fn checked_name(name: &[u8], flags: u16) -> Result<&str> {
    if name.len() > 1024 || (flags & 0x800 == 0 && !name.is_ascii()) {
        return Err(Error::Invalid("ZIP name encoding"));
    }
    let name = std::str::from_utf8(name).map_err(|_| Error::Invalid("ZIP name"))?;
    if name.contains(['\\', ':'])
        || name.chars().any(char::is_control)
        || name
            .strip_suffix('/')
            .unwrap_or(name)
            .split('/')
            .any(|part| {
                part.is_empty() || part == "." || part == ".." || part.ends_with(['.', ' '])
            })
    {
        return Err(Error::Invalid("ZIP path"));
    }
    Ok(name)
}

fn directory(bytes: &[u8]) -> Result<(&[u8], usize, usize)> {
    if bytes.len() < 22 {
        return Err(Error::Invalid("missing ZIP directory"));
    }
    let start = bytes.len().saturating_sub(65535 + 22);
    let mut candidates = (start..=bytes.len() - 22).rev().filter(|&i| {
        bytes[i..].starts_with(b"PK\x05\x06")
            && usize::from(u16le(bytes, i + 20)) == bytes.len() - i - 22
    });
    let end = candidates.next().ok_or(Error::Invalid("ZIP end"))?;
    let tail = &bytes[end..];
    let count = usize::from(u16le(tail, 10));
    let offset = u32le(tail, 16) as usize;
    if candidates.next().is_some()
        || u32le(tail, 4) != 0
        || count == 65535
        || count != usize::from(u16le(tail, 8))
        || offset.checked_add(u32le(tail, 12) as usize) != Some(end)
    {
        return Err(Error::Invalid("unsupported ZIP directory"));
    }
    Ok((&bytes[offset..end], offset, count))
}

impl<'a> Package<'a> {
    pub fn open(bytes: &'a [u8], limits: FormatLimits) -> Result<Self> {
        limits.check_input(bytes)?;
        let (mut central, offset, count) = directory(bytes)?;
        if count > limits.max_parts || count > central.len() / 46 {
            return Err(Error::Limit("ZIP members"));
        }
        let mut members = Vec::new();
        members
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation)?;
        let mut names = BTreeSet::new();
        let mut expanded = 0u64;
        for _ in 0..count {
            let h = take(&mut central, 46)?;
            if &h[..4] != b"PK\x01\x02" || u16le(h, 34) != 0 {
                return Err(Error::Invalid("ZIP record"));
            }
            let flags = u16le(h, 8);
            let method = match u16le(h, 10) {
                0 if flags & 6 == 0 => Method::Stored,
                8 => Method::Deflated,
                _ => return Err(Error::Invalid("unsupported ZIP method")),
            };
            if flags & !0x080e != 0 || !matches!(u32le(h, 38) >> 28, 0 | 4 | 8) {
                return Err(Error::Invalid("unsupported ZIP attributes"));
            }
            let name = checked_name(take(&mut central, usize::from(u16le(h, 28)))?, flags)?;
            if !names.insert(name.trim_end_matches('/').to_lowercase()) {
                return Err(Error::Invalid("duplicate ZIP name"));
            }
            extra(take(&mut central, usize::from(u16le(h, 30)))?)?;
            take(&mut central, usize::from(u16le(h, 32)))?;
            let packed = u32le(h, 20) as usize;
            let plain = u32le(h, 24) as usize;
            if method == Method::Stored && plain != packed || name.ends_with('/') && plain != 0 {
                return Err(Error::Invalid("ZIP member lengths"));
            }
            limits.check_output(plain)?;
            expanded = expanded
                .checked_add(plain as u64)
                .ok_or(Error::Limit("ZIP expansion"))?;
            if expanded > limits.max_decoded_bytes
                || plain > packed.max(1).saturating_mul(limits.max_expansion)
            {
                return Err(Error::Limit("ZIP expansion"));
            }
            let local = u32le(h, 42) as usize;
            members.push(Member {
                name,
                flags,
                method,
                plain,
                crc: u32le(h, 16),
                local,
                data: &[],
                range: 0..packed,
            });
        }
        if !central.is_empty() || members.iter().map(|m| m.local).min().unwrap_or(offset) != 0 {
            return Err(Error::Invalid("ZIP coverage"));
        }
        members.sort_unstable_by_key(|m| m.local);
        let mut end = offset;
        for m in members.iter_mut().rev() {
            m.check_local(bytes, end)?;
            end = m.local;
        }
        Ok(Self {
            members,
            bytes,
            limits,
        })
    }

    pub fn members(&self) -> &[Member<'a>] {
        &self.members
    }
    pub fn member(&self, name: &str) -> Option<&Member<'a>> {
        self.members.iter().find(|m| m.name == name)
    }
    pub fn boundaries(&self, block: usize) -> Result<Vec<u64>> {
        let cuts = self
            .members
            .iter()
            .flat_map(|m| [m.local, m.range.start, m.range.end]);
        boundaries(self.bytes.len(), cuts, block, self.limits.max_parts)
    }
}

impl<'a> Member<'a> {
    fn check_local(&mut self, bytes: &'a [u8], end: usize) -> Result<()> {
        let mut local = bytes
            .get(self.local..end)
            .ok_or(Error::Invalid("ZIP overlap"))?;
        let h = take(&mut local, 30)?;
        let method = u16::from(self.method.wire_code());
        if &h[..4] != b"PK\x03\x04"
            || u16le(h, 6) != self.flags
            || u16le(h, 8) != method
            || take(&mut local, usize::from(u16le(h, 26)))? != self.name.as_bytes()
        {
            return Err(Error::Invalid("ZIP local header"));
        }
        extra(take(&mut local, usize::from(u16le(h, 28)))?)?;
        let start = end - local.len();
        let packed = self.range.len();
        self.data = take(&mut local, packed)?;
        self.range = start..start + packed;
        let fields = [self.crc, packed as u32, self.plain as u32];
        let described = self.flags & 8 != 0;
        for (i, n) in fields.iter().enumerate() {
            let v = u32le(h, 14 + 4 * i);
            if v != *n && !(described && v == 0) {
                return Err(Error::Invalid("ZIP local size or CRC"));
            }
        }
        if described {
            if local.len() == 16 && take(&mut local, 4)? != b"PK\x07\x08" {
                return Err(Error::Invalid("ZIP descriptor"));
            }
            let desc = take(&mut local, 12)?;
            if fields != [u32le(desc, 0), u32le(desc, 4), u32le(desc, 8)] {
                return Err(Error::Invalid("ZIP descriptor fields"));
            }
        }
        if !local.is_empty() {
            return Err(Error::Invalid("ZIP unclaimed bytes"));
        }
        Ok(())
    }
    pub fn name(&self) -> &'a str {
        self.name
    }
    pub fn method(&self) -> Method {
        self.method
    }
    pub fn payload_range(&self) -> Range<usize> {
        self.range.clone()
    }
    pub fn encoded(&self) -> &'a [u8] {
        self.data
    }
    pub fn original_len(&self) -> usize {
        self.plain
    }

    /// Recover one bounded member, checking complete DEFLATE consumption, declared length and CRC.
    pub fn read(&self) -> Result<Vec<u8>> {
        extract(self.data, self.method, self.plain, self.crc)
    }
}

fn extract(data: &[u8], method: Method, plain: usize, crc: u32) -> Result<Vec<u8>> {
    if method == Method::Stored && plain != data.len() {
        return Err(Error::Invalid("stored length"));
    }
    let size = plain.checked_add(1).ok_or(Error::Limit("member length"))?;
    let mut out = Vec::new();
    out.try_reserve_exact(size).map_err(|_| Error::Allocation)?;
    match method {
        Method::Stored => out.extend_from_slice(data),
        Method::Deflated => {
            out.resize(size, 0);
            let mut stream = Decompress::new(false);
            let status = stream
                .decompress(data, &mut out, FlushDecompress::Finish)
                .map_err(|_| Error::Invalid("DEFLATE"))?;
            if status != Status::StreamEnd
                || stream.total_out() != plain as u64
                || stream.total_in() != data.len() as u64
            {
                return Err(Error::Invalid("DEFLATE length"));
            }
            out.truncate(plain);
        }
    }
    if crc32fast::hash(&out) != crc {
        return Err(Error::Integrity);
    }
    Ok(out)
}

use custom_compression::{
    Digest, Identity, digest,
    library::{
        Authorize, Fidelity, Library, Piece, Pin, Prepared, Store, VerifiedView, ViewKind, ViewSpec,
    },
};

/// Description of a checked original stream. Bind this to the permitted recipe in the host catalog.
#[derive(Clone, Copy, Debug)]
pub struct MemberTicket {
    pub name: Digest,
    pub original: Identity,
    pub crc: u32,
    pub method: Method,
}
pub struct PreparedMember {
    pub storage: Prepared,
    pub ticket: MemberTicket,
}
impl MemberTicket {
    fn spec(self) -> ViewSpec {
        let mut key = self.name.to_vec();
        key.push(self.method.wire_code());
        key.extend_from_slice(&self.original.len.to_le_bytes());
        key.extend_from_slice(&self.original.digest);
        key.extend_from_slice(&self.crc.to_le_bytes());
        ViewSpec::new(
            ViewKind::MEMBER,
            Fidelity::OriginalStreams,
            &key,
            b"zip-member-v1",
        )
    }

    /// Decode exactly one authorized stream. The caller separately enforces
    /// any application policy on the resulting content.
    pub fn extract(self, view: &VerifiedView, limits: FormatLimits) -> Result<Vec<u8>> {
        if self.spec() != view.pin().spec {
            return Err(Error::Integrity);
        }
        let payload = view.as_ref();
        limits.check_input(payload)?;
        let n = usize::try_from(self.original.len).map_err(|_| Error::Limit("member size"))?;
        limits.check_output(n)?;
        if self.original.len > limits.max_decoded_bytes
            || n > payload.len().max(1).saturating_mul(limits.max_expansion)
        {
            return Err(Error::Limit("member expansion"));
        }
        let bytes = extract(payload, self.method, n, self.crc)?;
        self.original.verify(&bytes)?;
        Ok(bytes)
    }
}

impl Package<'_> {
    /// Authorize the exact original member stream. The recipe stores no second copy.
    pub fn prepare_member<S: Store>(
        &self,
        library: &mut Library<S>,
        source: Pin,
        name: &str,
        authorize: &Authorize<'_>,
    ) -> Result<PreparedMember> {
        if !authorize(
            source.revision,
            custom_compression::library::Access::Prepare,
        ) || !authorize(
            source.revision,
            custom_compression::library::Access::Original,
        ) {
            return Err(Error::Denied);
        }
        source.original.verify(self.bytes)?;
        let m = self.member(name).ok_or(Error::Missing)?;
        if m.name.ends_with('/') {
            return Err(Error::Invalid("ZIP directory"));
        }
        let ticket = MemberTicket {
            name: digest(m.name.as_bytes()),
            method: m.method,
            crc: m.crc,
            original: Identity::of(&m.read()?),
        };
        let span = [Piece::Source(m.range.start as u64..m.range.end as u64)];
        let storage = library.prepare_view(
            source,
            ticket.spec(),
            Identity::of(m.data),
            if m.data.is_empty() { &[] } else { &span },
            authorize,
        )?;
        Ok(PreparedMember { storage, ticket })
    }
}
