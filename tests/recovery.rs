#![cfg(feature = "cli")]
use std::{fs, process::Command};
use tempfile::tempdir;

#[test]
fn standalone_recovery_publishes_a_new_file_only_after_success() {
    let dir = tempdir().unwrap();
    let record = b"retained content \0\xff".repeat(800);
    let trusted = custom_compression::digest(&record)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let input = dir.path().join("input");
    let packed = dir.path().join("sample.ccb");
    let output = dir.path().join("result");
    fs::write(&input, &record).unwrap();
    let cmd = || Command::new(env!("CARGO_BIN_EXE_ccpack"));
    assert!(
        cmd()
            .arg("encode")
            .arg(&input)
            .arg(&packed)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !cmd()
            .arg("decode")
            .arg(&packed)
            .arg(&output)
            .args(["--expect", &"00".repeat(32)])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!output.exists());
    assert!(
        cmd()
            .arg("decode")
            .arg(&packed)
            .arg(&output)
            .args(["--expect", &trusted])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(fs::read(&output).unwrap(), record);
    assert!(
        !cmd()
            .arg("decode")
            .arg(&packed)
            .arg(&output)
            .args(["--expect", &trusted])
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::write(&packed, b"invalid").unwrap();
    assert!(
        !cmd()
            .arg("decode")
            .arg(&packed)
            .arg(dir.path().join("bad"))
            .args(["--expect", &trusted])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn cli_archives_have_separate_root_and_original_identities() {
    let dir = tempdir().unwrap();
    let data = b"This span crosses the block line. ".repeat(2500);
    let input = dir.path().join("in");
    let root = dir.path().join("archive");
    let subset = dir.path().join("subset");
    let whole = dir.path().join("complete");
    fs::write(&input, &data).unwrap();
    let cmd = || Command::new(env!("CARGO_BIN_EXE_ccpack"));
    let packed = cmd()
        .arg("pack")
        .arg(&input)
        .arg(&root)
        .args(["--block-size", "4096"])
        .output()
        .unwrap();
    assert!(
        packed.status.success(),
        "{}",
        String::from_utf8_lossy(&packed.stderr)
    );
    let receipt = String::from_utf8(packed.stdout).unwrap();
    let value = |k: &str| receipt.lines().find_map(|s| s.strip_prefix(k)).unwrap();
    let pin = value("index-root ");
    let hash = value("original-sha256 ");
    assert_ne!(pin, hash);
    assert!(
        cmd()
            .arg("range")
            .arg(&root)
            .arg(&subset)
            .args(["4088", "4104", "--root", pin])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(fs::read(subset).unwrap(), &data[4088..4104]);
    assert!(
        cmd()
            .arg("unpack")
            .arg(&root)
            .arg(&whole)
            .args(["--expect", hash])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(fs::read(whole).unwrap(), data);
    let mut broken = fs::read(&root).unwrap();
    broken.pop();
    fs::write(&root, broken).unwrap();
    let bad = dir.path().join("bad");
    assert!(
        !cmd()
            .arg("unpack")
            .arg(&root)
            .arg(&bad)
            .args(["--expect", hash])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!bad.exists());
}

#[test]
fn publication_requires_external_evidence_and_unpinned_checks_are_clearly_labeled() {
    let dir = tempdir().unwrap();
    let archive = dir.path().join("test.ccs");
    let output = dir.path().join("test.bin");
    let mut encoded = vec![];
    custom_compression::Engine::default()
        .pack(&b"substitute"[..], &mut encoded, Default::default())
        .unwrap();
    fs::write(&archive, encoded).unwrap();
    let cmd = || Command::new(env!("CARGO_BIN_EXE_ccpack"));
    assert!(
        !cmd()
            .arg("unpack")
            .arg(&archive)
            .arg(&output)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!output.exists());
    let actual = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(
        !cmd()
            .arg("unpack")
            .arg(&archive)
            .arg(&output)
            .args(["--expect", actual])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!output.exists());
    let report = cmd().arg("verify").arg(&archive).output().unwrap();
    assert!(report.status.success());
    assert!(String::from_utf8_lossy(&report.stdout).contains("internal consistency only"));
}

#[test]
fn offline_job_commands_need_exact_catalog_and_job_context_and_never_overwrite() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("input.ccp");
    let out = dir.path().join("view");
    let bytes = include_bytes!("../vectors/plain.ccp");
    fs::write(&file, bytes).unwrap();
    let base = [
        "--root",
        "7e2472599a12162f791415bb8a12096ec87f9f62e7ac186aa44f829f25a1978b",
        "--scope",
        "12",
        "--job",
        "9",
        "--generation",
        "13",
    ];
    let run = |command: &str, args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ccpack"));
        cmd.arg(command).arg(&file);
        if command == "job-unpack" {
            cmd.arg(&out).arg("1");
        }
        cmd.args(args).output().unwrap()
    };
    let list = run("job-list", &base);
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let text = String::from_utf8(list.stdout).unwrap();
    assert!(
        text.contains("entry 0 original")
            && text.contains("entry 1 view")
            && text.contains("version 4")
            && text.contains("expires 4102444800")
    );
    assert!(run("job-verify", &base).status.success());
    for (i, bad) in [(1, "00"), (3, "ff"), (5, "5"), (7, "12")] {
        let mut wrong = base;
        wrong[i] = bad;
        assert!(!run("job-unpack", &wrong).status.success());
        assert!(!out.exists());
    }
    assert!(!run("job-unpack", &base[..6]).status.success());
    assert!(!out.exists());
    let mut damaged = bytes.to_vec();
    damaged[60] ^= 1;
    fs::write(&file, damaged).unwrap();
    assert!(!run("job-verify", &base).status.success());
    assert!(!run("job-unpack", &base).status.success());
    assert!(!out.exists());
    fs::write(&file, bytes).unwrap();
    assert!(run("job-unpack", &base).status.success());
    assert!(!run("job-unpack", &base).status.success());
    assert_eq!(fs::read(&out).unwrap(), b"abc");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn a_restored_backup_yields_the_approved_original_or_view_without_a_job_pack() {
    use custom_compression::library::*;
    use custom_compression::{Engine, Identity, digest};
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let store = dir.join("store");
    let mut lib = Library::new(Engine::default(), FileStore::open(&store).unwrap());
    let allow = |_, _| true;
    let rev = Revision {
        scope: Scope(17),
        item: 41,
        version: 125,
    };
    let pin = lib
        .retain(rev, &b"hidden,released"[..], Retention::default(), &allow)
        .unwrap()
        .pin;
    let spec = ViewSpec::new(ViewKind::TEXT, Fidelity::Derived, b"short", b"make");
    let view = lib
        .prepare_view(
            pin,
            spec,
            Identity::of(b"A released"),
            &[Piece::Literal(b"A "), Piece::Source(7..15)],
            &allow,
        )
        .unwrap()
        .pin;
    drop(lib);
    let record = dir.join("record");
    let listing = || {
        let mut items: Vec<_> = fs::read_dir(&store)
            .unwrap()
            .map(|entry| {
                let item = entry.unwrap();
                (item.file_name(), fs::read(item.path()).unwrap())
            })
            .collect();
        items.sort();
        items
    };
    let initial = listing();
    for (name, selection, data) in [
        (
            "original",
            Selection::Original(pin),
            b"hidden,released".as_slice(),
        ),
        ("view", Selection::View(view), b"A released"),
    ] {
        let out = dir.join(name);
        let bytes = selection.to_bytes();
        let hash = digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        fs::write(&record, bytes).unwrap();
        let run = |action: &str, root: &std::path::Path, sha: &str| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_ccpack"));
            cmd.arg(action).arg(root).arg(&record);
            if action == "restore" {
                cmd.arg(&out);
            }
            cmd.args(["--pin-sha256", sha]).output().unwrap()
        };
        assert!(!run("restore", &store, &"00".repeat(32)).status.success());
        let missing = dir.join("missing");
        assert!(!run("restore", &missing, &hash).status.success());
        assert!(!missing.exists());
        let audit = run("audit", &store, &hash);
        assert!(
            audit.status.success(),
            "{}",
            String::from_utf8_lossy(&audit.stderr)
        );
        assert!(!out.exists());
        assert!(run("restore", &store, &hash).status.success());
        assert_eq!(fs::read(&out).unwrap(), data);
        assert!(!run("restore", &store, &hash).status.success());
    }
    assert_eq!(initial, listing());
}

#[cfg(feature = "zstd")]
#[test]
fn archive_commands_accept_multiple_dictionary_dependencies_but_single_dictionary_writes() {
    use custom_compression::{CodecId, Engine, Options};
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut engine = Engine::default();
    let mut ids = Vec::new();
    let mut files = Vec::new();
    for (i, text) in [
        "materials and warehouse counts",
        "a separate product naming scheme",
    ]
    .iter()
    .enumerate()
    {
        let data = text.as_bytes().repeat(48);
        ids.push(engine.add_dictionary(&data).unwrap());
        let file = dir.join(format!("dict{i}"));
        fs::write(&file, &data).unwrap();
        files.push(file);
    }
    let src = dir.join("source.ccs");
    let dest = dir.join("requested.bin");
    let mut writer = engine
        .segment_writer(fs::File::create_new(&src).unwrap())
        .unwrap();
    for (section, dict) in [b"materials".as_slice(), b"product"].into_iter().zip(ids) {
        writer
            .push(
                section,
                Options::require(CodecId::ZSTD).with_dictionary(dict),
            )
            .unwrap();
    }
    let report = writer.finish().unwrap();
    let hex = |d: [u8; 32]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let expected = hex(report.original.digest);
    let run = |action: &str, destination: &str, n: usize| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ccpack"));
        cmd.arg(action).arg(&src);
        if action != "verify" {
            cmd.arg(dir.join(destination));
        }
        if action == "range" {
            cmd.args(["7", "11", "--root", &hex(report.root)]);
        } else if action != "pack" {
            cmd.args(["--expect", &expected]);
        }
        for file in files.iter().take(n) {
            cmd.arg("--dictionary").arg(file);
        }
        cmd.output().unwrap()
    };
    assert!(!run("unpack", "requested.bin", 1).status.success());
    assert!(!dest.exists());
    let result = run("unpack", "requested.bin", 2);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(dest).unwrap(), b"materialsproduct");
    assert!(run("verify", "", 2).status.success());
    assert!(run("range", "span", 2).status.success());
    assert_eq!(fs::read(dir.join("span")).unwrap(), b"lspr");
    assert!(!run("pack", "double", 2).status.success());
}

#[test]
fn standard_bodies_require_explicit_coding_length_and_identity_and_never_replace_outputs() {
    let dir = tempdir().unwrap();
    let raw = b"machine drawing v01".repeat(193);
    let digest = custom_compression::digest(&raw)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let len = raw.len().to_string();
    fs::write(dir.path().join("raw"), &raw).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ccpack"))
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
            .status
            .success()
    };
    for (coding, level, enabled) in [
        ("identity", "0", true),
        ("gzip", "1", cfg!(feature = "gzip")),
        ("zstd", "3", cfg!(feature = "zstd")),
    ] {
        let encoded = format!("{coding}.data");
        assert_eq!(
            run(&[
                "body-encode",
                "raw",
                &encoded,
                "--coding",
                coding,
                "--level",
                level
            ]),
            enabled
        );
        assert_eq!(dir.path().join(&encoded).exists(), enabled);
        if !enabled {
            continue;
        }
        for args in [
            vec!["--coding", coding, "--length", &len],
            vec!["--coding", coding, "--expect", &digest],
            vec!["--expect", &digest, "--length", &len],
            vec!["--coding", coding, "--expect", &digest, "--length", "123"],
            vec![
                "--coding", coding, "--expect", &digest, "--length", &len, "--coding", coding,
            ],
            vec![
                "--coding", coding, "--expect", &digest, "--length", &len, "--level", "9",
            ],
        ] {
            let mut bad = vec!["body-decode", &encoded, "bad"];
            bad.extend(args);
            assert!(!run(&bad));
            assert!(!dir.path().join("bad").exists());
        }
        let target = format!("out-{coding}");
        let decode = [
            "body-decode",
            &encoded,
            &target,
            "--coding",
            coding,
            "--expect",
            &digest,
            "--length",
            &len,
        ];
        assert!(run(&decode));
        assert_eq!(fs::read(dir.path().join(&target)).unwrap(), raw);
        assert!(!run(&decode));
    }
}

#[test]
fn cli_audits_source_and_uses_explicit_index_and_selection_pins() {
    use custom_compression::{CodecId, Engine, Identity, Options, library::*};
    let rev = Revision {
        scope: Scope(22),
        item: 71,
        version: 1,
    };
    let allow = |r, _| r == rev;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let source = dir.join("original");
    let store = dir.join("supplement");
    let index = dir.join("index");
    let choice = dir.join("approved");
    let out = dir.join("out");
    let data = b"abcdefgh1234";
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let plan = Retention {
        boundary: Boundary::Fixed(4),
        encoding: Options::require(CodecId::STORE),
        ..Retention::default()
    };
    let pin = lib.retain(rev, &data[..], plan, &allow).unwrap().pin;
    let mut options = lib.view_options();
    options.encoding = plan.encoding;
    let view = lib
        .prepare_view_with(
            pin,
            ViewSpec::new(ViewKind::PAGE, Fidelity::Derived, b"selection", b"test"),
            Identity::of(b"okcdefgh1abcd"),
            &[
                Piece::Literal(b"ok"),
                Piece::Source(2..9),
                Piece::Literal(b"abcd"),
            ],
            options,
            &allow,
        )
        .unwrap()
        .pin;
    let layout = lib
        .reader(pin, &allow)
        .stage_source(
            fs::File::create_new(&source).unwrap(),
            &mut FileStore::open(&store).unwrap(),
            &[view],
            SourceLimits::default(),
        )
        .unwrap();
    fs::write(&index, &layout.index).unwrap();
    let hex =
        |d: custom_compression::Digest| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let trusted = hex(layout.binding.index.digest);
    for (s, bytes) in [
        (Selection::Original(pin), &data[..]),
        (Selection::View(view), &b"okcdefgh1abcd"[..]),
    ] {
        let approved = s.to_bytes();
        fs::write(&choice, &approved).unwrap();
        let run = |mode: &str, id: &str| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_ccpack"));
            cmd.arg(mode).arg(&store).arg(&choice);
            if mode == "restore" {
                cmd.arg(&out);
            }
            cmd.arg("--pin-sha256")
                .arg(hex(custom_compression::digest(&approved)))
                .arg("--source")
                .arg(&source)
                .arg("--index")
                .arg(&index)
                .arg("--index-sha256")
                .arg(id)
                .output()
                .unwrap()
                .status
                .success()
        };
        assert!(!run("restore", &"00".repeat(32)));
        fs::write(&source, b"abcdefgh123!").unwrap();
        assert!(!run("restore", &trusted));
        assert!(!out.exists());
        fs::write(&source, data).unwrap();
        assert!(run("audit", &trusted));
        assert!(!out.exists());
        assert!(run("restore", &trusted));
        assert!(!run("restore", &trusted));
        assert_eq!(fs::read(&out).unwrap(), bytes);
        fs::remove_file(&out).unwrap();
        if let Selection::View(_) = s {
            let mut extra = FileStore::open_existing(&store).unwrap();
            let mut keys = vec![];
            extra
                .scan(rev.scope, &mut |key, len| {
                    if len == 64 && matches!(key, Key::Block(..)) {
                        keys.push(key);
                    }
                    Ok(())
                })
                .unwrap();
            assert_eq!(keys.len(), 1);
            let key = keys[0];
            let block = extra.get(key, 64).unwrap();
            assert_eq!(&block[56..60], b"abcd");
            extra.remove_matching(key, Identity::of(&block)).unwrap();
            assert!(!run("audit", &trusted));
            assert!(!run("restore", &trusted));
            assert!(!out.exists());
            extra.create(key, &[0; 64]).unwrap();
            assert!(!run("audit", &trusted));
            assert!(!run("restore", &trusted));
            assert!(!out.exists());
        }
    }
}

