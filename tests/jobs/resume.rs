use super::*;
use std::io::{self, Read, Seek, SeekFrom};

struct Remote<'a> {
    reader: Cursor<&'a [u8]>,
    limit: usize,
    calls: Vec<(u64, usize)>,
}
impl<'a> Remote<'a> {
    fn new(data: &'a [u8], limit: usize) -> Self {
        Self {
            reader: Cursor::new(data),
            limit,
            calls: vec![],
        }
    }
    fn transferred(&self) -> u64 {
        self.calls.iter().map(|&(_, n)| n as u64).sum()
    }
}
impl Read for Remote<'_> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        assert!(dst.len() <= self.limit);
        let pos = self.reader.position();
        let len = self.reader.read(dst)?;
        self.calls.push((pos, len));
        Ok(len)
    }
}
impl Seek for Remote<'_> {
    fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
        self.reader.seek(at)
    }
}

#[test]
fn interrupted_prefix_resumes_at_a_verified_frame_boundary() {
    let (pack, receipt) = pack_one();
    let partial_end = 4 + 65 + 2;
    let mut stage = Cursor::new(pack[..partial_end].to_vec());
    let mut src = Remote::new(&pack, 17);
    let report = Engine::default()
        .resume_job_to_staging(&mut src, receipt.root, gate(), &mut stage, 17)
        .unwrap();
    assert_eq!(stage.into_inner(), pack);
    assert_eq!(report.receipt, receipt);
    assert_eq!(report.catalog_bytes, receipt.stored_len - 130);
    assert_eq!((report.reused_blocks, report.reused_bytes), (1, 65));
    assert_eq!(report.fetched_bytes, 65);
    assert_eq!(report.inspected_bytes, 65);
    assert_eq!(report.written_bytes, receipt.stored_len - 65);
    assert_eq!(report.verified_bytes, receipt.stored_len);
    assert_eq!(src.transferred(), receipt.stored_len - 65);
    assert!(
        src.calls
            .iter()
            .all(|&(at, len)| at + (len as u64) <= 4 || at >= 69)
    );
}

#[test]
fn partial_download_reuses_only_bytes_present_at_the_right_offsets() {
    let (pack, receipt) = pack_one();
    let engine = Engine::default();
    for (length, damage, expected) in [
        (0, None, 0),
        (4, None, 0),
        (68, None, 0),
        (69, None, 1),
        (133, None, 1),
        (134, None, 2),
        (pack.len(), None, 2),
        (pack.len(), Some(4), 1),
        (pack.len(), Some(69), 1),
        (pack.len(), Some(1), 2),
        (pack.len(), Some(200), 2),
    ] {
        let mut saved = pack[..length].to_vec();
        if let Some(i) = damage {
            saved[i] ^= 7;
        }
        let mut stage = Cursor::new(saved);
        let mut source = Remote::new(&pack, 512);
        let result = engine
            .resume_job_to_staging(&mut source, receipt.root, gate(), &mut stage, 512)
            .unwrap();
        assert_eq!(result.reused_blocks, expected);
        assert_eq!(result.reused_bytes, u64::from(expected) * 65);
        assert_eq!(result.catalog_bytes + 130, receipt.stored_len);
        assert_eq!(result.fetched_bytes + result.reused_bytes, 130);
        assert_eq!(source.transferred(), result.written_bytes);
        assert_eq!(pack, stage.into_inner());
    }
    let mut swapped = pack.clone();
    swapped[4..134].rotate_left(65);
    let mut stage = Cursor::new(swapped);
    let result = engine
        .resume_job_to_staging(Cursor::new(&pack), receipt.root, gate(), &mut stage, 2048)
        .unwrap();
    assert_eq!((result.reused_bytes, result.inspected_bytes), (0, 130));
    assert_eq!(stage.into_inner(), pack);
}

