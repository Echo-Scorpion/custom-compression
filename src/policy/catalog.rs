//! Validation and fallible sorted copies shared by offline planners.
use crate::{Error, Result, planning::Memory};

pub(super) fn check_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 255 {
        return Err(Error::Invalid("set id"));
    }
    Ok(())
}

pub(super) fn sorted_unique<'id, T: Copy>(
    memory: &mut Memory,
    input: &[T],
    id: impl Fn(&T) -> &'id str,
    duplicate: &'static str,
) -> Result<Vec<T>> {
    let mut ordered = memory.vector(input.len())?;
    ordered.extend_from_slice(input);
    ordered.sort_unstable_by_key(&id);
    if ordered.windows(2).any(|pair| id(&pair[0]) == id(&pair[1])) {
        return Err(Error::Invalid(duplicate));
    }
    Ok(ordered)
}
