use crate::{Codec, Digest, Error, Identity, Result, builtin::Resolved};
use crate::{Transform, TransformId};
use std::{
    borrow::Cow,
    time::{Duration, Instant},
};
use std::{collections::BTreeMap, sync::Arc};

pub(crate) const HEADER: usize = 56;
pub(crate) const CHECK: usize = 4;

// Rebuilding a verbatim frame from a retained original must produce exactly
// the same header as an ordinary encoder, including the reserved bytes.
pub(crate) fn write_header(
    out: &mut [u8],
    codec: CodecId,
    transform: TransformId,
    dictionary: bool,
    original: Identity,
    intermediate: u32,
    payload: u32,
) {
    out[..4].copy_from_slice(b"CCB1");
    out[4..6].copy_from_slice(&codec.0.to_le_bytes());
    out[6..8].copy_from_slice(&transform.0.to_le_bytes());
    out[8] = u8::from(dictionary);
    out[9..12].fill(0);
    out[12..16].copy_from_slice(&(original.len as u32).to_le_bytes());
    out[16..20].copy_from_slice(&intermediate.to_le_bytes());
    out[20..24].copy_from_slice(&payload.to_le_bytes());
    out[24..HEADER].copy_from_slice(&original.digest);
}

/// The identity is always computed from this immutable borrow. No caller can
/// supply a digest for different bytes, even on an encoder cache miss.
pub(crate) struct BlockInput<'a> {
    bytes: &'a [u8],
    identity: Option<Identity>,
    start: Instant,
}

impl<'a> BlockInput<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            identity: None,
            start: Instant::now(),
        }
    }
    pub(crate) fn check_time(&self, engine: &Engine) -> Result<()> {
        engine.check_time(self.start)
    }
    pub(crate) fn identify(&mut self) -> Identity {
        *self
            .identity
            .get_or_insert_with(|| Identity::of(self.bytes))
    }
}

/// Stable method identifier. A change to decoding semantics needs a new identifier.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct CodecId(pub u16);

impl CodecId {
    pub const STORE: Self = Self(0);
    pub const ZSTD: Self = Self(1);
    pub const LZ4: Self = Self(2);
}

