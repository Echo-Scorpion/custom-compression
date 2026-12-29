use super::{FRONT, TAIL, inspect};
use compression_formats::video::{FileMovie, MovieLimits};
use custom_compression::{Control, Error, Identity};
use std::io::Cursor;
use std::io::{self, Read, Seek, SeekFrom, Write};

struct Switching {
    bytes: Cursor<Vec<u8>>,
    second: Option<&'static [u8]>,
    started: bool,
}
impl Seek for Switching {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if pos == SeekFrom::Start(0) {
            if self.started
                && let Some(data) = self.second.take()
            {
                *self.bytes.get_mut() = data.to_vec();
            }
            self.started = true;
        }
        self.bytes.seek(pos)
    }
}
impl Read for Switching {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        self.bytes.read(dst)
    }
}
#[test]
fn inspection_must_describe_the_exact_bytes_in_the_sequential_pass() {
    let mut other = TAIL.to_vec();
    // Trailing opaque user data. Both movies are independently valid.
    *other.last_mut().unwrap() ^= 1;
    inspect(&other, MovieLimits::default()).unwrap();
    let mut src = Switching {
        bytes: Cursor::new(other),
        second: Some(TAIL),
        started: false,
    };
    let mut staging = Vec::new();
    let result = FileMovie::stage(
        &mut src,
        Identity::of(TAIL),
        MovieLimits::default(),
        &Control::default(),
        &mut staging,
    );
    assert!(src.second.is_none());
    assert_eq!(staging.len(), FRONT.len());
    assert_ne!(staging, FRONT);
    assert!(matches!(result, Err(Error::Integrity)));
    // The second pass sees the wrong header, or a shorter file.
    for replacement in [FRONT, &TAIL[..TAIL.len() - 1]] {
        let mut src = Switching {
            bytes: Cursor::new(TAIL.to_vec()),
            second: Some(replacement),
            started: false,
        };
        assert!(
            FileMovie::open(
                &mut src,
                Identity::of(TAIL),
                MovieLimits::default(),
                &Control::default()
            )
            .is_err()
        );
    }
    // Changing a sample without touching a header must fail the trusted identity.
    let mut changed = TAIL.to_vec();
    changed[810] ^= 1;
    let open = |source: &[u8]| {
        FileMovie::open(
            &mut Cursor::new(source),
            Identity::of(TAIL),
            MovieLimits::default(),
            &Control::default(),
        )
    };
    assert!(matches!(open(&changed), Err(Error::Integrity)));
    changed.extend([1]);
    assert!(matches!(open(&changed), Err(Error::Integrity)));
}

struct Choppy {
    file: Cursor<Vec<u8>>,
    calls: u64,
    max_step: usize,
    fail: Option<io::ErrorKind>,
    stop: Option<Control>,
}
impl Choppy {
    fn new(data: &[u8]) -> Self {
        Self {
            file: Cursor::new(data.to_vec()),
            calls: 0,
            max_step: 0,
            fail: None,
            stop: None,
        }
    }
    fn step(&mut self, len: usize) -> io::Result<usize> {
        self.calls += 1;
        self.max_step = self.max_step.max(len);
        if self.calls == 1 || self.calls.is_multiple_of(31) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.calls >= 100 {
            if let Some(c) = &self.stop {
                c.cancel();
            }
            if let Some(kind) = self.fail {
                return Err(kind.into());
            }
        }
        Ok(len.min(7))
    }
}
impl Read for Choppy {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let n = self.step(bytes.len())?;
        self.file.read(&mut bytes[..n])
    }
}
impl Seek for Choppy {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.step(0)?;
        self.file.seek(pos)
    }
}
impl Write for Choppy {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.step(bytes.len())?;
        self.file.write(&bytes[..n])
    }
    fn flush(&mut self) -> io::Result<()> {
        self.step(0)?;
        Ok(())
    }
}
#[test]
fn retries_short_calls_and_limits_every_io_attempt() {
    let mut src = Choppy::new(TAIL);
    let mut dst = Choppy::new(&[]);
    let limits = MovieLimits {
        step_bytes: 103,
        ..Default::default()
    };
    let report = FileMovie::stage(
        &mut src,
        Identity::of(TAIL),
        limits,
        &Control::default(),
        &mut dst,
    )
    .unwrap()
    .stats();
    assert_eq!(dst.file.get_ref(), FRONT);
    assert_eq!(src.max_step, 103);
    assert_eq!(dst.max_step, 103);
    assert_eq!(src.calls + dst.calls, report.operations);
    assert_eq!(report.output_bytes, FRONT.len() as u64);
    let mut src = Choppy::new(TAIL);
    src.fail = Some(io::ErrorKind::Interrupted);
    let limits = MovieLimits {
        max_operations: 137,
        ..limits
    };
    assert!(matches!(
        FileMovie::open(&mut src, Identity::of(TAIL), limits, &Control::default()),
        Err(Error::Limit(_))
    ));
    assert_eq!(src.calls, 137);
}

