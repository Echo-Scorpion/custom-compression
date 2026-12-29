//! Reuse the allocation behind independent one-shot jobs. Never hold a
//! shared lock while compressing, decompressing or calling application code.
use crate::{Digest, Engine, Error, Result};
use std::sync::{Arc, Mutex, MutexGuard};
use zstd::zstd_safe::{CCtx, CParameter, DCtx, DParameter};

/// Current idle native memory according to Zstandard and cumulative reuse counts.
/// In-flight jobs, Rust bookkeeping, output buffers and externally owned
/// dictionaries are separate costs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZstdReuseStats {
    pub max_idle_bytes: usize,
    pub encoder_bytes: usize,
    pub decoder_bytes: usize,
    pub encoder_hits: u64,
    pub decoder_hits: u64,
}

pub(crate) struct Level(i32);

type Encoder = CCtx<'static>;
type Decoder = DCtx<'static>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    Block(Option<Digest>),
    Standard(u32),
}

#[derive(Default)]
struct State {
    encoder: Option<((Profile, i32), Encoder)>,
    decoder: Option<(Profile, Decoder)>,
    stats: ZstdReuseStats,
}

impl State {
    fn encoder(&mut self, key: (Profile, i32)) -> Option<Encoder> {
        if self.encoder.as_ref()?.0 != key {
            return None;
        }
        self.stats.encoder_hits = self.stats.encoder_hits.saturating_add(1);
        self.stats.encoder_bytes = 0;
        self.encoder.take().map(|(_, ctx)| ctx)
    }
    fn decoder(&mut self, profile: Profile) -> Option<Decoder> {
        if self.decoder.as_ref()?.0 != profile {
            return None;
        }
        self.stats.decoder_hits = self.stats.decoder_hits.saturating_add(1);
        self.stats.decoder_bytes = 0;
        self.decoder.take().map(|(_, ctx)| ctx)
    }
    fn keep_encoder(&mut self, key: (Profile, i32), ctx: Encoder) {
        let bytes = ctx.sizeof();
        if bytes <= self.stats.max_idle_bytes - self.stats.decoder_bytes {
            self.stats.encoder_bytes = bytes;
            self.encoder = Some((key, ctx));
        }
    }
    fn keep_decoder(&mut self, profile: Profile, ctx: Decoder) {
        let bytes = ctx.sizeof();
        if bytes <= self.stats.max_idle_bytes - self.stats.encoder_bytes {
            self.stats.decoder_bytes = bytes;
            self.decoder = Some((profile, ctx));
        }
    }
}

#[derive(Default, Clone)]
pub(crate) struct Reuse(Option<Arc<Mutex<State>>>);

impl Reuse {
    fn lock(&self) -> Option<MutexGuard<'_, State>> {
        Some(self.0.as_ref()?.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Engine {
    /// Start a fresh allowance for one idle Zstandard encoder and one decoder.
    /// Clones share the allowance. Zero disables reuse for the returned engine.
    /// Keep clones in one trust domain and drop them all when it ends.
    /// The cap is on idle native memory. Limit active workers separately.
    pub fn with_zstd_reuse(mut self, max_idle_bytes: usize) -> Self {
        self.reuse = Reuse((max_idle_bytes > 0).then(|| {
            Arc::new(Mutex::new(State {
                stats: ZstdReuseStats {
                    max_idle_bytes,
                    ..Default::default()
                },
                ..Default::default()
            }))
        }));
        self
    }

    /// Returns None for the default, stateless engine.
    pub fn zstd_reuse_stats(&self) -> Option<ZstdReuseStats> {
        self.reuse.lock().map(|state| state.stats)
    }
}

/// A trusted engine has already resolved the exact dictionary.
pub(crate) struct Setup<'a> {
    reuse: &'a Reuse,
    profile: Profile,
    dictionary: &'a [u8],
}
impl<'a> Setup<'a> {
    pub(crate) fn block(engine: &'a Engine, id: Option<Digest>, dictionary: &'a [u8]) -> Self {
        Self {
            reuse: &engine.reuse,
            profile: Profile::Block(id),
            dictionary,
        }
    }

    pub(crate) fn standard(engine: &'a Engine, window_log: u32) -> Self {
        Self {
            reuse: &engine.reuse,
            profile: Profile::Standard(window_log),
            dictionary: &[],
        }
    }

    fn encoder(&self, level: i32) -> Result<Encoder> {
        let mut ctx = Encoder::try_create().ok_or(Error::Allocation)?;
        ctx.set_parameter(CParameter::CompressionLevel(level))
            .map_err(|_| Error::Invalid("Zstd level"))?;
        ctx.load_dictionary(self.dictionary)
            .map_err(|_| Error::Codec("Zstd encoder dictionary"))?;
        if let Profile::Standard(log) = self.profile {
            ctx.set_parameter(CParameter::WindowLog(log))
                .map_err(|_| Error::Codec("Zstandard window"))?;
        }
        Ok(ctx)
    }
    fn decoder(&self) -> Result<Decoder> {
        let mut ctx = Decoder::try_create().ok_or(Error::Allocation)?;
        ctx.load_dictionary(self.dictionary)
            .map_err(|_| Error::Codec("Zstd decoder dictionary"))?;
        if let Profile::Standard(log) = self.profile {
            ctx.set_parameter(DParameter::WindowLogMax(log))
                .map_err(|_| Error::Codec("Zstandard window"))?;
        }
        Ok(ctx)
    }
    pub(crate) fn level(&self, level: i32) -> Result<Level> {
        if !zstd::compression_level_range().contains(&level) {
            return Err(Error::Invalid(match self.profile {
                Profile::Block(_) => "Zstd level",
                Profile::Standard(_) => "Zstandard level",
            }));
        }
        Ok(Level(level))
    }
    pub(crate) fn encode(
        &self,
        input: &[u8],
        Level(level): Level,
        out: &mut [u8],
    ) -> Result<usize> {
        let key = (self.profile, level);
        let previous = self.reuse.lock().and_then(|mut state| state.encoder(key));
        let mut ctx = match previous {
            Some(ctx) => ctx,
            None => self.encoder(level)?,
        };
        let n = ctx.compress2(out, input).map_err(|_| {
            Error::Codec(match self.profile {
                Profile::Block(_) => "Zstd encode",
                Profile::Standard(_) => "Zstandard body encode or capacity",
            })
        })?;
        if let Some(mut state) = self.reuse.lock() {
            state.keep_encoder(key, ctx);
        }
        Ok(n)
    }
    pub(crate) fn decode(&self, body: &[u8], out: &mut [u8]) -> Result<usize> {
        let previous = self
            .reuse
            .lock()
            .and_then(|mut state| state.decoder(self.profile));
        let mut ctx = match previous {
            Some(ctx) => ctx,
            None => self.decoder()?,
        };
        let n = ctx.decompress(out, body).map_err(|_| {
            Error::Codec(match self.profile {
                Profile::Block(_) => "Zstd decode",
                Profile::Standard(_) => "Zstandard body decode",
            })
        })?;
        if n != out.len() {
            return Err(match self.profile {
                Profile::Standard(_) => Error::Integrity,
                Profile::Block(_) => Error::Invalid("decoded size"),
            });
        }
        if let Some(mut state) = self.reuse.lock() {
            state.keep_decoder(self.profile, ctx);
        }
        Ok(n)
    }
}
