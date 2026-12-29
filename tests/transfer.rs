use custom_compression::{
    CodecId, Engine, Error, Identity, Options, digest,
    library::{
        transfer::{Receiver, Sender},
        *,
    },
};

const REV: Revision = Revision {
    scope: Scope(4),
    item: 5,
    version: 6,
};
const SEED: [u8; 32] = [42; 32]; // Illustrative public session identifier.
const SOURCE: &[u8] = b"private|0123456789abcdefghijklmnopqrstuvwxyz|internal";
const FIGURE: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";

fn allow(_: Revision, _: Access) -> bool {
    true
}
fn plain() -> Options {
    Options::require(CodecId::STORE)
}

fn setup() -> (Library<MemoryStore>, Pin, ViewPin) {
    let mut lib = Library::new(Engine::default(), MemoryStore::default());
    let pin = lib
        .retain(REV, SOURCE, Retention::default(), &allow)
        .unwrap()
        .pin;
    let page = lib
        .prepare_view(
            pin,
            ViewSpec::new(ViewKind::PAGE, Fidelity::Preview, b"page1", b"demo"),
            Identity::of(FIGURE),
            &[Piece::Source(8..44)],
            &allow,
        )
        .unwrap()
        .pin;
    (lib, pin, page)
}

#[test]
fn a_separate_reader_reuses_only_the_approved_figure_then_verifies_the_original() {
    let (lib, pin, page) = setup();
    let mut sender = Sender::new(pin, SEED, 256, 10);
    let mut client = Receiver::new(SEED, 256);
    let engine = Engine::default();
    let only = |r, a| r == REV && a == Access::View(page.recipe);
    let view = sender
        .send(&lib, Selection::View(page), client.head(), plain(), &only)
        .unwrap();
    for private in [
        b"private".as_slice(),
        b"internal",
        &pin.manifest,
        &pin.original.digest,
    ] {
        assert!(!view.packet.windows(private.len()).any(|p| p == private));
    }
    assert_eq!(
        client.accept(&engine, view.receipt, &view.packet).unwrap(),
        FIGURE
    );
    assert_eq!(client.head(), digest(&view.packet));
    assert_eq!(client.history_bytes(), FIGURE.len());
    let original = sender
        .send(
            &lib,
            Selection::Original(pin),
            client.head(),
            plain(),
            &allow,
        )
        .unwrap();
    assert_eq!(original.stats.reused_bytes, FIGURE.len() as u64);
    assert!(!original.packet.windows(FIGURE.len()).any(|w| w == FIGURE));
    assert_eq!(original.receipt.output, pin.original);
    assert_eq!(
        client
            .accept(&engine, original.receipt, &original.packet)
            .unwrap(),
        SOURCE
    );
}

#[cfg(feature = "zstd")]
#[test]
fn protocol_compression_is_explicit_and_needs_no_private_dictionaries() {
    let (mut lib, pin, _) = setup();
    let repeated = b"Fabrication and assembly instructions. ".repeat(600);
    let view = lib
        .prepare_view(
            pin,
            ViewSpec::new(ViewKind::TEXT, Fidelity::Preview, b"manual", b"fixture"),
            Identity::of(&repeated),
            &[Piece::Literal(&repeated)],
            &allow,
        )
        .unwrap()
        .pin;
    let mut tx = Sender::new(pin, SEED, 64000, 100);
    let mut rx = Receiver::new(SEED, 64000);
    let send =
        |tx: &mut Sender, encoding| tx.send(&lib, Selection::View(view), SEED, encoding, &allow);
    assert!(matches!(
        send(&mut tx, Options::default().with_dictionary([1; 32])),
        Err(Error::Invalid(_))
    ));
    let msg = send(&mut tx, Options::default()).unwrap();
    assert_eq!(msg.stats.reused_bytes, 0);
    assert!(msg.packet.len() < repeated.len() / 10);
    assert_eq!(
        rx.accept(&Engine::default(), msg.receipt, &msg.packet)
            .unwrap(),
        repeated
    );
    let second = tx
        .send(
            &lib,
            Selection::View(view),
            rx.head(),
            Options::default(),
            &allow,
        )
        .unwrap();
    assert_eq!(second.stats.reused_bytes, repeated.len() as u64);
    assert_eq!(second.packet.len(), 48);
    assert_eq!(
        rx.accept(&Engine::default(), second.receipt, &second.packet)
            .unwrap(),
        repeated
    );
    assert_eq!(rx.history_bytes(), repeated.len());
}

