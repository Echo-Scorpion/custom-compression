use super::*;

#[test]
fn a_partial_frame_saves_its_prefix_only_after_verification() {
    let (pack, r) = pack_one();
    let mut stage = Cursor::new(pack[..89].to_vec());
    let mut source = Remote::new(&pack, 30);
    let choice = JobDownloadOptions::new(30).with_partial_frame(20, 65);
    let (report, partial) = Engine::default()
        .resume_job_to_staging_with(&mut source, r.root, gate(), &mut stage, choice)
        .unwrap();
    assert_eq!(stage.into_inner(), pack);
    assert_eq!(
        (
            report.fetched_bytes,
            report.reused_bytes,
            report.reused_blocks
        ),
        (45, 85, 1)
    );
    assert_eq!(report.inspected_bytes, 85);
    assert_eq!(report.written_bytes, r.stored_len - 85);
    assert_eq!(
        partial,
        Some(PartialFrame {
            block: 1,
            prefix_bytes: 20,
            stored_bytes: 65,
            repaired: false
        })
    );
    assert_eq!(source.transferred(), r.stored_len - 85);
    assert!(
        source
            .calls
            .iter()
            .all(|&(start, _)| start == 0 || start >= 89)
    );
}

#[test]
fn a_damaged_neighbor_cannot_hide_the_following_partial_prefix() {
    let (pack, r) = pack_one();
    let mut stage = Cursor::new(pack[..83].to_vec());
    stage.get_mut()[60] ^= 1;
    let mut src = Remote::new(&pack, 130);
    let options = JobDownloadOptions::new(130).with_partial_frame(10, 65);
    let (report, partial) = Engine::default()
        .resume_job_to_staging_with(&mut src, r.root, gate(), &mut stage, options)
        .unwrap();
    assert_eq!(report.reused_bytes, 14);
    assert_eq!(report.inspected_bytes, 79);
    assert_eq!(report.reused_blocks, 0);
    assert_eq!(partial.unwrap().block, 1);
    assert_eq!(stage.into_inner(), pack);
    assert_eq!(src.transferred(), r.stored_len - 14);
}

#[test]
fn every_cut_across_a_coalesced_pack_reuses_just_the_verified_saved_data() {
    let (pack, r) = pack_one();
    let engine = Engine::default();
    for limit in [7, 130] {
        let opts = JobDownloadOptions::new(limit).with_partial_frame(1, 65);
        for cut in 0..=pack.len() {
            let mut src = Remote::new(&pack, limit);
            let mut stage = Cursor::new(pack[..cut].to_vec());
            let (report, partial) = engine
                .resume_job_to_staging_with(&mut src, r.root, gate(), &mut stage, opts)
                .unwrap();
            let expected = cut.saturating_sub(4).min(130) as u64;
            assert_eq!(report.reused_bytes, expected);
            assert_eq!(report.inspected_bytes, expected);
            assert_eq!(u64::from(report.reused_blocks), expected / 65);
            assert_eq!(
                partial.map(|x| x.prefix_bytes).unwrap_or_default(),
                (expected % 65) as u32
            );
            assert_eq!(stage.into_inner(), pack);
            assert_eq!(src.transferred(), r.stored_len - expected);
            single_fetch(&src, pack.len());
        }
    }
}

fn single_fetch(remote: &Remote<'_>, size: usize) {
    let mut touched = vec![false; size];
    for &(offset, n) in &remote.calls {
        for flag in &mut touched[offset as usize..offset as usize + n] {
            assert!(!*flag, "a source byte was transferred twice");
            *flag = true;
        }
    }
}