/// Limits apply on both sides. Decoding never uses limits supplied by the payload.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_block: usize,
    pub max_encoded_block: usize,
    pub max_intermediate: usize,
    pub max_expansion: usize,
    pub max_dictionary: usize,
    pub max_dictionary_set: usize,
    /// Maximum cumulative original bytes per archive or revision.
    pub max_total_bytes: u64,
    /// Maximum total size of one stored archive, including all metadata.
    pub max_stored_bytes: u64,
    pub max_chunks: u32,
    pub max_range_bytes: usize,
    pub max_manifest_bytes: usize,
    /// Maximum total block bytes decoded to satisfy a view or partial read.
    pub max_read_work: u64,
    /// Maximum library-owned block output and scratch. Excludes codec internals and caller data.
    pub max_working_bytes: usize,
    /// Cooperative deadline. A running external method is never forcibly interrupted.
    pub max_block_time: Option<Duration>,
}
impl Limits {
    pub(crate) fn check_record(&self, stored: u32, len: u32) -> Result<()> {
        if (stored as usize) < HEADER + CHECK
            || stored as usize > self.max_encoded_block
            || len == 0
            || len as usize > self.max_block
        {
            return Err(Error::Invalid("record length"));
        }
        Ok(())
    }
    pub(crate) fn metadata_cap(&self) -> usize {
        self.max_stored_bytes.min(self.max_manifest_bytes as u64) as usize
    }
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_block: 16 * 1024 * 1024,
            max_encoded_block: 32 * 1024 * 1024,
            max_intermediate: 32 * 1024 * 1024,
            max_expansion: 1_048_576,
            max_dictionary: 8 * 1024 * 1024,
            max_dictionary_set: 16 * 1024 * 1024,
            max_total_bytes: 64 << 30,
            max_stored_bytes: 80 << 30,
            max_chunks: 262144,
            max_range_bytes: 64 * 1024 * 1024,
            max_manifest_bytes: 16 * 1024 * 1024,
            max_read_work: 512 * 1024 * 1024,
            max_working_bytes: 64 * 1024 * 1024,
            max_block_time: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Method {
    #[default]
    Auto,
    /// Fall back to storing the original if the requested method does not save space.
    Prefer(CodecId),
    /// Use this exact method even if doing so increases stored size.
    Require(CodecId),
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub method: Method,
    pub transform: TransformId,
    pub level: i32,
    pub dictionary: Option<Digest>,
    /// Only omit dictionary cost when the receiver or storage already has it.
    pub shared_dictionary: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            method: Method::Auto,
            transform: TransformId::NONE,
            level: 1,
            dictionary: None,
            shared_dictionary: false,
        }
    }
}
impl Options {
    pub fn with_transform(mut self, id: TransformId) -> Self {
        self.transform = id;
        self
    }
    pub fn dictionary_already_available(mut self) -> Self {
        self.shared_dictionary = true;
        self
    }
    pub fn with_dictionary(mut self, id: Digest) -> Self {
        self.dictionary = Some(id);
        self
    }
    pub fn require(codec: CodecId) -> Self {
        Self {
            method: Method::Require(codec),
            ..Self::default()
        }
    }
    pub fn prefer(codec: CodecId) -> Self {
        Self {
            method: Method::Prefer(codec),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub codec: CodecId,
    pub transform: TransformId,
    pub intermediate_len: usize,
    pub original: Identity,
    pub stored_len: usize,
    pub payload_bytes: usize,
    pub dictionary: Option<Digest>,
    /// None if an external dependency cannot be resolved in this engine.
    pub dictionary_bytes: Option<usize>,
}
impl Info {
    pub fn framing_bytes(self) -> usize {
        self.stored_len - self.payload_bytes
    }
    pub fn total_bytes(self) -> Option<usize> {
        self.stored_len.checked_add(self.dictionary_bytes?)
    }
}

/// A reusable set of caller-controlled limits and trusted methods.
#[derive(Clone, Default)]
pub struct Engine {
    #[cfg(feature = "zstd")]
    pub(crate) reuse: crate::zstd_reuse::Reuse,
    limits: Limits,
    control: Option<crate::Control>,
    transforms: BTreeMap<TransformId, Arc<dyn Transform>>,
    custom: BTreeMap<CodecId, Arc<dyn Codec>>,
    dictionaries: BTreeMap<Digest, Arc<[u8]>>,
    registered_bytes: usize,
}

impl Engine {
    pub fn with_control(mut self, control: crate::Control) -> Self {
        self.control = Some(control);
        self
    }
    pub(crate) fn control(&self) -> Option<crate::Control> {
        self.control.clone()
    }
    pub fn checkpoint(&self) -> Result<()> {
        if let Some(control) = &self.control {
            control.check()?
        }
        Ok(())
    }
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }
    /// Install a trusted codec. Site-specific IDs start at 0x8000 and cannot be overwritten.
    pub fn register_codec(&mut self, id: CodecId, method: impl Codec) -> Result<()> {
        if id.0 < 0x8000 || self.custom.contains_key(&id) {
            return Err(Error::Invalid("reserved or duplicate codec"));
        }
        self.custom.insert(id, Arc::new(method));
        Ok(())
    }
    /// Register a trusted reversible transform. Assign a fresh site ID for every incompatible change.
    pub fn register_transform(
        &mut self,
        id: TransformId,
        t: impl Transform + 'static,
    ) -> Result<()> {
        if id.0 < 0x8000 || self.transforms.contains_key(&id) {
            return Err(Error::Invalid("reserved or duplicate transform"));
        }
        self.transforms.insert(id, Arc::new(t));
        Ok(())
    }
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Add only dictionaries trusted for this engine's sharing scope.
    pub fn add_dictionary(&mut self, bytes: &[u8]) -> Result<Digest> {
        if bytes.is_empty() {
            return Err(Error::Invalid("empty dictionary"));
        }
        if bytes.len() > self.limits.max_dictionary {
            return Err(Error::Limit("dictionary"));
        }
        let id = crate::digest(bytes);
        if self.dictionaries.contains_key(&id) {
            return Err(Error::Invalid("duplicate dictionary"));
        }
        self.registered_bytes = self
            .registered_bytes
            .checked_add(bytes.len())
            .filter(|&n| n <= self.limits.max_dictionary_set)
            .ok_or(Error::Limit("dictionary set"))?;
        self.dictionaries.insert(id, Arc::from(bytes));
        Ok(id)
    }

    /// Train offline on caller-approved samples. Treat the returned dictionary as sensitive.
    #[cfg(feature = "train")]
    pub fn train_dictionary(&self, samples: &[&[u8]], size: usize) -> Result<Vec<u8>> {
        if size > self.limits.max_dictionary || samples.len() > 1_000_000 {
            return Err(Error::Limit("dictionary"));
        }
        if size < 256 || samples.is_empty() {
            return Err(Error::Invalid("training data"));
        }
        let total = samples
            .iter()
            .try_fold(0usize, |sum, x| sum.checked_add(x.len()));
        if total.is_none_or(|n| n > self.limits.max_block) {
            return Err(Error::Limit("training samples"));
        }
        zstd::dict::from_samples(samples, size).map_err(|_| Error::Codec("dictionary training"))
    }

    pub(crate) fn dictionary(&self, codec: CodecId, id: Option<Digest>) -> Result<&[u8]> {
        match id {
            None => Ok(&[]),
            Some(_) if codec != CodecId::ZSTD => Err(Error::Invalid("codec with dictionary")),
            Some(id) => self
                .dictionaries
                .get(&id)
                .map(AsRef::as_ref)
                .ok_or(Error::MissingDictionary(id)),
        }
    }

    fn resolve(&self, codec: CodecId, id: Option<Digest>) -> Result<Resolved<'_>> {
        let _dict = self.dictionary(codec, id)?;
        match codec {
            CodecId::STORE => Ok(Resolved::Stored),
            #[cfg(feature = "zstd")]
            CodecId::ZSTD => Ok(Resolved::Zstd(crate::zstd_reuse::Setup::block(
                self, id, _dict,
            ))),
            #[cfg(feature = "lz4")]
            CodecId::LZ4 => Ok(Resolved::Lz4),
            _ => self
                .custom
                .get(&codec)
                .map(|c| Resolved::Registered(c.as_ref()))
                .ok_or(Error::UnknownCodec(codec)),
        }
    }