#[test]
fn refuse_replay_withdrawal_cross_revision_and_loss_without_partial_state() {
    let (lib, pin, page) = setup();
    let mut sender = Sender::new(pin, SEED, 256, 12);
    let mut client = Receiver::new(SEED, 256);
    let engine = Engine::default();
    let only = |r, a| r == REV && a == Access::View(page.recipe);
    let target = Selection::View(page);
    let first = sender
        .send(&lib, target, client.head(), plain(), &only)
        .unwrap();
    let mut bad = first.receipt;
    bad.output.digest[7] ^= 1;
    assert!(client.accept(&engine, bad, &first.packet).is_err());
    assert_eq!((client.head(), client.history_bytes()), (SEED, 0));
    assert!(matches!(
        sender.send(&lib, target, client.head(), plain(), &only),
        Err(Error::Conflict)
    ));
    assert_eq!(
        client
            .accept(&engine, first.receipt, &first.packet)
            .unwrap(),
        FIGURE
    );
    assert!(matches!(
        client.accept(&engine, first.receipt, &first.packet),
        Err(Error::Conflict)
    ));
    let mut changed = page;
    changed.source.revision.version += 1;
    assert!(matches!(
        sender.send(
            &lib,
            Selection::View(changed),
            client.head(),
            plain(),
            &allow
        ),
        Err(Error::Conflict)
    ));
    let full = sender
        .send(&lib, target, client.head(), plain(), &only)
        .unwrap();
    assert_eq!(full.stats.reused_bytes, 0);
    client.accept(&engine, full.receipt, &full.packet).unwrap();
    assert!(matches!(
        sender.send(
            &lib,
            Selection::Original(pin),
            client.head(),
            plain(),
            &only
        ),
        Err(Error::Denied)
    ));
    assert!(matches!(
        sender.send(&lib, target, client.head(), plain(), &|_, _| false),
        Err(Error::Denied)
    ));
    let next = sender
        .send(&lib, target, client.head(), plain(), &only)
        .unwrap();
    assert_eq!(next.stats.reused_bytes, 0);
    assert_eq!(
        client.accept(&engine, next.receipt, &next.packet).unwrap(),
        FIGURE
    );
    // Re-establish both ends with a fresh identifier after lost state.
    let seed = [22; 32];
    let mut restarted = Receiver::new(seed, 256);
    assert!(
        restarted
            .accept(&engine, next.receipt, &next.packet)
            .is_err()
    );
    let mut sender = Sender::new(pin, seed, 256, 12);
    let fresh = sender.send(&lib, target, seed, plain(), &only).unwrap();
    assert_eq!(
        restarted
            .accept(&engine, fresh.receipt, &fresh.packet)
            .unwrap(),
        FIGURE
    );
}

#[test]
fn transport_receipts_exclude_storage_meta_and_obey_independent_client_limits() {
    use custom_compression::{Limits, library::transfer::Receipt};
    let (lib, pin, page) = setup();
    let mut sender = Sender::new(pin, SEED, 128, 10);
    let mut rx = Receiver::new(SEED, 128);
    let first = sender
        .send(&lib, Selection::View(page), SEED, plain(), &allow)
        .unwrap();
    let encoded = first.receipt.to_bytes();
    assert_eq!(encoded.len(), 72);
    assert_eq!(
        Receipt::from_authenticated(&encoded).unwrap(),
        first.receipt
    );
    for size in 0..72 {
        assert!(Receipt::from_authenticated(&encoded[..size]).is_err());
    }
    let mut longer = encoded.to_vec();
    longer.push(0);
    assert!(Receipt::from_authenticated(&longer).is_err());
    for limits in [
        Limits {
            max_range_bytes: 1,
            ..Limits::default()
        },
        Limits {
            max_chunks: 0,
            ..Limits::default()
        },
        Limits {
            max_total_bytes: 0,
            ..Limits::default()
        },
        Limits {
            max_block: 32,
            ..Limits::default()
        },
        Limits {
            max_encoded_block: first.packet.len() - 1,
            ..Limits::default()
        },
        Limits {
            max_stored_bytes: 0,
            ..Limits::default()
        },
        Limits {
            max_read_work: 3,
            ..Limits::default()
        },
    ] {
        assert!(
            rx.accept(&Engine::new(limits), first.receipt, &first.packet)
                .is_err()
        );
        assert_eq!(rx.head(), SEED);
    }
    rx.accept(&Engine::default(), first.receipt, &first.packet)
        .unwrap();
    let copies = sender
        .send(&lib, Selection::View(page), rx.head(), plain(), &allow)
        .unwrap();
    let capped = Engine::new(Limits {
        max_expansion: 2,
        ..Limits::default()
    });
    assert!(rx.accept(&capped, copies.receipt, &copies.packet).is_err());
    assert_eq!(rx.head(), first.receipt.head);
    assert_eq!(
        rx.accept(&Engine::default(), copies.receipt, &copies.packet)
            .unwrap(),
        FIGURE
    );
}

