//! Verify everything used to construct the plan in the same sequential
//! pass that checks the original identity and emits private staging bytes.
use super::super::Packets;
use super::{Catalog, Io, Track, catalog};
use crate::{Error, Result};
use custom_compression::Identity;
use sha2::{Digest as _, Sha256};
use std::io::{Read, Seek, Write};

struct Playback<'a, W> {
    out: &'a mut W,
    changed: Option<Sha256>,
}
impl<W: Write> Playback<'_, W> {
    fn emit(&mut self, io: &mut Io<'_>, data: &[u8]) -> Result<()> {
        io.write(self.out, data)?;
        if let Some(hash) = self.changed.as_mut() {
            hash.update(data);
        }
        Ok(())
    }
}

impl Catalog {
    pub(super) fn scan(
        &self,
        io: &mut Io<'_>,
        src: &mut (impl Read + Seek),
        out: &mut impl Write,
        expected: Identity,
        video: &Track,
        buffer: &mut [u8],
    ) -> Result<Identity> {
        io.at(src, 0)?;
        let layout = &self.layout;
        let moving = layout.moov.start > layout.mdat.start;
        let mut playback = Playback {
            out,
            changed: moving.then(Sha256::new),
        };
        let mut source = Sha256::new();
        let mut metadata = Sha256::new();
        let mut packets =
            Packets::new(&video.samples, layout.mdat.payload, io.limits.max_nal_units);
        let mut raw = [0; 16];
        for &item in &self.headers {
            let header = catalog::header(io, src, &mut raw, item.start, expected.len as usize)?;
            if item != header {
                return Err(Error::Integrity);
            }
            let is_movie = item == layout.moov;
            let copy = !is_movie || !moving;
            let head = &raw[..item.width()];
            source.update(head);
            if is_movie {
                metadata.update(head);
            }
            if copy {
                playback.emit(io, head)?;
            }
            let mut left = item.end - item.payload;
            while left > 0 {
                let n = left.min(buffer.len());
                let part = &mut buffer[..n];
                io.read(src, part)?;
                source.update(&*part);
                if is_movie {
                    metadata.update(&*part);
                }
                if item == layout.mdat {
                    packets.push(part)?;
                }
                if copy {
                    playback.emit(io, part)?;
                }
                left -= n;
            }
            if moving && item == layout.ftyp {
                for part in self.movie.chunks(io.limits.step_bytes) {
                    playback.emit(io, part)?;
                }
            }
        }
        io.stats.nal_units = packets.finish()?;
        io.length(src, expected.len)?;
        if io.stats.output_bytes != expected.len
            || <[u8; 32]>::from(source.finalize()) != expected.digest
            || <[u8; 32]>::from(metadata.finalize()) != self.original_movie
        {
            return Err(Error::Integrity);
        }
        io.finish(playback.out)?;
        Ok(Identity {
            len: expected.len,
            digest: playback
                .changed
                .map_or(expected.digest, |h| h.finalize().into()),
        })
    }
}