#[test]
fn resume_rejects_oversize_before_writing_and_never_reports_bad_recovery() {
    use custom_compression::Limits;
    let (pack, receipt) = pack_one();
    let limits = Limits::default();
    for (opts, request) in [
        (limits, 0),
        (
            Limits {
                max_range_bytes: 7,
                ..limits
            },
            8,
        ),
        (
            Limits {
                max_working_bytes: 7,
                ..limits
            },
            8,
        ),
        (
            Limits {
                max_stored_bytes: receipt.stored_len - 1,
                ..limits
            },
            8,
        ),
        (
            Limits {
                max_manifest_bytes: 10,
                ..limits
            },
            8,
        ),
    ] {
        let mut stage = Cursor::new(b"test".to_vec());
        let res = Engine::new(opts).resume_job_to_staging(
            Cursor::new(&pack),
            receipt.root,
            gate(),
            &mut stage,
            request,
        );
        assert!(res.is_err());
        assert_eq!(stage.into_inner(), b"test");
    }
    let engine = Engine::default();
    let mut trailing = pack.clone();
    trailing.push(3);
    let mut stage = Cursor::new(trailing.clone());
    assert!(
        engine
            .resume_job_to_staging(Cursor::new(&pack), receipt.root, gate(), &mut stage, 130)
            .is_err()
    );
    assert_eq!(stage.into_inner(), trailing);
    for pos in [0, 4, 70, 134, pack.len() - 1] {
        let mut broken = pack.clone();
        broken[pos] ^= 1;
        let mut stage = Cursor::new(vec![]);
        assert!(
            engine
                .resume_job_to_staging(Cursor::new(broken), receipt.root, gate(), &mut stage, 130)
                .is_err()
        );
    }
    let mut stage = Cursor::new(vec![]);
    assert!(
        engine
            .resume_job_to_staging(Cursor::new(&pack), [0; 32], gate(), &mut stage, 130)
            .is_err()
    );
    assert!(stage.into_inner().is_empty());
}

#[test]
fn an_empty_approved_result_still_requires_a_valid_complete_catalog() {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(R, io::empty(), Retention::default(), &allow)
        .unwrap()
        .pin;
    let mut pack = Vec::new();
    let receipt = lib
        .export_to_staging(JOB, &[Selection::Original(pin)], raw(), gate(), &mut pack)
        .unwrap();
    let mut stage = Cursor::new(Vec::new());
    let report = Engine::default()
        .resume_job_to_staging(Cursor::new(&pack), receipt.root, gate(), &mut stage, 1)
        .unwrap();
    assert_eq!(report.catalog_bytes, receipt.stored_len);
    assert_eq!(
        report.fetched_bytes + report.inspected_bytes + report.reused_bytes,
        0
    );
    assert_eq!(report.verified_bytes, receipt.stored_len);
    assert_eq!(stage.into_inner(), pack);
}

struct Scratch<'a> {
    bytes: Cursor<Vec<u8>>,
    left: usize,
    after_flush: Option<&'a dyn Fn()>,
    corrupt_on_flush: bool,
}

impl Scratch<'_> {
    fn fresh(left: usize) -> Self {
        Self {
            bytes: Cursor::new(Vec::new()),
            left,
            after_flush: None,
            corrupt_on_flush: false,
        }
    }
}
impl Read for Scratch<'_> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let cap = dst.len().min(7);
        self.bytes.read(&mut dst[..cap])
    }
}
impl Seek for Scratch<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.bytes.seek(pos)
    }
}
impl io::Write for Scratch<'_> {
    fn write(&mut self, src: &[u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        let n = self.bytes.write(&src[..src.len().min(self.left).min(11)])?;
        self.left -= n;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.corrupt_on_flush {
            self.bytes.get_mut()[66] ^= 3;
        }
        if let Some(callback) = self.after_flush {
            callback();
        }
        Ok(())
    }
}

#[test]
fn a_failed_write_resumes_in_a_new_engine_but_silent_corruption_prevents_success() {
    let (pack, receipt) = pack_one();
    let mut stage = Scratch::fresh(84);
    let result = Engine::default().resume_job_to_staging(
        Cursor::new(&pack),
        receipt.root,
        gate(),
        &mut stage,
        90,
    );
    assert!(result.is_err());
    assert_eq!(stage.bytes.get_ref(), &pack[..84]);
    stage.left = usize::MAX;
    let report = Engine::default()
        .resume_job_to_staging(Cursor::new(&pack), receipt.root, gate(), &mut stage, 90)
        .unwrap();
    assert_eq!(report.reused_bytes, 65);
    assert_eq!(stage.bytes.get_ref(), &pack);
    stage.corrupt_on_flush = true;
    assert!(
        Engine::default()
            .resume_job_to_staging(Cursor::new(&pack), receipt.root, gate(), &mut stage, 90)
            .is_err()
    );
    stage.corrupt_on_flush = false;
    assert_eq!(
        Engine::default()
            .resume_job_to_staging(Cursor::new(&pack), receipt.root, gate(), &mut stage, 90)
            .unwrap()
            .reused_bytes,
        65
    );
    assert_eq!(stage.bytes.into_inner(), pack);
}