#[test]
fn sender_and_receiver_agree_across_fifo_eviction_overlaps_and_repeated_pieces() {
    let (mut lib, pin, page) = setup();
    let mut catalog = vec![
        (Selection::View(page), FIGURE.to_vec()),
        (Selection::Original(pin), SOURCE.to_vec()),
    ];
    for i in 0..20u8 {
        let mut parts = vec![Piece::Literal(b"title")];
        let mut bytes = b"title".to_vec();
        for j in 0..9 {
            let offset = usize::from((i * 7 + j * 11) % 30);
            let n = usize::from((i * 11 + j * 3) % 16 + 1);
            for _ in 0..(1 + (i + j) % 2) {
                parts.push(Piece::Source(offset as u64..(offset + n) as u64));
                bytes.extend_from_slice(&SOURCE[offset..offset + n]);
            }
        }
        let view = lib
            .prepare_view(
                pin,
                ViewSpec::new(ViewKind::PAGE, Fidelity::Preview, &[i], b"testing"),
                Identity::of(&bytes),
                &parts,
                &allow,
            )
            .unwrap()
            .pin;
        catalog.push((Selection::View(view), bytes));
    }
    let engine = Engine::default();
    for window in [0, 1, 3, 11, 24, 52, 53, 54, 97, 4096] {
        for entries in [0, 1, 4, 24, 200] {
            let mut sender = Sender::new(pin, SEED, window, entries);
            let mut client = Receiver::new(SEED, window);
            let mut reused = 0;
            for i in 0..64 {
                let (sel, bytes) = &catalog[i * 7 % catalog.len()];
                let message = sender
                    .send(&lib, *sel, client.head(), Options::default(), &allow)
                    .unwrap();
                let result = client
                    .accept(&engine, message.receipt, &message.packet)
                    .unwrap();
                assert_eq!(result, *bytes, "window={window} entries={entries} i={i}");
                assert!(client.history_bytes() <= window as usize);
                reused += message.stats.reused_bytes;
            }
            if window == 0 || entries == 0 {
                assert_eq!(reused, 0)
            }
            if window == 4096 && entries == 200 {
                assert!(reused > 3000)
            }
        }
    }
}

#[test]
fn invalid_instructions_do_not_damage_receiver_history_even_with_matching_envelopes() {
    use custom_compression::library::transfer::Receipt;
    let (lib, pin, page) = setup();
    let engine = Engine::default();
    let mut tx = Sender::new(pin, SEED, 64, 10);
    let mut rx = Receiver::new(SEED, 64);
    let first = tx
        .send(&lib, Selection::View(page), rx.head(), plain(), &allow)
        .unwrap();
    rx.accept(&engine, first.receipt, &first.packet).unwrap();
    let next = tx
        .send(&lib, Selection::View(page), rx.head(), plain(), &allow)
        .unwrap();
    let mut packets = Vec::new();
    for i in 0..next.packet.len() {
        let mut b = next.packet.clone();
        b[i] ^= 1;
        packets.push(b);
        packets.push(next.packet[..i].to_vec());
    }
    for (len, distance) in [
        (0u32, 0u32),
        (36, 0),
        (36, 35),
        (36, 37),
        (36, u32::MAX),
        (u32::MAX, 36),
    ] {
        let mut body = next.packet[..40].to_vec();
        body.extend_from_slice(&len.to_le_bytes());
        body.extend_from_slice(&distance.to_le_bytes());
        packets.push(body);
    }
    let mut extra = next.packet.clone();
    extra.push(0);
    packets.push(extra);
    for packet in packets {
        let receipt = Receipt {
            head: digest(&packet),
            ..next.receipt
        };
        assert!(rx.accept(&engine, receipt, &packet).is_err());
        assert_eq!(rx.head(), first.receipt.head);
        assert_eq!(rx.history_bytes(), FIGURE.len());
    }
    assert_eq!(
        rx.accept(&engine, next.receipt, &next.packet).unwrap(),
        FIGURE
    );
}

#[test]
fn withdrawal_at_the_last_check_disallows_even_a_fully_cached_response() {
    use std::cell::Cell;
    let (lib, pin, page) = setup();
    let run = |cut| {
        let mut tx = Sender::new(pin, SEED, 256, 8);
        let request = Selection::View(page);
        let first = tx.send(&lib, request, SEED, plain(), &allow).unwrap();
        let calls = Cell::new(0);
        let permission = |r, a| {
            calls.set(calls.get() + 1);
            r == REV && a == Access::View(page.recipe) && calls.get() != cut
        };
        let second = tx.send(&lib, request, first.receipt.head, plain(), &permission);
        if cut == 0 {
            assert_eq!(second.unwrap().stats.reused_bytes, FIGURE.len() as u64)
        } else {
            assert!(matches!(second, Err(Error::Denied)));
            let again = tx
                .send(&lib, request, first.receipt.head, plain(), &allow)
                .unwrap();
            assert_eq!(again.stats.reused_bytes, 0);
        }
        calls.get()
    };
    let last = run(0);
    assert!(last >= 3);
    for n in 1..=last {
        assert_eq!(run(n), n)
    }
}