#[test]
fn interrupted_delivery_and_expired_time_never_return_a_completed_plan() {
    let run = |src: &mut Choppy, ctl: &Control, out: &mut Choppy| {
        FileMovie::stage(src, Identity::of(TAIL), MovieLimits::default(), ctl, out)
    };
    let mut src = Choppy::new(TAIL);
    let mut dst = Choppy::new(&[]);
    let expired = Control::until(std::time::Instant::now());
    assert!(matches!(
        run(&mut src, &expired, &mut dst),
        Err(Error::Limit(_))
    ));
    assert_eq!(src.calls + dst.calls, 0);
    for on_read in [false, true] {
        let mut src = Choppy::new(TAIL);
        let mut dst = Choppy::new(&[]);
        let ctl = Control::default();
        if on_read {
            src.stop = Some(ctl.clone());
        } else {
            dst.stop = Some(ctl.clone());
        }
        assert!(matches!(
            run(&mut src, &ctl, &mut dst),
            Err(Error::Cancelled)
        ));
        assert_eq!(if on_read { src.calls } else { dst.calls }, 100);
        let mut src = Choppy::new(TAIL);
        let mut dst = Choppy::new(&[]);
        let target = if on_read { &mut src } else { &mut dst };
        target.fail = Some(io::ErrorKind::BrokenPipe);
        assert!(matches!(
            run(&mut src, &Control::default(), &mut dst),
            Err(Error::Io(_))
        ));
    }
}

struct RejectFlush;
impl Write for RejectFlush {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}
#[test]
fn a_flush_failure_invalidates_the_entire_result() {
    let staged = FileMovie::stage(
        &mut Cursor::new(FRONT),
        Identity::of(FRONT),
        MovieLimits::default(),
        &Control::default(),
        &mut RejectFlush,
    );
    assert!(matches!(staged, Err(Error::Io(_))));
}

enum Fault {
    Read,
    Seek,
    ZeroWrite,
    Write,
}
struct Broken {
    input: Cursor<&'static [u8]>,
    fault: Fault,
}
impl Read for Broken {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if matches!(self.fault, Fault::Read) {
            return Ok(dst.len() + 1);
        }
        self.input.read(dst)
    }
}
impl Seek for Broken {
    fn seek(&mut self, point: SeekFrom) -> io::Result<u64> {
        if matches!(self.fault, Fault::Seek) && matches!(point, SeekFrom::Start(_)) {
            return Ok(u64::MAX);
        }
        self.input.seek(point)
    }
}
impl Write for Broken {
    fn write(&mut self, src: &[u8]) -> io::Result<usize> {
        Ok(if matches!(self.fault, Fault::ZeroWrite) {
            0
        } else {
            src.len() + 1
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
#[test]
fn reject_invalid_io_counts_seek_positions_and_zero_progress() {
    for fault in [Fault::Read, Fault::Seek, Fault::Write, Fault::ZeroWrite] {
        let on_input = matches!(fault, Fault::Read | Fault::Seek);
        let mut broken = Broken {
            input: Cursor::new(TAIL),
            fault,
        };
        let id = Identity::of(TAIL);
        let limits = MovieLimits::default();
        let ctl = Control::default();
        let result = if on_input {
            FileMovie::open(&mut broken, id, limits, &ctl)
        } else {
            FileMovie::stage(&mut Cursor::new(TAIL), id, limits, &ctl, &mut broken)
        };
        assert!(matches!(result, Err(Error::Invalid(_) | Error::Io(_))));
    }
}