#[test]
fn complete_stage_still_requires_live_rights_before_and_after_flush() {
    use custom_compression::{Control, Error};
    #[derive(PartialEq, Copy, Clone)]
    enum Change {
        Expire,
        Withdraw,
        Supersede,
        Cancel,
    }
    let (pack, receipt) = pack_one();
    for cause in [
        Change::Expire,
        Change::Withdraw,
        Change::Supersede,
        Change::Cancel,
    ] {
        let control = Control::default();
        let engine = Engine::default().with_control(control.clone());
        let changed = Cell::new(false);
        let status = |job| {
            (job == JOB).then_some(Current {
                now: if cause == Change::Expire && changed.get() {
                    JOB.expires
                } else {
                    JOB.issued
                },
                generation: JOB.generation + u64::from(cause == Change::Supersede && changed.get()),
            })
        };
        let check = |r, a| {
            r == R
                && a == Access::OfflineOriginal { job: JOB.id }
                && !(cause == Change::Withdraw && changed.get())
        };
        let rights = JobGate {
            current: &status,
            authorize: &check,
        };
        let update = || {
            changed.set(true);
            if cause == Change::Cancel {
                control.cancel();
            }
        };
        let mut stage = Scratch::fresh(usize::MAX);
        stage.bytes = Cursor::new(pack.clone());
        stage.after_flush = Some(&update);
        for _ in 0..2 {
            let outcome = engine.resume_job_to_staging(
                Cursor::new(&pack),
                receipt.root,
                rights,
                &mut stage,
                130,
            );
            if cause == Change::Cancel {
                assert!(matches!(outcome, Err(Error::Cancelled)));
            } else {
                assert!(matches!(outcome, Err(Error::Denied)));
            }
            assert!(changed.get());
            assert_eq!(stage.bytes.get_ref(), &pack);
            assert_eq!(stage.left, usize::MAX - (pack.len() - 130));
        }
    }
}

#[test]
fn an_interrupted_remote_read_cannot_pull_more_bytes_after_withdrawal() {
    use custom_compression::Error;
    struct ShortReads<'a> {
        source: Cursor<Vec<u8>>,
        enabled: &'a Cell<bool>,
        delivered: usize,
    }
    impl Read for ShortReads<'_> {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            assert!(self.enabled.get());
            let pos = self.source.position();
            if (4..134).contains(&pos) {
                if self.delivered == 0 {
                    self.delivered += 1;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                self.delivered += 1;
                if self.delivered == 9 {
                    self.enabled.set(false);
                }
            }
            let cap = dst.len().min(3);
            self.source.read(&mut dst[..cap])
        }
    }
    impl Seek for ShortReads<'_> {
        fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
            self.source.seek(at)
        }
    }
    let (pack, receipt) = pack_one();
    let enabled = Cell::new(true);
    let mut src = ShortReads {
        source: Cursor::new(pack),
        enabled: &enabled,
        delivered: 0,
    };
    let actual = JobGate {
        current: &current,
        authorize: &|_, _| enabled.get(),
    };
    let mut stage = Cursor::new(vec![]);
    let error = Engine::default()
        .resume_job_to_staging(&mut src, receipt.root, actual, &mut stage, 65)
        .unwrap_err();
    assert!(matches!(error, Error::Denied));
    // Seven reads of three bytes were authorized. The last read revoked
    // permission and none of those final three bytes enter private staging.
    assert_eq!(stage.into_inner(), &src.source.get_ref()[..4 + 7 * 3]);
    assert_eq!(src.delivered, 9);
}

#[test]
fn missing_neighbors_share_requests_without_refetching_verified_islands() {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(
            R,
            &b"abcdeABCDE12345ABCDE67890-----"[..],
            Retention::default(),
            &allow,
        )
        .unwrap()
        .pin;
    let mut packed = vec![];
    let receipt = lib
        .export_to_staging(JOB, &[Selection::Original(pin)], raw(), gate(), &mut packed)
        .unwrap();
    assert_eq!((receipt.blocks, receipt.references), (5, 6));
    let mut partial = packed.clone();
    for n in [0, 1, 3, 4] {
        partial[4 + n * 65 + 56] ^= 1;
    }
    let mut stage = Cursor::new(partial);
    let mut remote = Remote::new(&packed, 160);
    let report = Engine::default()
        .resume_job_to_staging(&mut remote, receipt.root, gate(), &mut stage, 160)
        .unwrap();
    let reads: Vec<_> = remote
        .calls
        .into_iter()
        .filter(|(at, _)| (4..329).contains(at))
        .collect();
    assert_eq!(reads, [(4, 130), (199, 130)]);
    assert_eq!((report.reused_blocks, report.inspected_bytes), (1, 325));
    assert_eq!(report.verified_bytes, receipt.stored_len + 65);
    assert_eq!(stage.into_inner(), packed);
}

