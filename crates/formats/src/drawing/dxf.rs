//! Only simple ASCII exports with a single independent ENTITIES section.
use super::*;
struct Groups<'a> {
    text: &'a str,
    pos: usize,
}
struct Group<'a> {
    start: usize,
    code: u16,
    value: &'a str,
}

impl<'a> Groups<'a> {
    fn line(&mut self) -> Result<&'a str> {
        let rest = &self.text[self.pos..];
        let n = rest.find('\n').unwrap_or(rest.len());
        if rest.is_empty() || n > 256 {
            return Err(Error::Invalid("DXF line"));
        }
        self.pos += n + usize::from(n != rest.len());
        let s = rest[..n]
            .strip_suffix('\r')
            .unwrap_or(&rest[..n])
            .trim_matches(' ');
        if s.is_empty() || s.bytes().any(|c| c.is_ascii_control()) {
            return Err(Error::Invalid("DXF characters"));
        }
        Ok(s)
    }
    fn next(&mut self) -> Result<Group<'a>> {
        let start = self.pos;
        let code = self
            .line()?
            .parse::<u16>()
            .map_err(|_| Error::Invalid("DXF code"))?;
        Ok(Group {
            start,
            code,
            value: self.line()?,
        })
    }
    fn expect(&mut self, code: u16, value: &str) -> Result<()> {
        let g = self.next()?;
        if g.code != code || g.value != value {
            return Err(Error::Invalid("DXF section"));
        }
        Ok(())
    }
}
struct Entity<'a> {
    layer: &'a str,
    bytes: Range<usize>,
}

fn entity<'a>(kind: Group<'a>, src: &mut Groups<'a>) -> Result<(Entity<'a>, Group<'a>)> {
    if kind.code != 0 {
        return Err(Error::Invalid("DXF entity"));
    }
    let required: &[u16] = match kind.value {
        "LINE" => &[10, 20, 11, 21],
        "CIRCLE" => &[10, 20, 40],
        "ARC" => &[10, 20, 40, 50, 51],
        "POINT" => &[10, 20],
        _ => return Err(Error::Invalid("unsupported DXF entity")),
    };
    let mut layer = None;
    let mut seen = 0u64;
    let next = loop {
        let g = src.next()?;
        if g.code == 0 {
            break g;
        }
        if g.code == 8 {
            if !g
                .value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" _.$-".contains(&b))
                || layer.replace(g.value).is_some()
            {
                return Err(Error::Invalid("DXF layer"));
            }
        } else {
            if !(required.contains(&g.code)
                || g.code == 30
                || (kind.value == "LINE" && g.code == 31))
                || seen & (1u64 << g.code) != 0
            {
                return Err(Error::Invalid("DXF field"));
            }
            seen |= 1u64 << g.code;
            let v = g
                .value
                .parse::<f64>()
                .map_err(|_| Error::Invalid("DXF number"))?;
            if !v.is_finite() || v.abs() > 1e12 || (g.code == 40 && v <= 0.) {
                return Err(Error::Invalid("DXF coordinate"));
            }
        }
    };
    if !required.iter().all(|code| seen & (1u64 << code) != 0) {
        return Err(Error::Invalid("missing DXF field"));
    }
    Ok((
        Entity {
            layer: layer.ok_or(Error::Invalid("missing DXF layer"))?,
            bytes: kind.start..next.start,
        },
        next,
    ))
}

/// Exact source ranges for a strict subset. No block references or executable attachments.
pub struct Dxf<'a> {
    source: &'a [u8],
    entities: Vec<Entity<'a>>,
    limits: FormatLimits,
}
impl<'a> Dxf<'a> {
    pub fn open(source: &'a [u8], limits: FormatLimits) -> Result<Self> {
        limits.check_input(source)?;
        if !source.is_ascii() {
            return Err(Error::Invalid("DXF character set"));
        }
        let mut src = Groups {
            text: std::str::from_utf8(source).map_err(|_| Error::Invalid("DXF text"))?,
            pos: 0,
        };
        src.expect(0, "SECTION")?;
        src.expect(2, "ENTITIES")?;
        let mut first = src.next()?;
        let mut entities = Vec::new();
        while first.code != 0 || first.value != "ENDSEC" {
            if entities.len() >= limits.max_parts {
                return Err(Error::Limit("DXF entity count"));
            }
            let (e, next) = entity(first, &mut src)?;
            entities.try_reserve(1).map_err(|_| Error::Allocation)?;
            entities.push(e);
            first = next;
        }
        src.expect(0, "EOF")?;
        if src.pos != source.len() || entities.is_empty() {
            return Err(Error::Invalid("DXF end"));
        }
        Ok(Self {
            source,
            entities,
            limits,
        })
    }
    pub fn count(&self) -> usize {
        self.entities.len()
    }
    pub fn boundaries(&self, group: usize, block: usize) -> Result<Vec<u64>> {
        if group == 0 {
            return Err(Error::Invalid("DXF group"));
        }
        let starts = self.entities.iter().step_by(group).map(|e| e.bytes.start);
        let last = self.entities.last().unwrap().bytes.end;
        boundaries(
            self.source.len(),
            starts.chain([last]),
            block,
            self.limits.max_parts,
        )
    }
    /// Exact layer name. Preserve selected records in source order, including number spelling.
    pub fn layer(&self, name: &str) -> Result<DrawingView<'a>> {
        let mut matches: Vec<Shared> = Vec::new();
        let mut target = Vec::new();
        let mut append = |span: Range<usize>| -> Result<()> {
            let start = span.start;
            let n = span.len();
            self.limits.check_output(target.len() + n)?;
            if let Some(last) = matches.last_mut()
                && last.source + last.len == start
            {
                last.len += n;
            } else {
                if matches.len() >= self.limits.max_parts {
                    return Err(Error::Limit("layer pieces"));
                }
                matches.try_reserve(1).map_err(|_| Error::Allocation)?;
                matches.push(Shared {
                    source: start,
                    target: target.len(),
                    len: n,
                });
            }
            target.try_reserve(n).map_err(|_| Error::Allocation)?;
            target.extend_from_slice(&self.source[span]);
            Ok(())
        };
        append(0..self.entities[0].bytes.start)?;
        let mut found = false;
        for e in &self.entities {
            if e.layer == name {
                found = true;
                append(e.bytes.clone())?;
            }
        }
        if !found {
            return Err(Error::Missing);
        }
        append(self.entities.last().unwrap().bytes.end..self.source.len())?;
        let spec = ViewSpec::new(
            ViewKind::DRAWING,
            Fidelity::Derived,
            name.as_bytes(),
            b"dxf-layer-v1",
        );
        Ok(DrawingView {
            source: self.source,
            target,
            matches,
            spec,
            limits: self.limits,
        })
    }
}
