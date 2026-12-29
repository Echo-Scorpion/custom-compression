use crate::{Error, Result};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

/// Cooperative cancellation shared by all clones, optionally with an absolute deadline.
/// Cannot preempt a currently running system call or codec.
#[derive(Clone, Default, Debug)]
pub struct Control {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
}
impl Control {
    pub fn until(deadline: Instant) -> Self {
        Self {
            deadline: Some(deadline),
            ..Self::default()
        }
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release)
    }
    pub fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if self.deadline.is_some_and(|t| Instant::now() >= t) {
            return Err(Error::Limit("deadline"));
        }
        Ok(())
    }
}

pub(crate) fn write_all(
    out: &mut impl std::io::Write,
    mut data: &[u8],
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    while !data.is_empty() {
        check()?;
        match out.write(data) {
            Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into()),
            Ok(n) => data = data.get(n..).ok_or(Error::Invalid("write count"))?,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    check()
}

pub(crate) fn io_error(err: Error) -> std::io::Error {
    use std::io;
    match err {
        Error::Denied => io::ErrorKind::PermissionDenied.into(),
        Error::Io(e) => e,
        other => io::Error::other(other),
    }
}

pub(crate) fn position(from: std::io::SeekFrom, pos: u64, len: u64) -> std::io::Result<u64> {
    use std::io::SeekFrom;
    match from {
        SeekFrom::Start(p) => Some(p),
        SeekFrom::Current(n) => pos.checked_add_signed(n),
        SeekFrom::End(n) => len.checked_add_signed(n),
    }
    .ok_or_else(|| std::io::ErrorKind::InvalidInput.into())
}