#[test]
fn cli_verifies_compact_storage_and_recovery_with_independent_pins() {
    let dir = tempdir().unwrap();
    let path = dir.path();
    let file = include_bytes!("../vectors/plain.ccl");
    let expected = "988bf7acd657e06b443aec58b9c6b28fbf365c1db353967394f8beb6f62e42e3";
    fs::write(path.join("layout"), file).unwrap();
    let out = path.join("result");
    for (pin, digest, bytes) in [
        (
            &include_bytes!("../vectors/plain.cpn")[..],
            "8ee56d48776f9c8271c927f55b75052b60e66fa6d6ed9affa5afa8c23ee6766c",
            &b"abcabc"[..],
        ),
        (
            &include_bytes!("../vectors/plain.cvp")[..],
            "dd90610096f9344910a88a1fe904f7216cd180a7d430d549b47c44e468c1864e",
            &b"bcabc"[..],
        ),
    ] {
        fs::write(path.join("pin"), pin).unwrap();
        let run = |mode: &str, root: &str, suffix: bool| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_ccpack"));
            cmd.current_dir(path).args([mode, "layout", "pin"]);
            if mode == "restore" {
                cmd.arg("result");
            }
            cmd.args(["--pin-sha256", digest, "--compact-sha256", root]);
            if suffix {
                cmd.arg("unexpected");
            }
            cmd.output().unwrap().status.success()
        };
        assert!(run("audit", expected, false));
        assert!(!run("restore", expected, true));
        assert!(!run("restore", &"00".repeat(32), false));
        let mut corrupt = *file;
        corrupt[544] ^= 1;
        fs::write(path.join("layout"), corrupt).unwrap();
        assert!(!run("restore", expected, false));
        assert!(!out.exists());
        fs::write(path.join("layout"), file).unwrap();
        assert!(run("restore", expected, false));
        assert!(!run("restore", expected, false));
        assert_eq!(fs::read(&out).unwrap(), bytes);
        fs::remove_file(&out).unwrap();
    }
}
