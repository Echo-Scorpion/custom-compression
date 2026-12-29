use super::atoms::*;
use super::{Offsets, Sample, Track};
use crate::{Error, Result};
use std::ops::Range;

fn identity_matrix(data: &[u8], start: usize) -> Result<()> {
    for (i, expected) in [65536, 0, 0, 0, 65536, 0, 0, 0, 1 << 30]
        .into_iter()
        .enumerate()
    {
        if word(data, start + 4 * i)? != expected {
            return Err(Error::Invalid("unsupported MP4 display transform"));
        }
    }
    Ok(())
}

pub(super) fn clock(a: Atom<'_>) -> Result<(u32, u64)> {
    let pos = match word(a.data, 0)? {
        0 => 12,
        0x01000000 => 20,
        _ => return Err(Error::Invalid("MP4 time version")),
    };
    let rate = if pos == 12 { 20 } else { 32 };
    if &a.header.kind == b"mvhd" {
        if a.data.len() != rate + 80 || word(a.data, rate)? != 65536 {
            return Err(Error::Invalid("MP4 movie header or rate"));
        }
        identity_matrix(a.data, rate + 16)?;
    } else if a.data.len() != rate + 4 {
        return Err(Error::Invalid("MP4 media header"));
    }
    let hz = word(a.data, pos)?;
    if hz == 0 {
        return Err(Error::Invalid("MP4 timescale"));
    }
    let duration = if pos == 12 {
        u64::from(word(a.data, 16)?)
    } else {
        long(a.data, 24)?
    };
    if duration == 0 {
        return Err(Error::Invalid("MP4 zero duration"));
    }
    Ok((hz, duration))
}
fn lead(boxes: &[Atom<'_>], budget: &mut Budget, duration: u64) -> Result<i64> {
    let Some(edts) = optional(boxes, b"edts")? else {
        return Ok(0);
    };
    let list = edts.children(budget, &[b"elst"])?;
    let data = one(&list, b"elst")?.data;
    // One normal-speed edit that removes the codec's lead-in. Reject gaps and reverse edits.
    if word(data, 4)? != 1 {
        return Err(Error::Invalid("multiple MP4 edits"));
    }
    let value = match (word(data, 0)?, data.len()) {
        (0, 20) if u64::from(word(data, 8)?) == duration && word(data, 16)? == 65536 => {
            i64::from(word(data, 12)? as i32)
        }
        (0x01000000, 28) if long(data, 8)? == duration && word(data, 24)? == 65536 => {
            long(data, 16)? as i64
        }
        _ => return Err(Error::Invalid("MP4 edit")),
    };
    if value < 0 {
        return Err(Error::Invalid("empty MP4 edit"));
    }
    Ok(value)
}
fn timing(list: &[Atom<'_>], samples: &mut [Sample], lead: i64) -> Result<()> {
    let times = one(list, b"stts")?.rows(8)?;
    let mut dts = -lead;
    let mut pos = 0;
    for row in times.chunks_exact(8) {
        let n = word(row, 0)? as usize;
        let duration = word(row, 4)?;
        if n == 0 || n > samples.len() - pos || duration == 0 {
            return Err(Error::Invalid("MP4 decode time"));
        }
        for sample in &mut samples[pos..pos + n] {
            sample.pts = dts;
            sample.dts = dts;
            sample.duration = duration;
            dts = dts
                .checked_add(i64::from(duration))
                .ok_or(Error::Limit("MP4 duration"))?;
        }
        pos += n;
    }
    if pos != samples.len() {
        return Err(Error::Invalid("missing decode time"));
    }
    if let Some(offsets) = optional(list, b"ctts")? {
        let version = word(offsets.data, 0)?;
        if !matches!(version, 0 | 0x01000000) {
            return Err(Error::Invalid("MP4 composition version"));
        }
        let mut pos = 0;
        for row in offsets.versioned_rows(8)?.chunks_exact(8) {
            let n = word(row, 0)? as usize;
            let value = word(row, 4)?;
            let offset = if version == 0 {
                i64::from(value)
            } else {
                i64::from(value as i32)
            };
            if n == 0 || n > samples.len() - pos {
                return Err(Error::Invalid("MP4 composition count"));
            }
            for sample in &mut samples[pos..pos + n] {
                sample.pts = sample
                    .dts
                    .checked_add(offset)
                    .ok_or(Error::Limit("MP4 presentation"))?;
            }
            pos += n;
        }
        if pos != samples.len() {
            return Err(Error::Invalid("MP4 composition times"));
        }
    }
    if let Some(sync) = optional(list, b"stss")? {
        let mut last = 0;
        for row in sync.rows(4)?.chunks_exact(4) {
            let current = word(row, 0)? as usize;
            if current <= last || current > samples.len() {
                return Err(Error::Invalid("MP4 sync sample"));
            }
            samples[current - 1].sync = true;
            last = current;
        }
    } else {
        for sample in samples.iter_mut() {
            sample.sync = true;
        }
    }
    if !samples[0].sync {
        return Err(Error::Invalid("first MP4 sync sample"));
    }
    Ok(())
}

fn map_samples(list: &[Atom<'_>], samples: &mut [Sample], media: Range<usize>) -> Result<Offsets> {
    let (atom, width) = match (optional(list, b"stco")?, optional(list, b"co64")?) {
        (Some(b), None) => (b, 4),
        (None, Some(b)) => (b, 8),
        _ => return Err(Error::Invalid("MP4 chunk offsets")),
    };
    let offsets = atom.rows(width)?;
    let count = offsets.len() / width;
    if count > samples.len() {
        return Err(Error::Invalid("MP4 chunk count"));
    }
    let map = one(list, b"stsc")?.rows(12)?;
    let mut last = 0;
    for row in map.chunks_exact(12) {
        let first = word(row, 0)? as usize;
        if first <= last
            || first > count
            || (last == 0 && first != 1)
            || word(row, 4)? == 0
            || word(row, 8)? != 1
        {
            return Err(Error::Invalid("MP4 sample map"));
        }
        last = first;
    }
    let (mut pos, mut used, mut tail) = (0, 0, media.start);
    for (i, chunk) in offsets.chunks_exact(width).enumerate() {
        if pos + 12 < map.len() && word(map, pos + 12)? as usize == i + 1 {
            pos += 12;
        }
        let n = word(map, pos + 4)? as usize;
        if n > samples.len() - used {
            return Err(Error::Invalid("MP4 chunk samples"));
        }
        let mut offset = if width == 4 {
            word(chunk, 0)? as usize
        } else {
            usize::try_from(long(chunk, 0)?).map_err(|_| Error::Limit("MP4 offset"))?
        };
        if offset < tail || offset >= media.end {
            return Err(Error::Invalid("MP4 chunk position"));
        }
        for sample in &mut samples[used..used + n] {
            let size = sample.range.end;
            if size == 0 || size > media.end - offset {
                return Err(Error::Invalid("MP4 packet size"));
            }
            sample.range = offset..offset + size;
            offset += size;
        }
        tail = offset;
        used += n;
    }
    if used != samples.len() {
        return Err(Error::Invalid("missing MP4 sample"));
    }
    Ok(Offsets {
        start: atom.header.payload + 8,
        width,
        count,
    })
}

/// Ranges in the original movie box. The tables have already passed all
/// required size, version, ordering and sample coverage checks.
#[derive(Default)]
pub(super) struct SampleTables {
    pub(super) sizes: Range<usize>,
    pub(super) runs: [Range<usize>; 4],
}

fn sample_tables(list: &[Atom<'_>], budget: &mut Budget) -> Result<SampleTables> {
    budget.charge(std::mem::size_of::<SampleTables>())?;
    let mut fields = SampleTables::default();
    for item in list {
        let Header {
            kind, payload, end, ..
        } = item.header;
        match &kind {
            b"stsz" => fields.sizes = payload + 12..end,
            b"stsc" => fields.runs[0] = payload + 8..end,
            b"stts" => fields.runs[1] = payload + 8..end,
            b"ctts" => fields.runs[2] = payload + 8..end,
            b"stss" => fields.runs[3] = payload + 8..end,
            _ => {}
        }
    }
    Ok(fields)
}

fn sizes(list: &[Atom<'_>], budget: &mut Budget) -> Result<Vec<Sample>> {
    let data = one(list, b"stsz")?.data;
    let fixed = word(data, 4)? as usize;
    let n = word(data, 8)? as usize;
    if word(data, 0)? != 0
        || n == 0
        || n.checked_mul(if fixed == 0 { 4 } else { 0 }) != Some(data.len() - 12)
    {
        return Err(Error::Invalid("MP4 sample sizes"));
    }
    budget.samples = budget
        .samples
        .checked_sub(n)
        .ok_or(Error::Limit("MP4 samples"))?;
    budget.charge(
        n.checked_mul(std::mem::size_of::<Sample>() + 32)
            .ok_or(Error::Limit("sample table"))?,
    )?;
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(n)
        .map_err(|_| Error::Allocation)?;
    for i in 0..n {
        let size = if fixed == 0 {
            word(data, 12 + i * 4)? as usize
        } else {
            fixed
        };
        samples.push(Sample {
            range: 0..size,
            ..Default::default()
        });
    }
    Ok(samples)
}

/// Reject non-local references. Only AVC video and optional ordinary AAC tracks.
fn description(
    list: &[Atom<'_>],
    is_video: bool,
    timescale: u32,
    budget: &mut Budget,
) -> Result<super::Description> {
    let stsd = one(list, b"stsd")?;
    if word(stsd.data, 0)? != 0 || word(stsd.data, 4)? != 1 {
        return Err(Error::Invalid("MP4 descriptions"));
    }
    let entries = super::atoms::list(&stsd.data[8..], stsd.header.payload + 8, budget)?;
    let entry = one(&entries, if is_video { b"avc1" } else { b"mp4a" })?;
    if entries.len() != 1 || short(entry.data, 6)? != 1 {
        return Err(Error::Invalid("MP4 description reference"));
    }
    if is_video {
        let w = short(entry.data, 24)?;
        let h = short(entry.data, 26)?;
        let extra = entry
            .data
            .get(78..)
            .ok_or(Error::Invalid("AVC description"))?;
        let params = super::atoms::list(extra, entry.header.payload + 78, budget)?;
        if w == 0 || h == 0 {
            return Err(Error::Invalid("AVC dimensions"));
        }
        super::packets::configuration(one(&params, b"avcC")?.data)?;
        if let Some(p) = optional(&params, b"pasp")?
            && (p.data.len() != 8 || word(p.data, 0)? == 0 || word(p.data, 0)? != word(p.data, 4)?)
        {
            return Err(Error::Invalid("non-square display pixels"));
        }
        if optional(&params, b"clap")?.is_some() {
            return Err(Error::Invalid("clean aperture"));
        }
        Ok(super::Description::Video((w, h)))
    } else {
        let extra = entry
            .data
            .get(28..)
            .ok_or(Error::Invalid("AAC description"))?;
        let params = super::atoms::list(extra, entry.header.payload + 28, budget)?;
        let cfg = super::aac::config(entry.data, one(&params, b"esds")?.data, timescale)?;
        Ok(super::Description::Audio(cfg))
    }
}

pub(super) fn read(
    a: Atom<'_>,
    media: Range<usize>,
    budget: &mut Budget,
    movie: (u32, u64),
) -> Result<(u32, Track)> {
    let track = a.children(budget, &[b"tkhd", b"edts", b"mdia"])?;
    let header = one(&track, b"tkhd")?.data;
    let flags = word(header, 0)? & 0x00ff_ffff;
    if !matches!(flags, 3 | 7) {
        return Err(Error::Invalid("unsupported MP4 track flags"));
    }
    let (duration, orient) = match header.first() {
        Some(0) if header.len() == 84 => (u64::from(word(header, 20)?), 40),
        Some(1) if header.len() == 96 => (long(header, 28)?, 52),
        _ => return Err(Error::Invalid("MP4 track header")),
    };
    let id = word(header, if header[0] == 0 { 12 } else { 20 })?;
    if duration == 0 || duration > movie.1 {
        return Err(Error::Invalid("MP4 track duration"));
    }
    let lead = lead(&track, budget, duration)?;
    let mdia = one(&track, b"mdia")?.children(budget, &[b"mdhd", b"hdlr", b"minf"])?;
    let (timescale, total) = clock(one(&mdia, b"mdhd")?)?;
    let video = match &get::<4>(one(&mdia, b"hdlr")?.data, 8)? {
        b"vide" => true,
        b"soun" => false,
        _ => return Err(Error::Invalid("MP4 handler")),
    };
    let info = one(&mdia, b"minf")?.children(budget, &[b"vmhd", b"smhd", b"dinf", b"stbl"])?;
    let _ = one(&info, if video { b"vmhd" } else { b"smhd" })?;
    let refs = one(&info, b"dinf")?.children(budget, &[b"dref"])?;
    if one(&refs, b"dref")?.data != b"\0\0\0\0\0\0\0\x01\0\0\0\x0curl \0\0\0\x01" {
        return Err(Error::Invalid("external media reference"));
    }
    let list = one(&info, b"stbl")?.children(
        budget,
        &[
            b"stsd", b"stts", b"ctts", b"stss", b"stsc", b"stsz", b"stco", b"co64", b"sgpd",
            b"sbgp",
        ],
    )?;
    let description = description(&list, video, timescale, budget)?;
    let mut samples = sizes(&list, budget)?;
    let offsets = map_samples(&list, &mut samples, media)?;
    timing(&list, &mut samples, lead)?;
    let sum = samples.iter().map(|s| u64::from(s.duration)).sum::<u64>();
    if total != sum {
        return Err(Error::Invalid("MP4 media duration"));
    }
    let play = if video {
        total
    } else {
        total
            .checked_sub(lead as u64)
            .ok_or(Error::Invalid("audio priming"))?
    };
    if (u128::from(play) * u128::from(movie.0))
        .abs_diff(u128::from(duration) * u128::from(timescale))
        > u128::from(timescale)
    {
        return Err(Error::Invalid("MP4 clock mismatch"));
    }
    if let Some((w, h)) = description.dimensions() {
        identity_matrix(header, orient)?;
        if word(header, orient + 36)? != u32::from(w) << 16
            || word(header, orient + 40)? != u32::from(h) << 16
        {
            return Err(Error::Invalid("unsupported display scale"));
        }
    }
    let mut presentation = Vec::new();
    presentation
        .try_reserve_exact(samples.len())
        .map_err(|_| Error::Allocation)?;
    presentation.extend(0..samples.len());
    presentation.sort_unstable_by_key(|&i| samples[i].pts);
    if video {
        if samples[0].pts != 0 || presentation[0] != 0 {
            return Err(Error::Invalid("MP4 initial PTS"));
        }
        let mut next = 0;
        for &i in &presentation {
            let s = &samples[i];
            if next != s.pts {
                return Err(Error::Invalid("noncontiguous presentation"));
            }
            next = next
                .checked_add(i64::from(s.duration))
                .ok_or(Error::Limit("presentation"))?;
        }
        let mut key = 0;
        for (position, &i) in presentation.iter().enumerate() {
            if samples[i].sync {
                if i != position {
                    return Err(Error::Invalid("open video group"));
                }
                key = i;
            }
            if i < key {
                return Err(Error::Invalid("crossed video group"));
            }
        }
    } else if samples.iter().any(|s| s.pts != s.dts) {
        return Err(Error::Invalid("reordered audio"));
    }
    Ok((
        id,
        Track {
            timescale,
            movie_ticks: duration,
            samples,
            tables: sample_tables(&list, budget)?,
            offsets,
            description,
            presentation,
        },
    ))
}