    fn filter(&self, id: TransformId) -> Result<Option<&dyn Transform>> {
        if id == TransformId::NONE {
            return Ok(None);
        }
        crate::transform::builtin(id)
            .or_else(|| self.transforms.get(&id).map(AsRef::as_ref))
            .map(Some)
            .ok_or(Error::UnknownTransform(id))
    }

    fn prepare<'a>(
        &self,
        input: &'a [u8],
        method: Option<&dyn Transform>,
    ) -> Result<Cow<'a, [u8]>> {
        let Some(filter) = method else {
            return Ok(Cow::Borrowed(input));
        };
        let size = filter.bound(input.len());
        if size > self.limits.max_intermediate
            || size > self.limits.max_working_bytes
            || size > u32::MAX as usize
        {
            return Err(Error::Limit("transform scratch"));
        }
        let mut tmp = crate::buffer(size)?;
        let n = filter.forward(input, &mut tmp)?;
        if n > size {
            return Err(Error::Invalid("transform output"));
        }
        tmp.truncate(n);
        Ok(Cow::Owned(tmp))
    }

    fn check_original(&self, size: usize) -> Result<()> {
        if size > self.limits.max_block || size > u32::MAX as usize {
            return Err(Error::Limit("block"));
        }
        Ok(())
    }

    fn sizes(&self, plain: usize, total: usize, body: usize) -> Result<()> {
        self.check_original(plain)?;
        if total > self.limits.max_encoded_block || body > u32::MAX as usize {
            return Err(Error::Limit("encoded block"));
        }
        if plain > body.max(1).saturating_mul(self.limits.max_expansion) {
            return Err(Error::Limit("expansion"));
        }
        Ok(())
    }

    pub(crate) fn check_time(&self, start: Instant) -> Result<()> {
        self.checkpoint()?;
        if self
            .limits
            .max_block_time
            .is_some_and(|t| start.elapsed() >= t)
        {
            return Err(Error::Limit("block time"));
        }
        Ok(())
    }

    fn auto(&self, n: usize) -> CodecId {
        if n < 128 {
            CodecId::STORE
        } else if cfg!(feature = "zstd") {
            CodecId::ZSTD
        } else if cfg!(feature = "lz4") {
            CodecId::LZ4
        } else {
            CodecId::STORE
        }
    }

    /// Encode with bounded output and optional transform scratch. Required methods never silently switch.
    pub fn encode(&self, input: &[u8], options: Options) -> Result<Vec<u8>> {
        self.encode_capped(input, options, self.limits.max_encoded_block)
    }

    pub(crate) fn encode_capped(
        &self,
        input: &[u8],
        options: Options,
        cap: usize,
    ) -> Result<Vec<u8>> {
        self.encode_input(BlockInput::new(input), options, cap)
    }

    pub(crate) fn encode_input(
        &self,
        input: BlockInput<'_>,
        options: Options,
        cap: usize,
    ) -> Result<Vec<u8>> {
        self.encode_with(input, options, self.filter(options.transform)?, cap)
    }

    /// Combine built-in transforms for complete, adjacent sections with a shared codec.
    pub fn encode_sections(
        &self,
        input: &[u8],
        plan: &[crate::Section],
        options: Options,
    ) -> Result<Vec<u8>> {
        self.checkpoint()?;
        self.check_original(input.len())?;
        if options.transform != TransformId::NONE {
            return Err(Error::Invalid("multiple transforms"));
        }
        let filter = crate::sections::Mixed::new(plan, input.len())?;
        self.encode_with(
            BlockInput::new(input),
            options.with_transform(TransformId::SECTIONS),
            Some(&filter),
            self.limits.max_encoded_block,
        )
    }

    pub(crate) fn preferred_codec(&self, n: usize, options: Options) -> CodecId {
        match options.method {
            Method::Auto if options.dictionary.is_some() => CodecId::ZSTD,
            Method::Auto => self.auto(n),
            Method::Require(id) | Method::Prefer(id) => id,
        }
    }

    fn encode_with(
        &self,
        mut source: BlockInput<'_>,
        options: Options,
        filter: Option<&dyn Transform>,
        stored_cap: usize,
    ) -> Result<Vec<u8>> {
        let start = source.start;
        self.check_time(start)?;
        let input = source.bytes;
        self.check_original(input.len())?;
        let mut dictionary = options.dictionary;
        let mut codec = self.preferred_codec(input.len(), options);
        let method = self.resolve(codec, dictionary)?;
        let dict_cost = if options.shared_dictionary {
            0
        } else {
            self.dictionary(codec, dictionary)?.len()
        };
        let mut transform = options.transform;
        let prepared = self.prepare(input, filter)?;
        let mut intermediate = prepared.len();
        let scratch = match &prepared {
            Cow::Borrowed(_) => 0,
            Cow::Owned(v) => v.capacity(),
        };
        let mut head = header_size(dictionary);
        let cap = self
            .limits
            .max_working_bytes
            .saturating_sub(scratch)
            .min(self.limits.max_encoded_block)
            .min(stored_cap);
        let decode_bytes = input
            .len()
            .checked_add(decode_scratch(codec, transform, intermediate));
        let too_big = decode_bytes.is_none_or(|n| n > self.limits.max_working_bytes);
        if !matches!(options.method, Method::Require(_))
            && (too_big
                || cap < head + CHECK
                || (matches!(method, Resolved::Stored) && intermediate > cap - head - CHECK))
        {
            drop(prepared);
            let raw =
                self.encode_with(source, Options::require(CodecId::STORE), None, stored_cap)?;
            self.check_time(start)?;
            return Ok(raw);
        }
        if too_big {
            return Err(Error::Limit("decode scratch"));
        }
        let room = cap
            .checked_sub(head + CHECK)
            .ok_or(Error::Limit("encoded block"))?;
        let bound = method.encoded_bound(intermediate);
        if matches!(method, Resolved::Stored) && bound > room {
            return Err(Error::Limit("encoded block"));
        }
        let end = head + bound.min(room);
        let fallback = if matches!(options.method, Method::Require(_)) {
            0
        } else {
            HEADER
                .checked_add(input.len())
                .ok_or(Error::Limit("raw size"))?
                .min(cap - CHECK)
        };
        let mut out = crate::buffer(end.max(fallback) + CHECK)?;
        let mut n = method.encode(&prepared, options.level, &mut out[head..end])?;
        drop(prepared);
        let cost = n.saturating_add(head - HEADER).saturating_add(dict_cost);
        if (codec != CodecId::STORE || transform != TransformId::NONE)
            && !matches!(options.method, Method::Require(_))
            && (cost >= input.len()
                || input.len().max(intermediate)
                    > n.max(1).saturating_mul(self.limits.max_expansion))
        {
            codec = CodecId::STORE;
            dictionary = None;
            transform = TransformId::NONE;
            intermediate = input.len();
            head = HEADER;
            n = input.len();
            if n > cap - HEADER - CHECK {
                return Err(Error::Limit("raw fallback"));
            }
            out[head..head + n].copy_from_slice(input);
        }
        let total = head + n + CHECK;
        self.sizes(input.len(), total, n)?;
        self.check_intermediate(transform, intermediate, n)?;
        out.truncate(total);
        write_header(
            &mut out,
            codec,
            transform,
            dictionary.is_some(),
            source.identify(),
            intermediate as u32,
            n as u32,
        );
        if let Some(id) = dictionary {
            out[HEADER..head].copy_from_slice(&id)
        }
        let crc = crc32fast::hash(&out[..head + n]);
        out[head + n..].copy_from_slice(&crc.to_le_bytes());
        if self.custom.contains_key(&codec) || self.transforms.contains_key(&transform) {
            let scratch = if transform != TransformId::NONE && codec != CodecId::STORE {
                intermediate
            } else {
                0
            };
            if input.len().saturating_add(scratch)
                > self.limits.max_working_bytes.saturating_sub(out.capacity())
            {
                return Err(Error::Limit("verification scratch"));
            }
            if self.decode_cow(&out)?.as_ref() != input {
                return Err(Error::Integrity);
            }
        }
        self.check_time(start)?;
        out.shrink_to_fit();
        Ok(out)
    }

    /// Check framing and CRC without decompressing. These claims are untrusted.
    pub fn inspect(&self, b: &[u8]) -> Result<Info> {
        Ok(self.parse(b)?.info)
    }

    fn check_intermediate(&self, id: TransformId, len: usize, payload: usize) -> Result<()> {
        if id != TransformId::NONE
            && (len > self.limits.max_intermediate
                || len > payload.max(1).saturating_mul(self.limits.max_expansion))
        {
            return Err(Error::Limit("intermediate bytes"));
        }
        Ok(())
    }
    fn parse<'a>(&self, b: &'a [u8]) -> Result<Block<'a>> {
        if b.len() < HEADER + CHECK || &b[..4] != b"CCB1" || b[8] > 1 || b[9..12] != [0; 3] {
            return Err(Error::Invalid("block header"));
        }
        let codec = CodecId(u16::from_le_bytes([b[4], b[5]]));
        let transform = TransformId(u16::from_le_bytes([b[6], b[7]]));
        let value = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
        let dictionary = if b[8] == 1 {
            if codec != CodecId::ZSTD || b.len() < HEADER + 32 + CHECK {
                return Err(Error::Invalid("dictionary header"));
            }
            Some(b[HEADER..HEADER + 32].try_into().unwrap())
        } else {
            None
        };
        let plain = value(12);
        let intermediate = value(16);
        let payload_bytes = value(20);
        self.sizes(plain, b.len(), payload_bytes)?;
        let (bytes, crc) = b.split_at(b.len() - CHECK);
        let body = &bytes[header_size(dictionary)..];
        self.check_intermediate(transform, intermediate, payload_bytes)?;
        if (transform == TransformId::NONE && intermediate != plain)
            || payload_bytes != body.len()
            || (codec == CodecId::STORE && body.len() != intermediate)
        {
            return Err(Error::Invalid("block length"));
        }
        if crc32fast::hash(bytes).to_le_bytes() != crc {
            return Err(Error::Integrity);
        }
        let info = Info {
            transform,
            intermediate_len: intermediate,
            codec,
            dictionary,
            original: Identity {
                len: plain as u64,
                digest: b[24..56].try_into().unwrap(),
            },
            stored_len: b.len(),
            payload_bytes,
            dictionary_bytes: match dictionary {
                None => Some(0),
                Some(id) => self.dictionaries.get(&id).map(|bytes| bytes.len()),
            },
        };
        Ok(Block { info, body })
    }

    /// Check the entire original against an expected identity from the caller.
    pub fn decode_verified(&self, b: &[u8], expected: Identity) -> Result<Vec<u8>> {
        self.decode_where(b, Some(expected), |_| Ok(()))
    }

    pub fn decode(&self, b: &[u8]) -> Result<Vec<u8>> {
        self.decode_where(b, None, |_| Ok(()))
    }

    pub(crate) fn decode_where(
        &self,
        b: &[u8],
        expected: Option<Identity>,
        check: impl FnOnce(Info) -> Result<()>,
    ) -> Result<Vec<u8>> {
        let start = Instant::now();
        let block = self.open_block(b, expected, start)?;
        check(block.info)?;
        self.restore_parsed(block, start)
    }

    // Match external expectations before resolving codecs or writing to caller
    // memory. A successful decode must still verify every original byte.
    fn open_block<'a>(
        &self,
        b: &'a [u8],
        expected: Option<Identity>,
        start: Instant,
    ) -> Result<Block<'a>> {
        self.check_time(start)?;
        let block = self.parse(b)?;
        if expected.is_some_and(|id| id != block.info.original) {
            return Err(Error::Integrity);
        }
        Ok(block)
    }

    fn restore_parsed(&self, block: Block<'_>, start: Instant) -> Result<Vec<u8>> {
        let method = self.resolve(block.info.codec, block.info.dictionary)?;
        let filter = self.filter(block.info.transform)?;
        let len = block.info.original.len as usize;
        if len.saturating_add(block.scratch()) > self.limits.max_working_bytes {
            return Err(Error::Limit("decode scratch"));
        }
        let mut out = crate::buffer(len)?;
        block.decode(method, filter, &mut out)?;
        self.check_time(start)?;
        Ok(out)
    }

    /// Verify and borrow raw blocks. Compressed blocks yield owned bytes.
    pub fn decode_cow<'a>(&self, b: &'a [u8]) -> Result<Cow<'a, [u8]>> {
        self.restore_cow(b, None)
    }

    /// Verify against an independent identity. Borrow a plain stored payload,
    /// or return owned bytes when decoding or reversing a transform is necessary.
    pub fn decode_verified_cow<'a>(
        &self,
        b: &'a [u8],
        expected: Identity,
    ) -> Result<Cow<'a, [u8]>> {
        self.restore_cow(b, Some(expected))
    }

    fn restore_cow<'a>(&self, b: &'a [u8], expected: Option<Identity>) -> Result<Cow<'a, [u8]>> {
        let start = Instant::now();
        let block = self.open_block(b, expected, start)?;
        if block.info.codec == CodecId::STORE && block.info.transform == TransformId::NONE {
            block.info.original.verify(block.body)?;
            self.check_time(start)?;
            return Ok(Cow::Borrowed(block.body));
        }
        Ok(Cow::Owned(self.restore_parsed(block, start)?))
    }

    /// Decode into caller-owned scratch. Only the returned slice may be used on success.
    /// An error can leave unverified bytes in scratch, which must be discarded.
    pub fn decode_into<'a>(&self, b: &[u8], scratch: &'a mut [u8]) -> Result<&'a [u8]> {
        self.restore_into(b, None, scratch)
    }

    /// Check the independently trusted identity and decode into caller-owned
    /// space. Use only the returned slice. Discard scratch on any error.
    pub fn decode_verified_into<'a>(
        &self,
        b: &[u8],
        expected: Identity,
        scratch: &'a mut [u8],
    ) -> Result<&'a [u8]> {
        self.restore_into(b, Some(expected), scratch)
    }

    fn restore_into<'a>(
        &self,
        b: &[u8],
        expected: Option<Identity>,
        scratch: &'a mut [u8],
    ) -> Result<&'a [u8]> {
        let start = Instant::now();
        let block = self.open_block(b, expected, start)?;
        let method = self.resolve(block.info.codec, block.info.dictionary)?;
        let out = scratch
            .get_mut(..block.info.original.len as usize)
            .ok_or(Error::Limit("destination"))?;
        let filter = self.filter(block.info.transform)?;
        if block.scratch() > self.limits.max_working_bytes {
            return Err(Error::Limit("decode scratch"));
        }
        block.decode(method, filter, out)?;
        self.check_time(start)?;
        Ok(out)
    }
}

