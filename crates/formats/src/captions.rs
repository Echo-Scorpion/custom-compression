//! Plain, single-line WebVTT cues. Search runs only over the separately approved caption view.
use crate::{Error, FormatLimits, GeneratedView, Result};
use custom_compression::library::{Fidelity, Revision, VerifiedView, ViewKind, ViewPin, ViewSpec};

#[derive(Clone, Copy, Debug)]
pub struct Cue<'a> {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: &'a str,
}
#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub revision: Revision,
    pub start_ms: u64,
    pub end_ms: u64,
}
pub struct Transcript {
    request: Vec<u8>,
    duration_ms: u64,
    limits: FormatLimits,
}
const HEADER: &str = "WEBVTT\n\n";
fn stamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3600000,
        (ms / 60000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}
fn millis(s: &str) -> Result<u64> {
    if s.len() != 12 || !s.is_ascii() {
        return Err(Error::Invalid("caption time"));
    }
    let part = |s: &str| s.parse::<u64>().map_err(|_| Error::Invalid("caption time"));
    let ms = part(&s[..2])? * 3600000
        + part(&s[3..5])? * 60000
        + part(&s[6..8])? * 1000
        + part(&s[9..])?;
    if stamp(ms) != s {
        return Err(Error::Invalid("caption time"));
    }
    Ok(ms)
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn validate(c: Cue<'_>, previous: u64, end: u64) -> Result<()> {
    if c.start_ms < previous
        || c.end_ms <= c.start_ms
        || c.end_ms > end
        || c.text.len() > 4096
        || c.text.trim().is_empty()
        || c.text.chars().any(char::is_control)
    {
        return Err(Error::Invalid("caption cue"));
    }
    Ok(())
}
impl Transcript {
    pub(crate) fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// Host-provided locale and approved media duration, rounded up to the nearest millisecond.
    pub fn new(language: &str, duration_ms: u64, limits: FormatLimits) -> Result<Self> {
        if duration_ms == 0
            || duration_ms >= 360_000_000
            || language.len() > 64
            || language
                .split('-')
                .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err(Error::Invalid("caption context"));
        }
        let mut request = b"plain-webvtt-v1".to_vec();
        request.extend_from_slice(&duration_ms.to_le_bytes());
        request.extend_from_slice(language.as_bytes());
        Ok(Self {
            request,
            duration_ms,
            limits,
        })
    }
    pub fn render<'a>(
        &self,
        source: &'a [u8],
        items: &[Cue<'_>],
        producer: &[u8],
    ) -> Result<GeneratedView<'a>> {
        self.limits.check_input(source)?;
        if items.is_empty()
            || items.len() > self.limits.max_parts
            || producer.is_empty()
            || producer.len() > 4096
        {
            return Err(Error::Invalid("caption sheet"));
        }
        let mut target = HEADER.as_bytes().to_vec();
        let mut last = 0;
        for &cue in items {
            validate(cue, last, self.duration_ms)?;
            last = cue.end_ms;
            let line = format!(
                "{} --> {}\n{}\n\n",
                stamp(cue.start_ms),
                stamp(cue.end_ms),
                escape(cue.text)
            );
            self.limits
                .check_output(target.len().saturating_add(line.len()))?;
            target
                .try_reserve(line.len())
                .map_err(|_| Error::Allocation)?;
            target.extend_from_slice(line.as_bytes());
        }
        let spec = ViewSpec::new(
            ViewKind::CAPTION,
            Fidelity::Derived,
            &self.request,
            producer,
        );
        Ok(GeneratedView {
            source,
            target,
            matches: Vec::new(),
            spec,
            limits: self.limits,
        })
    }
    pub(crate) fn check_pin(&self, pin: ViewPin) -> Result<()> {
        let spec = ViewSpec::new(ViewKind::CAPTION, Fidelity::Derived, &self.request, b"");
        if pin.spec.kind != spec.kind
            || pin.spec.fidelity != spec.fidelity
            || pin.spec.request != spec.request
        {
            return Err(Error::Integrity);
        }
        Ok(())
    }

    pub(crate) fn visit(
        &self,
        view: &VerifiedView,
        mut accept: impl FnMut(Cue<'_>) -> Result<()>,
    ) -> Result<()> {
        self.check_pin(view.pin())?;
        self.limits.check_input(view.as_ref())?;
        let text =
            std::str::from_utf8(view.as_ref()).map_err(|_| Error::Invalid("caption text"))?;
        let content = text
            .strip_prefix(HEADER)
            .and_then(|s| s.strip_suffix("\n\n"))
            .ok_or(Error::Invalid("caption envelope"))?;
        let mut last = 0;
        for (i, block) in content.split("\n\n").enumerate() {
            if i >= self.limits.max_parts || block.len() > 25_000 {
                return Err(Error::Limit("caption cues"));
            }
            let (times, encoded) = block
                .split_once('\n')
                .ok_or(Error::Invalid("caption cue"))?;
            let (a, b) = times
                .split_once(" --> ")
                .ok_or(Error::Invalid("caption time"))?;
            let value = encoded
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&");
            let cue = Cue {
                start_ms: millis(a)?,
                end_ms: millis(b)?,
                text: &value,
            };
            validate(cue, last, self.duration_ms)?;
            if escape(&value) != encoded {
                return Err(Error::Invalid("caption escapes"));
            }
            last = cue.end_ms;
            accept(cue)?;
        }
        Ok(())
    }

    /// Unicode lowercase substring search without stemming. No text index shared across scopes.
    pub fn search(&self, view: &VerifiedView, term: &str, max_hits: usize) -> Result<Vec<Hit>> {
        let pin = view.pin();
        if term.trim().is_empty() || term.len() > 256 || term.chars().any(char::is_control) {
            return Err(Error::Invalid("search query"));
        }
        let query = term.to_lowercase();
        let mut hits = Vec::new();
        self.visit(view, |cue| {
            if hits.len() < max_hits && cue.text.to_lowercase().contains(&query) {
                hits.try_reserve(1).map_err(|_| Error::Allocation)?;
                hits.push(Hit {
                    revision: pin.source.revision,
                    start_ms: cue.start_ms,
                    end_ms: cue.end_ms,
                });
            }
            Ok(())
        })?;
        Ok(hits)
    }
}