#[test]
fn adjacent_frames_for_distinct_grants_are_requested_separately() {
    let (mut lib, first) = setup();
    let second = lib
        .retain(
            Revision {
                item: R.item + 1,
                ..R
            },
            &b"charttones"[..],
            Retention::default(),
            &allow,
        )
        .unwrap()
        .pin;
    let mut packed = vec![];
    let chosen = [Selection::Original(first), Selection::Original(second)];
    let receipt = lib
        .export_to_staging(JOB, &chosen, raw(), gate(), &mut packed)
        .unwrap();
    assert_eq!(
        (receipt.entries, receipt.blocks, receipt.references),
        (2, 3, 5)
    );
    let mut remote = Remote::new(&packed, 1024);
    let mut stage = Cursor::new(vec![]);
    let engine = Engine::default();
    let single = JobGate {
        current: &current,
        authorize: &|r, _| r == R,
    };
    assert!(matches!(
        engine.resume_job_to_staging(&mut remote, receipt.root, single, &mut stage, 1024),
        Err(custom_compression::Error::Denied)
    ));
    assert!(stage.get_ref().is_empty());
    assert!(!remote.calls.iter().any(|(at, _)| (4..199).contains(at)));
    remote.calls.clear();
    let result = engine
        .resume_job_to_staging(&mut remote, receipt.root, gate(), &mut stage, 1024)
        .unwrap();
    let ranges: Vec<_> = remote
        .calls
        .into_iter()
        .filter(|(at, _)| (4..199).contains(at))
        .collect();
    assert_eq!(ranges, [(4, 130), (134, 65)]);
    assert_eq!(result.verified_bytes, receipt.stored_len + 65);
    assert_eq!(stage.into_inner(), packed);
}

#[test]
fn a_disconnect_inside_a_coalesced_request_keeps_already_received_frames_for_retry() {
    struct Lost<'a>(Cursor<&'a [u8]>);
    impl Read for Lost<'_> {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            match self.0.position() {
                4 => self.0.read(&mut dst[..65]),
                69 => Err(io::ErrorKind::ConnectionReset.into()),
                _ => self.0.read(dst),
            }
        }
    }
    impl Seek for Lost<'_> {
        fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
            self.0.seek(at)
        }
    }
    let (pack, receipt) = pack_one();
    let mut stage = Cursor::new(vec![]);
    let outcome = Engine::default().resume_job_to_staging(
        Lost(Cursor::new(&pack)),
        receipt.root,
        gate(),
        &mut stage,
        130,
    );
    assert!(
        matches!(outcome,Err(custom_compression::Error::Io(e)) if e.kind()==io::ErrorKind::ConnectionReset)
    );
    assert_eq!(stage.get_ref().len(), 69);
    assert_eq!(stage.get_ref(), &pack[..69]);
    let mut retry = Remote::new(&pack, 130);
    let report = Engine::default()
        .resume_job_to_staging(&mut retry, receipt.root, gate(), &mut stage, 130)
        .unwrap();
    assert_eq!(report.reused_blocks, 1);
    assert_eq!(retry.transferred(), receipt.stored_len - 65);
    assert_eq!(stage.into_inner(), pack);
}

#[path = "prefix.rs"]
mod prefix;

#[test]
fn existing_download_totals_still_allow_exhaustive_destructuring() {
    let (bytes, r) = pack_one();
    let mut stage = Cursor::new(vec![]);
    let JobDownload {
        receipt,
        catalog_bytes,
        fetched_bytes,
        reused_bytes,
        reused_blocks,
        inspected_bytes,
        written_bytes,
        verified_bytes,
    } = Engine::default()
        .resume_job_to_staging(Cursor::new(&bytes), r.root, gate(), &mut stage, 128)
        .unwrap();
    assert_eq!(receipt, r);
    assert_eq!(catalog_bytes + fetched_bytes, written_bytes);
    assert_eq!(written_bytes, r.stored_len);
    assert!(verified_bytes >= written_bytes);
    assert_eq!((reused_bytes, reused_blocks, inspected_bytes), (0, 0, 0));
}