fn decode_scratch(codec: CodecId, transform: TransformId, intermediate: usize) -> usize {
    if codec == CodecId::STORE || transform == TransformId::NONE {
        0
    } else {
        intermediate
    }
}
fn header_size(dictionary: Option<Digest>) -> usize {
    HEADER + if dictionary.is_some() { 32 } else { 0 }
}

struct Block<'a> {
    info: Info,
    body: &'a [u8],
}
impl Block<'_> {
    fn scratch(&self) -> usize {
        decode_scratch(
            self.info.codec,
            self.info.transform,
            self.info.intermediate_len,
        )
    }
    fn decode(
        self,
        method: Resolved<'_>,
        filter: Option<&dyn Transform>,
        out: &mut [u8],
    ) -> Result<()> {
        if let Some(filter) = filter {
            let tmp;
            let transformed = if self.info.codec == CodecId::STORE {
                self.body
            } else {
                let mut work = crate::buffer(self.info.intermediate_len)?;
                method.decode(self.body, &mut work)?;
                tmp = work;
                &tmp[..]
            };
            if filter.reverse(transformed, out)? != out.len() {
                return Err(Error::Invalid("inverse length"));
            }
        } else {
            method.decode(self.body, out)?;
        }
        self.info.original.verify(out)
    }
}

/// Encode one bounded buffer. For multiple operations reuse an [Engine].
pub fn compress(data: &[u8]) -> Result<Vec<u8>> {
    Engine::default().encode(data, Options::default())
}

/// Recover one complete buffer. An embedded checksum cannot authenticate the sender.
pub fn decompress(encoded: &[u8]) -> Result<Vec<u8>> {
    Engine::default().decode(encoded)
}