#[test]
fn the_same_approved_bytes_hide_different_backend_boundary_choices() {
    let mut examples = Vec::new();
    for block in [1, 3, 8, 15, 31, 53] {
        let mut lib = Library::new(Engine::default(), MemoryStore::default());
        let pin = lib
            .retain(
                REV,
                SOURCE,
                Retention {
                    boundary: Boundary::Fixed(block),
                    encoding: plain(),
                    expected: None,
                },
                &allow,
            )
            .unwrap()
            .pin;
        let view = lib
            .prepare_view(
                pin,
                ViewSpec::new(ViewKind::PAGE, Fidelity::Preview, b"figure", b"producer"),
                Identity::of(FIGURE),
                &[Piece::Source(8..44)],
                &allow,
            )
            .unwrap()
            .pin;
        let mut tx = Sender::new(pin, SEED, 256, 100);
        let mut rx = Receiver::new(SEED, 256);
        let mut pair = Vec::new();
        for _ in 0..2 {
            let msg = tx
                .send(&lib, Selection::View(view), rx.head(), plain(), &allow)
                .unwrap();
            assert_eq!(
                rx.accept(&Engine::default(), msg.receipt, &msg.packet)
                    .unwrap(),
                FIGURE
            );
            pair.push(msg.packet)
        }
        examples.push(pair);
    }
    assert_eq!(examples[0][0].len(), 48 + FIGURE.len());
    assert_eq!(examples[0][1].len(), 48);
    assert!(examples.windows(2).all(|p| p[0] == p[1]));
}

#[test]
fn repeated_copies_respect_the_expansion_budget_even_after_merging() {
    use custom_compression::Limits;
    for block in [3, 8, 53] {
        let engine = Engine::new(Limits {
            max_expansion: 2,
            ..Limits::default()
        });
        let mut lib = Library::new(engine.clone(), MemoryStore::default());
        let pin = lib
            .retain(
                REV,
                SOURCE,
                Retention {
                    boundary: Boundary::Fixed(block),
                    encoding: plain(),
                    expected: None,
                },
                &allow,
            )
            .unwrap()
            .pin;
        let view = lib
            .prepare_view(
                pin,
                ViewSpec::new(ViewKind::PAGE, Fidelity::Preview, b"figure", b"approval"),
                Identity::of(FIGURE),
                &[Piece::Source(8..44)],
                &allow,
            )
            .unwrap()
            .pin;
        let mut tx = Sender::new(pin, SEED, 128, 100);
        let mut rx = Receiver::new(SEED, 128);
        for turn in 0..2 {
            let msg = tx
                .send(&lib, Selection::View(view), rx.head(), plain(), &allow)
                .unwrap();
            if turn == 1 {
                assert!(msg.packet.len() >= 64);
                assert_eq!(msg.stats.reused_bytes, 36);
            }
            assert_eq!(
                rx.accept(&engine, msg.receipt, &msg.packet).unwrap(),
                FIGURE
            );
        }
    }
}

#[test]
fn nine_mib_repeats_and_original_completion_fit_the_default_expansion_cap() {
    let engine = Engine::default();
    let mut lib = Library::new(engine.clone(), MemoryStore::default());
    let mut src = vec![0u8; 9 << 20];
    for (i, piece) in src.chunks_mut(256 << 10).enumerate() {
        piece.fill(i as u8)
    }
    let pin = lib
        .retain(REV, &src[..], Retention::default(), &allow)
        .unwrap()
        .pin;
    let page = lib
        .prepare_view(
            pin,
            ViewSpec::new(
                ViewKind::PLAYBACK,
                Fidelity::OriginalStreams,
                b"movie",
                b"exact",
            ),
            pin.original,
            &[Piece::Source(0..pin.original.len)],
            &allow,
        )
        .unwrap()
        .pin;
    let mut tx = Sender::new(pin, SEED, 10 << 20, 128);
    let mut rx = Receiver::new(SEED, 10 << 20);
    for (i, sel) in [
        Selection::View(page),
        Selection::View(page),
        Selection::Original(pin),
    ]
    .into_iter()
    .enumerate()
    {
        let m = tx.send(&lib, sel, rx.head(), plain(), &allow).unwrap();
        assert_eq!(rx.accept(&engine, m.receipt, &m.packet).unwrap(), src);
        if i > 0 {
            assert_eq!(m.stats.reused_bytes, pin.original.len);
            assert_eq!(m.packet.len(), 56);
            assert_eq!(m.instructions, 2);
            assert_eq!(tx.history_bytes(), src.len());
            assert_eq!(tx.entries(), 36);
        }
    }
}