#[test]
fn repair_fetches_only_the_wrong_prefix_and_bad_incoming_bytes_never_succeed() {
    let (pack, r) = pack_one();
    for cut in [5, 28, 68, 70, 111, 133] {
        let opts = JobDownloadOptions::new(130).with_partial_frame(1, 65);
        let mut src = Remote::new(&pack, 130);
        let mut stage = Cursor::new(pack[..cut].to_vec());
        stage.get_mut()[cut - 1] ^= 1;
        let (stats, partial) = Engine::default()
            .resume_job_to_staging_with(&mut src, r.root, gate(), &mut stage, opts)
            .unwrap();
        let complete = ((cut - 4) / 65) * 65;
        assert_eq!(stats.inspected_bytes, (cut - 4) as u64);
        assert_eq!(stats.reused_bytes, complete as u64);
        assert!(partial.unwrap().repaired);
        assert_eq!(
            src.calls.last(),
            Some(&((complete + 4) as u64, cut - 4 - complete))
        );
        assert_eq!(src.transferred(), r.stored_len - complete as u64);
        assert_eq!(stage.into_inner(), pack);
        single_fetch(&src, pack.len());

        let mut damaged = pack.clone();
        damaged[cut] ^= 1;
        let mut src = Remote::new(&damaged, 130);
        let mut stage = Cursor::new(pack[..cut].to_vec());
        let failure = Engine::default().resume_job_to_staging_with(
            &mut src,
            r.root,
            gate(),
            &mut stage,
            opts,
        );
        assert!(matches!(failure, Err(custom_compression::Error::Integrity)));
        single_fetch(&src, pack.len());
        let mut retry = Remote::new(&pack, 130);
        let (report, _) = Engine::default()
            .resume_job_to_staging_with(&mut retry, r.root, gate(), &mut stage, opts)
            .unwrap();
        assert_eq!(report.reused_blocks, 1);
        assert_eq!(report.fetched_bytes, 65);
        assert_eq!(stage.into_inner(), pack);
        single_fetch(&retry, pack.len());
    }
}

#[test]
fn prefix_thresholds_are_inclusive_and_zero_disables_inspection() {
    let (pack, r) = pack_one();
    let engine = Engine::default();
    for (minimum, maximum, saved) in [
        (0, 65, 0),
        (1, 0, 0),
        (20, 65, 20),
        (21, 65, 0),
        (1, 64, 0),
        (usize::MAX, usize::MAX, 0),
    ] {
        let mut src = Remote::new(&pack, 128);
        let mut stage = Cursor::new(pack[..24].to_vec());
        let opts = JobDownloadOptions::new(128).with_partial_frame(minimum, maximum);
        let (report, partial) = engine
            .resume_job_to_staging_with(&mut src, r.root, gate(), &mut stage, opts)
            .unwrap();
        assert_eq!(
            (report.reused_bytes, report.inspected_bytes),
            (saved, saved)
        );
        assert_eq!(partial.is_some(), saved > 0);
        assert_eq!(stage.into_inner(), pack);
        single_fetch(&src, pack.len());
    }
}

#[test]
fn a_prefix_repair_never_crosses_a_grant_or_writes_after_withdrawal() {
    let (mut lib, first) = setup();
    let next = Revision {
        item: R.item + 1,
        ..R
    };
    let second = lib
        .retain(next, &b"more!"[..], Retention::default(), &allow)
        .unwrap()
        .pin;
    let mut pack = vec![];
    let r = lib
        .export_to_staging(
            JOB,
            &[Selection::Original(first), Selection::Original(second)],
            raw(),
            gate(),
            &mut pack,
        )
        .unwrap();
    let opts = JobDownloadOptions::new(200).with_partial_frame(10, 70);
    let mut src = Remote::new(&pack, 200);
    let mut stage = Cursor::new(pack[..42].to_vec());
    let (report, _) = Engine::default()
        .resume_job_to_staging_with(&mut src, r.root, gate(), &mut stage, opts)
        .unwrap();
    assert_eq!(report.reused_bytes, 38);
    assert_eq!(stage.into_inner(), pack);
    single_fetch(&src, pack.len());
    let calls: Vec<_> = src
        .calls
        .iter()
        .filter(|(at, _)| (4..199).contains(at))
        .copied()
        .collect();
    assert_eq!(calls, [(42, 92), (134, 65)]);

    struct Revoke<'a> {
        active: &'a Cell<bool>,
        data: Remote<'a>,
    }
    impl Read for Revoke<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let offset = self.data.reader.position();
            let n = self.data.read(buf)?;
            if offset == 4 {
                self.active.set(false);
            }
            Ok(n)
        }
    }
    impl Seek for Revoke<'_> {
        fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
            self.data.seek(from)
        }
    }
    let enabled = Cell::new(true);
    let mut remote = Revoke {
        active: &enabled,
        data: Remote::new(&pack, 200),
    };
    let access = JobGate {
        current: &current,
        authorize: &|rev, _| rev == next || enabled.get(),
    };
    let mut stage = Cursor::new(pack[..42].to_vec());
    stage.get_mut()[30] ^= 0xff;
    let error = Engine::default()
        .resume_job_to_staging_with(&mut remote, r.root, access, &mut stage, opts)
        .unwrap_err();
    assert!(matches!(error, custom_compression::Error::Denied));
    assert_ne!(stage.get_ref()[30], pack[30]);
    single_fetch(&remote.data, pack.len());
}
