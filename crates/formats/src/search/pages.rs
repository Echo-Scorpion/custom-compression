use crate::{Error, FormatLimits, GeneratedView, Result};
use custom_compression::library::{Fidelity, ViewKind, ViewSpec};

pub(super) const REQUEST: &[u8] = b"plain-page-text-v1";

/// One independently approved page. Page numbers start at one and may skip
/// pages that do not belong in this view.
#[derive(Clone, Copy, Debug)]
pub struct Page<'a> {
    pub number: u32,
    pub text: &'a str,
}

fn validate(page: Page<'_>, previous: u32) -> Result<()> {
    if page.number <= previous
        || page.text.trim().is_empty()
        || page
            .text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(Error::Invalid("approved page text"));
    }
    Ok(())
}

/// Assemble only the supplied UTF-8 text. The producer is responsible for its
/// accuracy, page assignments, permissions and connection to the original.
pub fn page_text<'a>(
    source: &'a [u8],
    pages: &[Page<'_>],
    producer: &[u8],
    limits: FormatLimits,
) -> Result<GeneratedView<'a>> {
    limits.check_input(source)?;
    if pages.is_empty()
        || pages.len() > limits.max_parts
        || pages.len() > u32::MAX as usize
        || producer.is_empty()
        || producer.len() > 4096
    {
        return Err(Error::Invalid("page text settings"));
    }
    let mut size = 8usize;
    let mut previous = 0;
    for &page in pages {
        size = size
            .checked_add(8)
            .and_then(|n| n.checked_add(page.text.len()))
            .filter(|_| page.text.len() <= u32::MAX as usize)
            .ok_or(Error::Limit("page text size"))?;
        limits.check_output(size)?;
        validate(page, previous)?;
        previous = page.number;
    }
    let mut target = Vec::new();
    target
        .try_reserve_exact(size)
        .map_err(|_| Error::Allocation)?;
    target.extend_from_slice(b"PAG1");
    target.extend_from_slice(&(pages.len() as u32).to_le_bytes());
    for page in pages {
        target.extend_from_slice(&page.number.to_le_bytes());
        target.extend_from_slice(&(page.text.len() as u32).to_le_bytes());
        target.extend_from_slice(page.text.as_bytes());
    }
    Ok(GeneratedView {
        source,
        target,
        matches: Vec::new(),
        spec: ViewSpec::new(ViewKind::TEXT, Fidelity::Derived, REQUEST, producer),
        limits,
    })
}

pub(super) fn visit(
    bytes: &[u8],
    max: usize,
    mut accept: impl FnMut(super::Location, &str) -> Result<()>,
) -> Result<()> {
    let mut input = super::Input(bytes);
    if input.take(4)? != b"PAG1" {
        return Err(Error::Invalid("page text header"));
    }
    let count = input.u32_le()? as usize;
    if count == 0 || count > max {
        return Err(Error::Limit("page count"));
    }
    let mut previous = 0;
    for _ in 0..count {
        let number = input.u32_le()?;
        let len = input.u32_le()? as usize;
        let text =
            std::str::from_utf8(input.take(len)?).map_err(|_| Error::Invalid("page text UTF-8"))?;
        validate(Page { number, text }, previous)?;
        previous = number;
        accept(super::Location::Page(number), text)?;
    }
    input.finish()
}
