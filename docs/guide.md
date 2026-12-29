# Using the library

## Blocks

A block fits in memory. The default maximum original is 16 MiB. Change the limit deliberately for trusted workloads. `Method::Auto` stores tiny inputs directly, otherwise tries one configured fast codec and keeps it only when it saves space. `Options::prefer` requests a particular candidate with a raw fallback. `Options::require` pins a method even if the payload grows. An unknown or failed method is an error. The raw fallback preserves the block envelope.

Choose a buffer call for one bounded object. When the host has pinned the original length and digest, supply that identity independently. The decoder compares it with the block header and checks the decoded bytes in the same operation. The header alone cannot establish which response the host requested.

| Output needed | Independently pinned | Internal consistency only |
| --- | --- | --- |
| Owned vector | `decode_verified` | `decode` |
| Borrow plain stored payload, otherwise own the result | `decode_verified_cow` | `decode_cow` |
| Use caller space | `decode_verified_into` | `decode_into` |

```rust
use custom_compression::{Engine, Identity, Result};

fn read_into<'a>(engine: &Engine, block: &[u8], expected: Identity,
                 scratch: &'a mut [u8]) -> Result<&'a [u8]> {
    engine.decode_verified_into(block, expected, scratch)
}
```

Allocate scratch under a local limit before accepting the request. Only use the returned slice. Discard all scratch contents on error, including a failure after a successful decode. A block with a transform always needs restored bytes, even when stored without a compression codec. Caller-owned output is outside `max_working_bytes`. Any intermediate buffer for a compressed transform still counts. Codec workspaces and the encoded input also need separate budgets. A borrowed result keeps the encoded block alive.

An engine's registry is supplied by trusted code. `register_codec` takes an unused site ID and a `Codec` implementation. Implement the upper bound and both bounded operations. Refuse partial input and surplus output. The writer verifies each newly encoded site block before release. Never load code based on an input file. To use an extension elsewhere, provide the same reader implementation and a compatibility fixture or export using built-in codecs.

## Dictionaries

Prepare a dictionary offline from permitted, representative samples with the optional `train` feature. Keep training and evaluation samples separate. Install the exact bytes in the writer and reader with `Engine::add_dictionary`. Each dictionary is immutable. By default one dictionary can occupy up to 8 MiB and the set registered on an engine can occupy up to 16 MiB. The same set limit applies to a retained manifest. Repeat `--dictionary FILE` on `ccpack unpack`, `verify` or `range` when segments use different dictionaries. Registration returns its SHA-256 identifier. Set `Options::with_dictionary` to bind that identifier. Keep a protected copy while any retained data depends on it. Material embedded in dictionaries can expose the underlying samples.

Space comparisons charge the dictionary and its reference by default. Use `dictionary_already_available` only when its full cost is accounted for elsewhere. `Engine::inspect` reports framing and payload sizes. Its total is unknown until the required dictionary is available. A successful inspection does not imply successful recovery.

## Limits

The engine bounds declared block sizes, encoded output, expansion, dictionary size and the library's block buffers. The block time limit rejects late results cooperatively. It cannot interrupt running native or application code. Codec workspaces, training overhead, retained dictionaries, caller scratch and the operating system have their own costs. Limit worker memory, concurrency and execution time separately. Install only trusted methods and use a restricted worker process for expensive or untrusted format handling.

An embedded checksum detects accidental corruption. Supply the independently trusted original identity to `decode_verified` for a complete verified result. Authorize reads separately.

## Streams and random access

Use `Engine::pack` with any `Read` and `Write`. Store the receipt in a separately protected catalog. Keep a copy of any required dictionary. A smaller block reduces how many bytes must be decoded for a small request. A larger block can compress better and needs fewer index entries. Each adds 44 bytes plus the framing of the block itself.

`unpack_to_staging` accepts an optional expected original identity. Use a private temporary file or a transactional sink and discard on **any** error, including a final flush error. A valid prefix can be followed by damage, the wrong contents or a cancellation. Publish only after success. For a CLI restore replace the uppercase arguments in the examples with separately trusted hexadecimal values. Keep the destination directory private. The command refuses replacement. Durability after power loss depends on filesystem and directory synchronization outside the library.

`open_archive` pins the receipt's index root. `read_range(start..end)` uses an exclusive end and returns the number of intersecting chunks and stored record bytes including length prefixes. Opening separately reads 88 bytes plus 40 per entry. `into_file()` exposes a verified `Read + Seek` interface for consumers such as ZIP readers. It caches one verified block. A consumer with a file handle can read all bytes, so grant one only for full-content access. A range read checks the requested span. Use full recovery to verify the original.

Default streaming limits are 64 GiB original, 80 GiB encoded, 262,144 chunks and 64 MiB per materialized range. A single block codec has its own scratch budget. Separately account for a stream buffer, current encoded block, index (40 bytes per entry plus vector capacity during streaming, with parsed offsets for seeking), one cached file block and any requested output. Set lower limits on constrained devices. Use `Control::until` for a whole operation deadline or share a clone to cancel. Reads check between short reads and on retries. Bound individual I/O calls, writes and codecs at the host as they cannot be interrupted in progress.

## Delivery policy

Calibrate outside the interactive path. A candidate names a real, available approach and its full cost for **one authorized task** on a particular class of client, cache state and route. Perform permission checks separately before offering paths. Keep method IDs stable across runs. Bind the view request digest to the same scope, revision, page or time, region, use and evaluation scale. A higher quality score must be demonstrably suitable for a lower requested minimum on that scale. Use distinct requests for incomparable guarantees, such as pixel accuracy versus thumbnail quality.

1. Sample from the beginning of the request to usable output. Include retrieval, any work on the critical path, transfer, verification and rendering. Record first useful output and completion as separate tasks. `Timing::from_samples` sorts samples and uses nearest ranks. Record the sample size, client, cache state and measurement period.
2. Supply measured end-to-end median and p95 with `link: None`. For **modeling only**, supply local times and a `Link`. It adds bytes divided by bytes per second, rounded up to a nanosecond, plus serial round trips. It assumes fixed transfer cost, no overlap or congestion. Use actual request timings to validate it. Adding separate stage percentiles is not a measured end-to-end percentile.
3. Charge all relevant transfer and retained bytes. For a read, measure actual backend I/O and include dictionaries that need fetching. For storage, compare equivalent lifetimes including required originals, variants, manifests, indexes and copies. Share costs consistently across the same set of revisions. A zero value means zero. Missing peak or backend measurements disqualify a candidate when a corresponding ceiling applies.
4. `Policy::choose` excludes incompatible paths and paths that miss absolute limits. The deadline applies to estimated or measured p95. Use separate runtime timeouts. Fastest eligible median and p95 set **independent** baselines. Default headroom is 1,000 basis points, or 10% on each. Round down at nanosecond resolution. A pin must clear those same checks.
5. Minimize transfer bytes or retained bytes. Break ties by the other cost, lower p95, lower median and stable path name. Inspect the first rejection for each path. `NoFit` distinguishes absent choices, incompatible percentile limits and failed pins. Never weaken fidelity to force a result.
6. `Policy::calibrate` requires a winner to qualify in every supplied window. It adds costs across equally weighted runs, then breaks ties by worst p95 and worst median. Keep a held-out run, recheck under drift, and refresh the profile when workload conditions change. If no path reliably fits, report it or use a separately authorized fallback. An unwrapped original can be a legitimate candidate, especially for very small messages.

### Choose a set of stored representations

If different requests need different layouts, buying every per-request winner can waste space. Use `policy::sets::Planner` offline. Keep inventories, timings, costs, eligibility lists and recommended assignments private to the trusted host. Describe comparable **authorized** alternatives for each task. Repeat that task with the identical request in each measurement window. Keep the same representation ID across windows **and tasks** for a single choice. Different preparations, codecs or layouts need their own IDs. A missing or unavailable offer in any window disqualifies it for that task.

```rust
use custom_compression::{Engine, Identity, library::Scope};
use custom_compression::policy::{Candidate, Delivery, Policy, Timing, Window, sets::*};
use std::time::Duration;

let source = Identity::of(b"two pages");
let common = [Object { scope: Scope(7), identity: Identity::of(b"shared data") }];
// The private charges include each layout's own overhead.
let catalog = [
    Representation { id: "first", unique_bytes: 2, objects: &common },
    Representation { id: "second", unique_bytes: 3, objects: &common },
    Representation { id: "both", unique_bytes: 18, objects: &[] },
];
let duration = Duration::from_millis(1);
let t = Timing { median: duration, p95: duration };
let a = Delivery::Range { source, offset: 0, len: 4 };
let b = Delivery::Range { source, offset: 4, len: 5 };
// Illustrative costs. Supply the complete standalone retained cost in every offer.
let left = [Window { request: a, candidates: &[
    Candidate::new("first", a, t, 4, 13), Candidate::new("both", a, t, 4, 18)
]}];
let right = [Window { request: b, candidates: &[
    Candidate::new("second", b, t, 5, 14), Candidate::new("both", b, t, 5, 18)
]}];
let tasks = [
    Task { id: "left", policy: Policy::default(), windows: &left },
    Task { id: "right", policy: Policy::default(), windows: &right },
];
let plan = Planner { max_retained_bytes: 16, ..Default::default() };
let result = plan.plan(&Engine::default(), &[], &catalog, &tasks)?;
assert_eq!(result.single.unwrap().retained_bytes, 18);
assert_eq!(result.plan.unwrap().retained_bytes, 16);
assert_eq!(result.all_bytes, 34);
# Ok::<(), custom_compression::Error>(())
```

* Supply the private cost of each choice and every dependency, including metadata, manifest, catalog pin, dictionary, original and view where applicable. Represent shared storage by the identity of the actual stored bytes in a host-approved sharing scope. Repeated references cost one copy per scope. Equal content in separate stores still costs separate copies. Use distinct accounting scopes or private charges. The host checks identity, independence of recovery and permission to share. The planner cannot infer them.
* Pass always-retained objects in the second argument. Include them in a representation's own list when it uses them. Each candidate's `retained_bytes` must equal its private charge plus its distinct dependencies, including any such overlap. Its policy checks that standalone amount. The planner checks the union with always-retained objects against its separate ceiling. Inspect `required_bytes`, `all_bytes`, `single` and `independent` for comparisons without that collective ceiling.
* Each window applies the ordinary gates **before** storage selection, using all offered alternatives. A policy pin never changes the time baselines. Eligible options must pass every window. The search minimizes total stored bytes, then representation count, then the sorted IDs. Within that set each task picks its first eligible option in calibration order. A task can prefer the lowest transfer cost among the stored choices. Use explicit ceilings for hard requirements.
* `sets::NoFit::Uncovered` means some task has no stable option. Inspect the empty eligibility lists and replay `Policy::choose` on the original observations for rejection reasons. `Storage` means coverage exists but costs too much. A planning error never yields a provisional plan. Recheck costs and rights on any inventory, workload or permission change. Check live rights again at delivery. No choice installs a layout, releases bytes or retires data.
* Limit inputs to 64 representations, nonempty IDs of at most 255 UTF-8 bytes and, by default, 262,144 events. Count each task, window, candidate, representation and object occurrence before deduplication. The default 4,194,304 search steps cover grouping distinct task masks and storage terms, visited nodes and their examined masks and terms. Sorting, validating input and preparing the report use the event limit. Set the engine's working limit for cumulative scratch and result vector capacity. Allow for the input, allocator overhead and stack separately. The search can be exponential when many alternatives interact. Engine cancellation and deadlines apply at checkpoints.

### How much should a host prepare in advance?

Use `policy::preparation::Planner` for a set of independent outputs with a shared storage ceiling and a single setup allowance. It can combine live delivery for an occasional order with separately prepared copies for popular pages, thumbnails or clips. If several outputs can depend on the same optional stored objects, use the inventory model in `policy::sets` to measure that sharing separately. This planner prices each selected method independently.

1. Choose one horizon, for example the lifetime of immutable revisions between refreshes. List every required task and its expected positive request count. The count multiplies transfer bytes only. Use separate tasks for different grants, recipients or outputs when they require different retained copies.
2. Supply the same request in each observation window for a task. Declare a stable method ID for each alternative and a one-time setup price in `Method::preparation`. Include creation, verification, reservations and other preparation that must be paid once. Use zero for ordinary live work. If setup blocks the first request, also test first-use latency before relying on a warm measurement.
3. Supply every comparable measured candidate. Include all request, receipt, response and dependency bytes in `transfer_bytes`. Inventory mandatory storage once, then give each candidate that same base plus the incremental bytes for its method. Count any necessary sidecars, reusable encoder state or indexes according to the policy being compared. Within a task and method, the offered delivery and byte charges must stay fixed. Timings, availability and measured resource use can vary. A missing method in a window cannot qualify.
4. Call `planner.plan(&engine, required_bytes, &tasks)`. The ordinary policy first applies its per-task hard constraints, median and p95 limits, and pin independently in every window. The shared budget cannot remove a faster eligible reference and silently give other methods a looser allowance. To study a genuinely different client with only live capabilities, collect and label a separate live-only comparison.
5. Inspect the result before scheduling any preparation. `independent` combines the individual policy winners before shared ceilings. Each task's `eligible` lists those choices in rank order. The complete plan minimizes expected transfer first, retained bytes second and total setup third. After those ties it uses stable earlier prefixes and independent method ranks. `selected` is set only for a complete plan. This is a forecast. Recheck rights, dependency availability and actual budgets when preparing or releasing any bytes.

| Outcome | Meaning | Host action |
| --- | --- | --- |
| `NoFit::Uncovered` | At least one task lacks a method meeting every measured window. | Inspect missing observations and per-window rejections with `Policy::choose`. |
| `NoFit::Budget` | Each task has options. Every combination exceeds storage or setup. | Revisit capacity, horizon or available representations. Keep any existing separately qualified service. |
| `Err` | Invalid or inconsistent inputs, cancellation, arithmetic overflow or insufficient resources. | Handle the error explicitly. There is no usable recommendation. |

For a covered catalog, `lower_bounds` includes the least retained bytes and the least setup time achievable separately. These can come from different assignments. `budget_failure()` distinguishes storage alone, preparation alone, both minima too high and a combination that cannot fit even though each minimum fits separately. For example, one method might use a spare byte and need 15 ms of setup while another uses 12 spare bytes and needs 4 ms. With one spare byte and 4 ms neither method works. Raising just the storage ceiling to 12 bytes would allow the second one.

The default work limits are 262,144 declarations and observations combined and 4,194,304 search steps. Each task, method, window and offered candidate counts once. Count one step for each eligible method when computing lower bounds, then one per candidate extension, prefix query probe and prefix update. A plan can finish in the first pass if the lowest transfer choices fit or if an unavoidable cost exceeds a ceiling. The engine's working cap conservatively charges all result and scratch vector capacity, including earlier released vectors. Planning also uses bounded stack space and sorting. For a layer of `n` possible extensions allow order `n log n` work. Cancellation is cooperative between operations. A single sort can finish first. The number of surviving combinations can grow exponentially. Split by truly independent budgets or reduce the catalog when necessary. Never call an arbitrary partial result optimal.

Use the [measurement checklist](capabilities.md#measure-before-rollout) to compare assumptions. Recalibrate on new client capabilities, workload mix, revision churn, contention, links, quality thresholds, cold starts or significant drift in either time percentile. Measure the extra bytes actually retained over the same lifetime, especially when mandatory originals coexist with compressed layouts.

## Structured data and extensions

Generic transforms operate on exact byte layouts. With `Options::with_transform`, the block encoder applies the selected filter before compression. Require a codec to keep the requested pair even on growth. Otherwise the writer compares with storing the raw bytes. A compressible transformation can still lose to a different codec or to the same codec without filtering. Use offline calibration to compare them. Align fixed-width input and stream segments with complete words. The default intermediate byte limit is 32 MiB, also subject to the block working budget. A filter can require its worst-case bound during encoding.

Use `Engine::encode_sections` to assign a different built-in transform to each interval. Sections cover one bounded input exactly. Candidate costs include the table. Use `segment_writer` when batches need independent reads. It accepts contiguous segments and section plans and returns a receipt on `finish`. `segment_writer_bounded` reserves the index and footer under an additional output ceiling. With a known source identity, `finish_verified` checks the whole input before writing the footer. On any failure discard the entire stage. `ArchiveReader::decoded_span` uses the trusted index to report which original blocks a range will decode, even if the read would exceed a limit. A read checks that work before touching the payload. `read_segment` checks the block before calling the supplied validator. Return an owned result or process it synchronously. The counter example shows an independent serializer with its own framing, schema and value reader.

```sh
cargo run --locked -p custom-compression --no-default-features --example counters
```

Register a trusted custom `Transform` through `Engine::register_transform`. Implement a conservative `bound`, a forward transform and its exact inverse. Provide a distinct site ID, keep the decoder available and test old examples when upgrading. Extensions run in process with the privileges of their caller. The engine verifies custom encodings before returning them.

### Keep a site method recoverable

Run the [complete extension example](../examples/site_runs.rs) in the core crate with no compression dependency enabled.

```powershell
cargo run --locked --offline -p custom-compression --no-default-features --example site_runs
cargo test --locked --offline -p custom-compression --no-default-features --example site_runs
```

The example reserves codec ID `0x9001` in two local engines for one demonstration. It represents a run of equal bytes by a positive one-byte count followed by the byte value. A run longer than 255 continues with another pair of the same value. An equal neighbor is valid only after a count of 255. Reject an odd payload, zero counts, noncanonical splits and any underfill or overrun. A worst case of `2 × input length` bytes covers every value changing. The codec uses no additional heap memory, dictionary or previous block. It offers whole-block reconstruction. Use an index of independent blocks for selective reads.

A 259-byte mask becomes an eight-byte payload and a 68-byte CCB1 block. The [compatibility fixture](../vectors/site-runs.ccb) is written independently in [Python](../tools/vectors.py). Store the fixture with the encoder version and keep a matching decoder. The example first demonstrates rejection by an ordinary reader, then validates the block with a fresh registered reader and exports a 319-byte Store block for independent recovery. It also checks the fallback for three nonrepeating bytes. This is an interoperability example. Compare the full price against ordinary output on your own workload before keeping an extension.

Use `Options::require` to test an exact method. Use `Options::prefer` when the built-in size fallback is acceptable. A real encoder failure, missing method or resource error still needs explicit handling. A compatible encoder can improve its decisions while old outputs retain their meaning. An incompatible representation needs its own ID, specification and migration plan.

### Integrating a serializer

Keep serialization and semantic validation in the calling application. Preserve the exact encoded input, including field order, spelling, signs, padding and version markers. Use `Engine::decode_verified_cow` or `Engine::decode_verified_into` with a trusted identity, then validate the recovered message against the expected schema and scope. A matching digest alone cannot establish either.

Align indexed segments with independently valid messages or pages. If a range lacks the schema or context needed to interpret its bytes, fetch that dependency under a separate permission check. Benchmark small messages against sending the authorized data unchanged. See [counters](../examples/counters.rs) for a self-contained reader.

## Retaining revisions

Give the host a `Library` with a dedicated engine and trusted `Store`. Treat direct store access, registry installation, all callbacks and ingestion as privileged. The read API enforces the host's callback. A person able to access the store directly can bypass that API. Keep keys, pins, file sizes and deduplication statistics private. Use separate isolation scopes, encryption and access controls as needed. If the host permits a dictionary only within one scope, use a separate engine and storage policy for that scope.

- `retain` accepts nonseekable input. Check an independently expected identity when available. `retain_with` can choose different block codecs at trusted offsets. A dictionary used by a block is copied into the same scope. Set the per-dictionary and cumulative dictionary limits deliberately, by default 8 and 16 MiB. The default metadata cap is 16 MiB.
- Use `Boundary::Whole` for one bounded object. Use `Fixed` for predictable access, `Ends` for known member or section ends, and `ContentDefined` with the default `cdc` feature to try [FastCDC 2020](https://docs.rs/fastcdc/5.0.0/fastcdc/v2020/struct.FastCDC.html) after insertions. The last uses even minimum, average and maximum sizes. A useful test is 16, 64 and 256 KiB. Compare actual access and metadata costs before enabling a path for a class of files.
- Keep `Retained.pin` in protected, transactional catalog storage. A successful retry of the same immutable manifest adds zero bytes. Changing its contents or encoding under the same revision key conflicts. Use a new revision or a managed migration. A failed or interrupted operation can leave unreferenced objects. Check the catalog before deciding whether to retry a write whose response was lost.
- Every revision has a full manifest. Deduplication compares exact encoded block bytes. Differently encoded copies of an identical original can occupy different storage. `added_bytes` counts newly created object bytes. `referenced_bytes` charges repeated blocks repeatedly. Include filesystem overhead, interrupted writes, catalog entries, backups and replicas separately.
- `reader` binds a pin and an authorization callback without looking up data. Approve only the exact operation and revision. Deny unknown operations. Check authority again at the host's release or network boundary, particularly when permission can change during an I/O call. Verify the complete original with `restore` within the range allocation cap, or `restore_to_staging` for large objects. Never publish intermediate data on error. Range counts separate block bytes and newly fetched dictionary bytes. Charge the manifest read as well.

`MemoryStore` is volatile. The `file-store` feature adds a directory-backed implementation with an exclusive [file lock](https://doc.rust-lang.org/std/fs/struct.File.html#method.try_lock). Use a private dedicated directory on a trusted local filesystem. All writers and readers must cooperate. Platform behavior varies. The backend checks existing files, syncs staging files and publishes through [persist_noclobber](https://docs.rs/tempfile/latest/tempfile/struct.NamedTempFile.html#method.persist_noclobber). It syncs the directory on Unix. Test permissions, recovery, directory durability and power-loss behavior on the deployment filesystem. The library provides no distributed locking or transactional catalog service. An interrupted publish may leave an extra staging name. Recover from known pins and keep independent backups.

### Share one exact file across layouts

Independent boundaries often help different tasks. If the file already contains compressed media, ordinary whole-block sharing can still leave several almost complete copies. A `SourceStore` provides a read-only backend for one independently pinned layout. One immutable, access-controlled original can serve several such backends when the scope, revision and original identity **all** agree. Use separate supplemental stores and trusted pins for distinct manifests. Only verbatim, untransformed Store frames can use this placement.

```rust
use custom_compression::{CodecId, Engine, Options, library::*};
use std::io::Cursor;
let id = Revision { scope: Scope(9), item: 4, version: 2 };
let owner = |r, a| r == id && matches!(a, Access::Original | Access::Retain);
let data = b"abcdefgh12345678";
let mut file = Vec::new(); // Use a fresh, private file for a large original.
for size in [4, 7] {
    let mut old = Library::new(Engine::default(), MemoryStore::default());
    let plan = Retention {
        boundary: Boundary::Fixed(size),
        encoding: Options::require(CodecId::STORE),
        ..Retention::default()
    };
    let pin = old.retain(id, &data[..], plan, &owner)?.pin;
    let caps = SourceLimits::default();
    let mut extra = MemoryStore::default();
    let reader = old.reader(pin, &owner);
    let layout = if file.is_empty() {
        reader.stage_source(&mut file, &mut extra, &[], caps)?
    } else {
        // Verify the same original as part of staging a second layout.
        pin.original.verify(&file)?;
        reader.stage_source(std::io::sink(), &mut extra, &[], caps)?
    };
    let engine = Engine::default();
    let store = SourceStore::open(&engine, layout.binding, &layout.index,
                                  Cursor::new(&file), extra, caps)?;
    store.verify_source()?;
    let library = Library::new(engine, store);
    let grant = |r, a| r == id && a == Access::Range { start: 3, end: 8 };
    assert_eq!(library.reader(pin, &grant).read_range(3..8)?.bytes, b"defgh");
}
# Ok::<(), custom_compression::Error>(())
```

1. Use fresh private staging. Require live `Retain` and `Original` grants and a `View` grant for each explicitly selected view pin. The sink receives **all** original bytes. Staging verifies complete selected outputs and copies their dependencies. No other recipes are included. Discard all partial results on any failure. Keep existing stores intact.
2. Make all outputs durable and reopen with the independently protected `SourceBinding`. Verify the raw original with `verify_source` and check the original and every selected view through a fresh reader before publishing the catalog together. Recheck the grants at publication. Keep the original, [index](format.md#cmi1-optional-source-index), supplemental store and catalog under trusted storage control with independent backups. A view-only client must never receive these files.
3. Use one independent seek cursor per layout or worker. Separate file opens work. Cloned handles with shared cursor positions are unsuitable. A handle serializes source reads internally. The engine's cooperative cancellation state at open is retained. Use the same engine configuration for the serving library. The backend retains the authenticated manifest. Reload on any change to a pin, source, trust or storage. A direct `Store::get` is a privileged fetch of **unverified** bytes. Only a normal authorized reader checks their stored and decoded identities.
4. Count the raw file once per approved sharing boundary. For each layout add `stats.added_bytes` from a fresh supplemental store, the encoded index, 40 bytes of trusted index identity, the ordinary pins and host overhead. `offered_bytes` charges repeated writes too. A transformed or compressed original can make this option larger than ordinary retention. Price both. `ReadStats` still counts logical stored frames and metadata. A mapped fetch uses the frame length minus 60 source bytes. A cached manifest fetch uses no additional file bytes. Meter the backend to measure actual I/O.
5. `SourceLimits` adds limits for the index, combined manifest and lookup allocations, view count, total verified view bytes, decoded work and supplemental writes. Ordinary engine limits still apply per block, manifest, dictionary set and view. Charge the resident table with `table_capacity_bytes`, plus catalog data, fixed fields, recipe and decode work, other handles and any caches. A partial read authenticates its dependencies. It cannot establish that unused or duplicate raw extents are intact. Periodically run both the raw audit and independent [recovery](recovery.md#recover-from-a-shared-original). Do not retire a shared file while any layout, hold or backup depends on it.

A view literal has its own physical dependency in this placement. A mapped original can have the same bytes. An audit of the view still checks the retained literal. A custom wrapper around `SourceStore` must forward `Store::get_literal` as well as `get`. The default method works for stores that use one physical block for both roles. Use a fresh reader without a session when auditing stored objects.

### Read a compact file in place

Use a [compact file](format.md#ccl1-compact-file) when one layout should travel or remain in storage with all its original compressed blocks and selected approved views. A drawing can retain highly compressed geometry without a second raw copy. A movie can keep its original and a recipe for playback. Open the directory once and reuse the same ordinary reader interfaces. For many versions or alternative layouts, compare the cost of duplicating objects across files with an ordinary store or a [shared original](#share-one-exact-file-across-layouts).

```rust
use custom_compression::{Engine, library::*};
use std::io::Cursor;

let rev = Revision { scope: Scope(6), item: 42, version: 3 };
let owner = |r, a| r == rev && matches!(a, Access::Retain | Access::Original);
let mut input = Library::new(Engine::default(), MemoryStore::default());
let pin = input.retain(rev, &b"north shelf"[..], Retention::default(), &owner)?.pin;

let mut private = Cursor::new(Vec::new());
let limits = CompactLimits::default();
let layout = input.reader(pin, &owner).stage_compact(&mut private, &[], limits)?;
// In production protect the binding in the trusted catalog before serving.
let engine = Engine::default();
let store = CompactStore::open(&engine, layout.binding, private, limits)?;
assert_eq!(store.verify_storage()?, layout.file_bytes);
let mounted = Library::new(engine, store);
let grant = |r, a| r == rev && a == (Access::Range { start: 6, end: 11 });
let reader = mounted.reader(pin, &grant);
assert_eq!(reader.read_range(6..11)?.bytes, b"shelf");
assert!(reader.restore().is_err());
# Ok::<(), custom_compression::Error>(())
```

* Give `stage_compact` an empty, private, readable and writable seekable destination. For disk use `File::options().create_new(true).read(true).write(true)`. Supply each selected view pin exactly once. The producer needs live retention and original rights plus access to each view. The writer reads back the file, verifies stored dependencies, and checks the complete original and each selected output. An error may leave private bytes. Discard that attempt.
* Make the file durable and publish its binding and the approved pins together only after final grant checks. Keep a separate backup. Never send the compact file or the catalog to a view-only recipient. For a disconnected client authorized for just some outputs use a [job pack](#offline-work).
* `CompactStore::open` reads the authenticated directory and checks length. A trusted backend can run `verify_storage` to reread every physical object. Repeat full logical recovery after changing readers. An interactive range or playback request can instead check just the required objects. Recheck actual grants and accepted revision on each call. Keep the file immutable and use independent cursors per worker or share one serialized handle.
* `CompactLimits` caps file length, directory bytes, table construction, view count, total view output, source bytes fetched during staging and cumulative decoded block bytes during the read-back pass. Normal engine limits still apply per block, manifest, recipe and operation. The table limit includes directory capacity, temporary parsed declarations and lookup vectors. Opening a compact file visits the recipe instructions directly in the directory. It reserves object slots for literal frames and no slots for source references. Ordinary view reads still charge their own parsed tables separately. Count separately the input object's temporary buffer, read-back reader tables, output or decoder scratch, codec internals, fixed fields, the file handle and operating system cache. `table_capacity_bytes` reports the retained vectors on one mount.
* Charge the complete file, including its directory, plus a 32-byte digest, a 116-byte source pin, 260 bytes per selected view pin and the cost of securing the catalog. The receipt reports physical length, directory length, distinct object count, input store bytes, logical view bytes and decoded work. A frame shared by both roles requires checking each role on input, even when the destination holds only one copy. There is no automatic deduplication between compact files.

See the [operator instructions](recovery.md#recover-a-compact-file) and the [synthetic writer](../examples/recovery_cases.rs).

## Choosing chunk ends from read patterns

Use `library::BoundaryPlanner` offline when an application repeatedly requests particular byte ranges. The input consists of the original length, strictly increasing required ends (the length is optional) and private nonempty `WeightedRange` values. Translate approved view references into original coordinates first. Exclude newly generated bytes. Keep observations and resulting cuts within the same trust boundary. Offsets themselves can suggest which portions are popular.

```rust
use custom_compression::{Engine, Identity, library::*};
let engine = Engine::default();
let source = b"HEADabcdefghijklmnop";
let reads = [
    WeightedRange { range: 6..9, weight: 30 },
    WeightedRange { range: 4..20, weight: 1 },
];
let planner = BoundaryPlanner {
    max_block: 16,
    read_charge: 8,
    chunk_charge: 16,
    ..Default::default()
};
let plan = planner.plan(&engine, 20, &[4], &reads)?;
assert_eq!(plan.ends, [4, 6, 9, 20]);
let baseline = planner.evaluate(&engine, 20, &[4, 20], &reads)?;
assert!(plan.cost.score < baseline.score);
let revision = Revision { scope: Scope(6), item: 1, version: 1 };
let mut library = Library::new(engine, MemoryStore::default());
let saved = library.retain(revision, &source[..], Retention {
    boundary: Boundary::Ends(&plan.ends),
    expected: Some(Identity::of(source)),
    ..Default::default()
}, &|r, a| r == revision && a == Access::Retain)?;
assert_eq!(saved.chunks, 4);
# Ok::<(), custom_compression::Error>(())
```

Each intersected chunk contributes its full decoded length and a fixed read charge, multiplied by the weight of the request. Add a storage charge per retained chunk once. Use consistent units. A 50 µs call at an observed 1,000 decoded bytes per µs corresponds to a 50,000-byte read charge. The default zero assumes no fixed latency. The default storage charge of 100 counts one dictionary-free block envelope and manifest entry. Increasing every weight also increases the relative importance of reads over storage. This model omits cache hits, compression, deduplication, manifest reads and all fixed per-request costs. Use `evaluate` with unseen ranges and the final ends. Measure actual authorized reads, storage and time before adoption.

Candidates are the two file edges, required ends, read endpoints and maximum-size cuts from the left of each required interval. The effective maximum also leaves room for Store framing in the encoded-block and working budgets. The count cap covers the manifest and uncompressed storage, including the 92-byte header. This reserves a plain fallback. Recheck limits with the actual codec, any dictionary and each reader. Use existing fixed or format-specific layouts when they perform better. Adjust sizes or exclude misaligned endpoints when an optional transform requires intact records.

The exact search is over **these candidates**. For each possible final chunk it combines the best prefix with the weighted cost of the chunk. It cannot cross a required end. Equal scores favor fewer chunks, then earlier previous offsets starting from the right. If the optimum exceeds the chunk cap, a second pass tracks each feasible count. Since all costs are nonnegative, discarding a prefix whose score exceeds `u128` cannot discard a representable solution. If every feasible layout exceeds the score range, planning returns an error.

Default search limits are 262,144 endpoint events before merging and 4,194,304 predecessor checks across both passes. Scoring an existing layout bounds end count and twice the observation count separately by the event limit. Sorting costs O(events × log events). A sweep counts intersections in constant time per edge. The first search keeps one state per point. The second can require (cap + 1) times as many states. Cumulative vector capacity including the returned ends is limited by `max_working_bytes`, excluding caller data, stack and allocator overhead. Exceeding a budget returns an error without approximate cuts. Engine cancellation and deadlines are cooperative. Sorting and individual allocations cannot be interrupted.

### Limit the cost of reads in unfamiliar regions

A training trace can leave large unobserved areas. Use `plan_guarded` if a request there must not decode an entire large chunk. Each byte belongs to the union of the weighted ranges or is unobserved. Every chunk containing **any** unobserved byte must fit an additional positive maximum. Larger chunks are allowed where observations cover the entire chunk, even across distinct, adjoining reads. Weights influence the cost, never the coverage test.

```rust
use custom_compression::{Engine, library::*};
let engine = Engine::default();
let reads = [
    WeightedRange { range: 4..8, weight: 10 },
    WeightedRange { range: 7..10, weight: 5 },
    WeightedRange { range: 10..12, weight: 1 },
];
let planner = BoundaryPlanner {
    max_block: 16,
    chunk_charge: 10_000,
    ..Default::default()
};
let plan = planner.plan_guarded(&engine, 16, &[], &reads, 4)?;
assert_eq!(plan.ends, [4, 12, 16]);
# Ok::<(), custom_compression::Error>(())
```

With effective maximum `B` and smaller guard `G`, the extra candidates are multiples of `G` measured from the most recent required cut (or zero), strictly inside unobserved spans. A read endpoint is already a candidate. An ordinary size cut does not restart this grid. Count each new position once against the event and memory budgets. A fully observed file or a guard at least `B` has the ordinary plan. Overlapping or adjacent observations do not create gaps. A single whole-file observation disables the extra protection everywhere. Exclude such observations when modeling a workload specifically for selective reads.

For one contiguous nonempty original read of `n` bytes, charge the full intersecting chunks once each. Only the first and last chunks can include extra bytes. Add at most `G - 1` at an end whose outermost requested byte is unobserved, or `B - 1` at an observed end. A read with **both ends unobserved** therefore decodes at most `n + 2 × (G - 1)` bytes, even when it crosses a covered area. A previously unseen request within a covered region still has the ordinary bound. Count disjoint view spans separately, especially when an intervening literal makes the reader fetch the same block twice.

For example, a reader with a 192 KiB decoded work budget retrieving a single 64 KiB original interval can use a 64 KiB guard when both outermost bytes are unobserved. Even at the worst alignment the interval decodes at most 196,606 bytes. For **all** such intervals, set the global maximum to 64 KiB. In general, when a work budget `W` covers the requested length `n`, a sufficient maximum at both ends is `1 + floor((W - n) / 2)`. Round down for alignment. For a particular interval, use `evaluate` on the actual layout with one observation of weight one and inspect `weighted_bytes` before the authorized read.

This limit controls decoded bytes in the proposed original layout. It cannot promise a time, bound decoder workspace, cover a separate view literal or account for metadata, dependencies and additional fetches. Planning can fail under the limits, including the maximum chunk count. `evaluate` remains the unguarded cost of the submitted ends. Check storage, preparation and real median and p95 before choosing the policy.

## Mixing regions inside one block

A **section** changes how part of a block compresses. Reading even one byte still requires the full block. Separate chunks let a reader avoid unrelated bytes or reuse identical chunks across revisions. A group shares one header, one codec and one verification. Use a group when the fields are usually wanted together. Keep frequently requested small regions independently accessible.

Use `retain_planned` to select a `ChunkPlan` for each actual chunk. The callback replaces the ordinary encoding setting. `RegionMap` helps with contiguous fixed-width arrays that cross arbitrary chunk ends.

```rust
use custom_compression::{Engine, Identity, Options, TransformId as T, library::*};
# fn main() -> custom_compression::Result<()> {
let mut data = b"series-v1".to_vec();
let start = data.len() as u64;
data.extend((0..1024u32).flat_map(u32::to_le_bytes));
let expected = Identity::of(&data);
let fields = RegionMap::new(expected.len, [(start..expected.len, T::PACK32)])?;
let revision = Revision { scope: Scope(8), item: 21, version: 3 };
let permit = |r, access| r == revision && matches!(access, Access::Retain | Access::Original);
let mut library = Library::new(Engine::default(), MemoryStore::default());
let receipt = library.retain_planned(
    revision, data.as_slice(),
    Retention { expected: Some(expected), boundary: Boundary::Fixed(1024), ..Default::default() },
    &permit, |chunk| fields.plan(&chunk, Options::default()),
)?;
assert_eq!(library.reader(receipt.pin, &permit).restore()?.as_ref(), data);
# Ok(()) }
```

Use absolute byte ranges, in order, with no overlaps. Each must span whole values of a supported width. Gaps and fragments of values at chunk ends are plain. The block can still compress them. A map holds at most 4,096 ranges. The per-block section count including gaps also cannot exceed 4,096. Use `ChunkPlan::Block` to choose an ordinary policy. For variable-width fields, supply exact positive lengths and built-in transforms in `ChunkPlan::Sections` when the field boundaries are known. Use no outer transform. The plan must cover the whole input block. Bad hints, nested sections and invalid transformed values fail. A valid plan can fall back to Store on expansion under ordinary automatic settings. A required codec has to succeed.

For approved views, pass `LiteralPlan { block_size, choose: &mut |chunk| fields.plan(&chunk, options) }` to `prepare_view_planned`. Here offsets are in the **complete view**, including original spans. Each literal piece begins a fresh block, and only new literal blocks increment the index. A view cannot introduce dictionary dependencies in its literals. The host must bind a trusted producer to the correct immutable input, enforce resource caps on its callbacks and recheck publication rights. Maps, plans, their allocations and callback time belong to the host. The engine still checks block limits and validates reversibility. An error can leave unreferenced private objects. Do not publish without a successful pin.

## Views, reuse and completion

A privileged service can call `prepare_view` only with both preparation and original permission. Bind the source pin, producer version, request, intended fidelity and the **independently approved output identity**. A recipe may refer to exact original spans and new literal bytes. The library verifies their assembled identity before publishing metadata. It cannot judge redaction, legibility or permission. Inspect the complete result, including embedded metadata and hidden objects. Never let an untrusted caller submit spans as a viewing request.

Save the returned view pin separately. Approve `Access::View` for its exact recipe digest and source revision. A page or region can be delivered without granting arbitrary range access. `view` verifies the complete approved result. `view_range` checks the recipe, source manifest and only the necessary blocks. The output is a range of the **view**. `view_to_staging` can handle a whole view beyond the in-memory range limit. Stage privately and discard on any error.

Use `Library::view_options()` to start with the engine's default literal settings. `prepare_view_with` takes a `StreamOptions` before the authorization callback. It can set an explicit encoding and a smaller positive block size for frequent random reads. The size must fit the engine limits. Use complete transform units and portable codecs where recovery requires them. External dictionaries are forbidden on literals. Source links are unchanged. Changing the physical recipe can require fresh approval even when the output identity stays the same.

For a player which can access the complete view, `into_view_file(pin, session, step)` provides standard Rust `Read` and `Seek`. `step` caps the bytes returned by a single read. Opening pins the two verified, immutable indexes in memory, with one additional 64-bit end offset per recipe link. Each operation, including a seek or cache hit, rechecks permission. Drop the handle on withdrawal, on logout and before switching users. Use a fresh handle and empty session to audit the backing store.

Use `ViewFile::read_range(start..end)` for a typed, checked interval up to the step and range limits without moving the cursor. The result reports that call's work. File totals include the initial metadata read. For derived work over a previously authenticated view, `Reader::check_view_access` rechecks cancellation, current access and source binding only. It does not read or authenticate the recipe. The optional formats crate uses this pattern to [locate approved page text and captions](capabilities.md#files-and-records).

The handle can keep one fully verified block between small reads. Both a literal and a source block entirely covered by one approved recipe link qualify. `with_buffer_limit(bytes)` sets a maximum allocation for this block (default 256 KiB, zero to disable). Failed reads or seeks clear the buffer and session. The private file buffer is separate from `Session` and does not count towards its reuse statistics. A session returned by `into_session` contains only previously delivered fragments.

The default 512 MiB work cap counts decoded blocks for each view and partial read. It can reject a small result assembled from many distant parts. Preparation conservatively charges every literal and accounts for displaced source blocks. Raise the cap explicitly for trusted long playback views. Full original recovery uses the cumulative original bound. The caller must limit total requests independently.

Use `Session::new(payload_bytes, entries)` for one authorized principal. Keep the cache in private memory, clear it on logout or policy changes and never serialize it for reuse by another user. A change of source pin or failed operation clears it. It retains exactly delivered subranges in decoded block coordinates. A later request still checks authority, the matching manifest and any recipe before using saved fragments. Cache hits can replace a missing backing read, so use a fresh session for a storage audit. The current implementation evicts oldest fragments first and preserves outstanding fragments during completion.

`view_in`, `read_range_in`, `complete` and `complete_to_staging` share a session. Even when all bytes are available, a complete download requires original permission and a fresh whole-file digest match. `ReadStats` distinguishes decoded bytes, newly read blocks, metadata, dependencies and bytes served by the session. The difference between output and reused bytes is a count of decoded payload, independent of how the host transports it. Network savings require a client that already has those exact authorized fragments. The library cannot revoke bytes that have already left the host.

A callback can cancel during the final immutable create. In that case an operation can report failure while the object exists. Recheck the catalog and retry the identical request after resolving the cause. The backend refuses different bytes at the same immutable key.

### Reuse a verified original manifest

For one exact range, `reader.read_range_in(span, &mut session)` reopens the manifest even on a session hit. When a server expects several requests for the **same immutable pin**, it can keep the checked table. A grant for one interval never permits any other interval. Use an independent current decision for each client request and keep the handle and all counters inside the trusted server.

```rust
use custom_compression::{Engine, library::*};
let revision = Revision { scope: Scope(24), item: 2, version: 8 };
let mut lib = Library::new(Engine::default(), MemoryStore::default());
let saved = lib.retain(revision, &b"head-0001-0002-private"[..], Retention::default(),
    &|r, a| r == revision && a == Access::Retain)?;
let authorize = |r, a| r == revision && matches!(a, Access::Range { start: 5, end: 9 });
let mut reader = lib.reader(saved.pin, &authorize)
    .into_range_reader(Session::new(1024, 8), 4096);
let first = reader.read_range(5..9)?;
assert_eq!(first.bytes, b"0001");
assert!(first.stats.metadata_bytes > 0);
let again = reader.read_range(5..9)?;
assert_eq!(again.stats.reused_bytes, 4);
assert_eq!(again.stats.backing_bytes(), 0);
assert_eq!(reader.stats().metadata_bytes, first.stats.metadata_bytes);
assert!(reader.read_range(10..14).is_err());
assert_eq!(reader.table_capacity_bytes(), 0);
assert_eq!(reader.into_session().bytes(), 0);
# Ok::<(), custom_compression::Error>(())
```

Opening is lazy. Each call checks the pinned revision and `Access::Range { start, end }` before use and again before releasing bytes. A denied first call loads nothing. Even an empty authorized range checks the manifest. On a miss, only verified requested bytes can enter the session. Use `Session::default()` to keep just the manifest. The first call's counters include opening the metadata. Subsequent calls using the same table record zero metadata fetches. `stats()` accumulates successful calls, including the initial charge. It cannot measure extra I/O on a failed attempt. Failure drops both the cached fragments and the table. Retrying after a new grant will reopen the manifest.

The second argument is a byte cap for the two retained vectors. `table_capacity_bytes()` reports their allocated element capacity, including the sorted dictionary index. Budget separately for the serialized manifest under `max_manifest_bytes`, session payload and entries, per-read dictionary data and decode work, output, inline fields and runtime overhead. The table bound is checked from counts before allocation and again on the resulting capacities. `max_range_bytes` limits the requested output and `max_read_work` limits newly decoded bytes on **each** operation.

A retained table can survive later loss of the backing manifest, just as session hits can survive missing blocks. This reader answers from previously verified immutable data. For a storage check reopen with a fresh reader and empty session and restore the complete original. Invalidate all handles when the host changes the source, principal, policy or storage trust. Check the live grant again at the actual release boundary if the host queues a result. Use separate permissions for approved views and complete originals.

### Borrow or fill a range

Choose how the caller needs to use each approved result. All three operations share the same range, work and authority checks. The checked slice is the entire permitted result. A session can contain other bytes from earlier requests.

* `read_range` returns a `PartialRead` with its own vector. Use it when the recipient always needs ownership.
* `read_range_cow` returns `RangeOutput<Cow<'_, [u8]>>`. A hit entirely inside one previously delivered fragment borrows that exact subslice. An empty request borrows an empty slice. A first miss, a partial hit, multiple fragments or a block boundary require an owned result. Full reuse can still require a copy. A first read on a new handle can borrow a fragment from a supplied session after authenticating the same pin. A live borrow prevents the next mutable use of the reader. Call `into_owned()` on the returned bytes to materialize them if necessary.
* `read_range_into` returns `RangeOutput<&[u8]>` tied to the caller's buffer. It can be used after the next operation on the reader. Provide at least the requested length and use **only** the returned prefix. A short buffer fails before block reads. Any error wipes the prefix written by this operation and invalidates the retained state. Earlier data outside that prefix can still be in the buffer. Discard the result on any failure. Keep scratch private per principal and clear it before reuse in a different trust context. Recheck access when handing off the result. A new grant cannot revoke bytes already handed out.

```rust
use custom_compression::{Engine, library::*};
use std::borrow::Cow;
let revision = Revision { scope: Scope(8), item: 40, version: 1 };
let mut lib = Library::new(Engine::default(), MemoryStore::default());
let stored = lib.retain(revision, &b"ref-1204-private"[..], Retention::default(),
    &|r, a| r == revision && a == Access::Retain)?;
let grant = |r, a| r == revision && matches!(a,
    Access::Range { start: 4, end: 8 } | Access::Range { start: 5, end: 7 });
let mut reader = lib.reader(stored.pin, &grant)
    .into_range_reader(Session::new(64, 2), 1024);
let mut scratch = [0u8; 64];
let first = reader.read_range_into(4..8, &mut scratch)?;
assert_eq!(first.bytes, b"1204");
let middle = reader.read_range_cow(5..7)?;
assert!(matches!(middle.bytes, Cow::Borrowed(_)));
assert_eq!(middle.bytes.as_ref(), b"20");
assert_eq!(middle.stats.reused_bytes, 2);
assert_eq!(first.bytes, b"1204");
# Ok::<(), custom_compression::Error>(())
```

Reusing output space saves the allocation of a separate result vector. Storage, decoding, session copies and metadata can need other allocations. A borrowed hit avoids the output copy too. Reading a missing byte can still require verifying the entire containing block.

## Offline work

Supply exact `Selection::Original` and `Selection::View` values from a trusted catalog. Call `Library::export_to_staging` with a single `Job`, a `StreamOptions` profile and a `JobGate`. Use a new private staging file. Discard it on failure, including a failed flush or late withdrawal. Store the resulting root and authorization record through a separate authenticated channel. Recheck access just before releasing the file.

- The gate's current status callback should verify the exact job and scope, return its current generation and an authoritative clock, and return `None` for revoked, unknown or unavailable authority. Set short lifetimes appropriate to the work. Change the generation when withdrawing access or superseding the approved revisions. Prevent clock and generation rollback outside this library.
- For export, check normal `Original` or `View` authority and the exact `OfflineOriginal` or `OfflineView` permission for this job. Deny other operations by default. An offline reader requires the corresponding offline permission. Listing and opening check every entry. Direct reads recheck the selected entry. Check the current generation again at the final handoff. Never grant site-wide access based on the scope alone.
- Prepare views before packing. Approve a view-only export only when its actual contents and identifiers are appropriate for the recipient. Deduplication stays inside a pack. An original is complete even if another entry contains a subset. A view does not need the original in order to play or display offline, though a player or reader for the output format is still necessary.
- Choose raw blocks for the smallest recovery build. Zstd and LZ4 require their respective decoder features. A reader does not need the encoder's serializer, transformation, dictionary or media tools. Block size controls read amplification and opportunities for repeated-chunk reuse. Prefer stable tool and codec versions when comparing reproducibility.
- Budget for every logical output occurrence, one catalog, a bounded block buffer, deduplication and lookup tables, and source reading. `max_chunks` bounds the number of entries and block references independently. `max_manifest_bytes` covers index plus footer. `max_read_work` is shared by all exported views and independently caps one offline range operation. Limit physical memory, deadlines and staging storage outside the process too.
- Use `Engine::open_job` with a protected root, `entries` for the catalog, `read_range` for a verified interval, `restore_to_staging` for one verified output and `verify` for every entry. Never publish bytes from an operation that failed. Reopening an interrupted export requires a new export from the approved selection. Immutable source data remains intact.

The CLI is a recovery aid for an **already authorized operator** in possession of the whole plaintext pack, a current trusted generation, a trusted root and a reliable clock. It cannot contact an authorization service. Access decisions imposed by a cooperative reader cannot revoke independent copies, guarantee device security or protect against tampering with the operator's clock. Restrict access to the pack itself. Use host-managed protection for storage and transport. Disallow offline copies if continuous control is essential.

```powershell
$root = '7e2472599a12162f791415bb8a12096ec87f9f62e7ac186aa44f829f25a1978b'
$job = @('--root', $root, '--scope', '12', '--job', '9', '--generation', '13')
ccpack job-list vectors/plain.ccp @job
ccpack job-verify vectors/plain.ccp @job
ccpack job-unpack vectors/plain.ccp first.bin 1 @job
```

Scope and job IDs are hexadecimal. Generation and entry numbers are decimal. The example has synthetic dates for testing only. Use an unused output name in a trusted directory.

## Retiring revisions and views

Use a separate administrative process with an exclusive, quiescent store. Stop writers and new readers, drain active sessions and back up the data and protected catalog. Validate recovery first. `ManagedStore` is an optional extension to `Store`. It requires a complete inventory and compare-before-removal with no competing mutations. The memory and local file backends support it. Do not use this procedure on an eventual-consistency listing or a shared directory with untrusted writers.

1. Decide what the application must keep, hold or retire. Include one `(Selection, Disposition)` pair for **every** existing manifest and recipe in one scope, using its trusted pin. An item can be withdrawn from circulation but retained on hold. Assign the disposition of each view independently. A retained view requires its exact retained source.
2. Construct a `RetentionPlan` and call `review_retention` with administrative permission. Inspection allows privileged decoding of all roots. Grant it separately from ordinary user rights. The check verifies the catalog, object identities and complete decoded originals and views. Missing entries, unreadable dependencies, damaged data or unknown filenames in that scope block the operation. Reconcile or restore them first.
3. Review the proposed keys, reason for each, retained and removed bytes, held count, existing orphan bytes and fingerprint. Costs count stored contents without filesystem overhead. A retired root's unshared data appears as unused dependencies. Pre-existing orphans remain by default. Use `reclaim_orphans` only after confirming that interrupted producers no longer need them. Review again after changing this flag.
4. Have the host approve the precise fingerprint and keys and record its decisions durably. Block access and identifier reuse in the host catalog before retiring content. Reconfirm live permissions and holds under the same exclusive control. `apply_retention` takes the plan and approved fingerprint, repeats verification and checks every removal before and during execution. On failure some removals may have completed. Reconcile `retention_roots` with the host log and all retained pins, then request a fresh review. Do not drop an unresolved pin merely to make a review pass.

The default maintenance limits cap an inventory at 262,144 objects and 80 GiB. A separate 512 GiB budget charges aggregate logical output, parsed metadata and decoded block bytes during verification. Set lower values and cooperative deadlines for a smaller host. Inventory hashing, codec overhead and filesystem operations also take time. These limits apply per review. Plan for two full checks and verification of each removed object, even if many files share data.

The library does not decide expiry, identify applicable holds, issue tombstones, clean temporary files from a crashed process or erase backups, external originals, old job packs, snapshots or prior deliveries. Retain a durable host record of retired IDs. Never reassign a revision ID to different bytes after retirement.

## Reusing bytes on a remote client

Use `library::transfer` to deliver several approved views of one revision and, when separately authorized, the verified original. A server `Session` alone saves backend work. A transfer session also lets the recipient supply previously received bytes from private memory. For large unsolicited downloads, small caches and isolated tiny objects, compare the ordinary block, archive and direct byte paths.

1. Agree on an explicit history byte limit. The host binds a fresh, **public** 32-byte starting identifier to one recipient, authenticated connection, policy epoch and pinned revision. Do not pass a secret, private identifier or the source pin to the client. Give the server `Sender::new(source, start, bytes, entries)` and the client `Receiver::new(start, bytes)`. Keep the transfer states private to that user.
2. Authenticate a request including the client's `head()` acknowledgment. On the server call `send(&library, selection, acknowledged, encoding, &authorize)` with the exact approved selection. Use `Options::require(CodecId::STORE)` to send uncompressed instructions. Automatic and preferred modes keep instructions plain when framing a compressed block would cost more. Only built-in Zstd and LZ4 are supported as compression. Set neither a transform nor a dictionary.
3. Bind `message.receipt.to_bytes()` to the exact authorized request in your protected transport. Recheck policy at release. Send only that receipt and `message.packet`. Keep statistics, authorization, source metadata, supporting views and the full pin on the server. Do not mix untrusted and confidential content in a compression or history context. Length and repetition can disclose information even without explicit identifiers.
4. After authenticating the request binding, call `Receipt::from_authenticated`, check its output against the intended result, then call `receiver.accept(&engine, receipt, &packet)`. The method checks both packet and complete result. Only after success may the client display the bytes or acknowledge with the new `head()`. A successfully reconstructed preview remains a preview. An original download needs the independent expected original identity.
5. Issue one request at a time per session. On loss, reauthorize any retransmission and retry only the identical outstanding packet against its previous head. Replays against advanced state fail. If delivery is uncertain, state is missing, or a policy changes, drop both sides. Start a new session with a new identifier and full reauthorization, or deliver an independently authorized self-contained result. No transfer history is needed for offline recovery.

The client buffers one full result. Budget separately for history, server fragment entries, temporary packets and literal data, plus normal block workspaces and caller buffers. An incompressible result nearly as large as the block limit may exceed the instruction limit due to framing, even if its output would fit. Use smaller approved units or the ordinary stream path. The server retains at most the configured payload and entry counts. The client retains a rolling literal suffix. `stats.reused_bytes` includes copies within this packet. [Measure the entire wire cost](capabilities.md#measure-before-rollout), including any acknowledgement, identity and resynchronization traffic.

## Updating one exact response across revisions

When both endpoints have retained **the same authorized previous result**, compare a transient update with an independent replacement. Bind the scope, policy epoch, schema, ordered membership, approved fields and selection in a canonical digest. Never compare across a change to access, order or membership. Check authorization on both sides again on every request. Keep full results available for resynchronization.

```rust
use custom_compression::{Digest, Engine, Options, Result, update::Base};

fn refresh(engine: &Engine, approved_context: Digest, before: &[u8], after: &[u8]) -> Result<()> {
    let old = Base::capture(engine, approved_context, 41, before)?;
    let new = Base::capture(engine, approved_context, 42, after)?;
    // The receiving side verifies its own previous bytes. Both versions
    // must arrive through the trusted application context.
    let local = Base::open(engine, before, old.version())?;
    let packet = old.patch(engine, &new, local.version().stamp(), Options::default())?;
    let output = local.apply(engine, &packet, new.version(), |data| {
        // Replace the comparison with the host's full application checks.
        if data == after { Ok(()) } else { Err(custom_compression::Error::Integrity) }
    })?;
    assert_eq!(output.as_ref(), after);
    Ok(())
}
```

A stamp only confirms which base the recipient reports holding. It has no authorization or authentication properties. The caller must supply the independently trusted new version. On a mismatch or failed check, discard the response, reauthorize and request a complete checked replacement. Switch the application state only on success. Keep the previous bytes immutable until then. A successful unchanged result may borrow those bytes.

The ordinary writer tries short local anchors and a straight comparison for equal-length changes. It can search beyond local matches when fields grow, shrink or shift in opposite directions. `Base::patch_with_search` accepts the same arguments as `patch` followed by `update::Search`. This option affects only the sender.

| Setting | Extra work beyond local anchors |
| --- | --- |
| `Search::LOCAL` | None |
| `Search::default()` | Up to 2,048 start positions per side, 32,768 additional probes per update |
| `Search { window: 384, probes: 4096 }` | Short bounded search shared by every section |

A zero window or budget disables the extension. For successive length changes within one section, the writer may first try the last verified displacement and up to 32 bytes on either side. Each guess still requires a fresh 128-byte comparison. A miss returns to normal scanning within the remaining budget.

When the short and predicted positions miss, the writer tries a bounded search. A 512-byte table samples up to 128 source positions and probes the corresponding target window one byte at a time. Each candidate needs 128 equal bytes. On equal lengths the writer also checks whether the original alignment already works in that region. The first longer mismatch in an equal-width scan can trigger a search even after an earlier numeric edit. The nearest sampled match can still be suboptimal. Table collisions, short runs, repeated text, gaps beyond the window and an exhausted budget can all reduce savings. If the working limit cannot cover both the target size and table, only local search runs. A miss may store a literal tail or trigger a complete replacement. No reader needs these options.

If the equal-width scan finds a displacement, the writer also sizes the local alternative for that section, including any pending instruction. On a tie it keeps the local path. This may cost a counting pass plus a local retry. It uses one script buffer and does not replenish the search budget. It compares raw instructions before compression.

The probe budget counts table inserts, lookups and prediction attempts. It excludes ordinary comparisons, exact extension, validation, coding and copying. Local probes still use a fixed set of positions and require 24 matching bytes. Use the engine control for a cooperative deadline, measure sender and receiver costs together and compare the full replacement when a target is mostly new.

For structured responses, `Base::with_sections` accepts lengths of up to 4,096 adjacent nonempty sections covering the result. Matching positions help the writer find unchanged areas after variable-width fields move. No section metadata is needed to apply the update. Bind the exact schema, scope, selection and order in the caller. Use a new selection if membership or order changes, even at identical row counts. Compare exact patches with full replacements and with row substitutions when the sender already knows the changes.

This path has no archive, revision storage or job pack dependencies. It requires an entire result in memory per endpoint. Use it on suitably bounded pages and messages. A nonempty update needs at least one instruction of budget, including a replacement. Explicit `STORE` avoids inner compression. Auto and preferred methods can send uncompressed data. Required Zstandard or LZ4 always use a block or return an error. Custom methods, transforms and dictionaries are unavailable in transient updates.

Use `Policy::calibrate_windows` when calibrating the same strategies on different examples from a workload. Each `Window` has its own requested delivery and candidates. Every identity, fidelity and budget check is local to that window. Only an ID that passes every window can win. Assign the same ID only to the same configured strategy, including its dependencies. Keep an independent validation set, check decoder and dependency availability on every request and recalibrate if the environment changes. If no method is common to all windows, report the miss and select an independently allowed fallback through the host.

## Avoiding repeated encoder work

A stored block can be deduplicated only **after** producing its encoded bytes. When several authorized versions of the same item arrive together, use an optional revision series to reuse those encodings in memory.

```rust
use custom_compression::{Identity, Options, Result, library::*};

fn save_pair<S: Store>(library: &mut Library<S>, before: &[u8], after: &[u8],
                       identities: [Identity; 2], authorize: &Authorize<'_>,
                       mut record: impl FnMut(Pin) -> Result<()>) -> Result<()> {
    let spec = SeriesOptions {
        scope: Scope(19), item: 22, encoding: Options::default(),
        max_bytes: 2 << 20, max_entries: 1024,
    };
    let second = {
        let mut uploads = library.series(spec, authorize);
        let original = uploads.retain(8, before, identities[0], Boundary::Fixed(16 << 10))?;
        record(original.pin)?;
        let retained = uploads.retain(9, after, identities[1], Boundary::Fixed(16 << 10))?;
        record(retained.pin)?;
        retained.pin
    };
    assert_eq!(library.reader(second, authorize).restore()?.as_ref(), after);
    Ok(())
}
```

Give each writer one principal, policy epoch, item, scope, engine and encoding configuration. Finish the writer before changing any of them. End it on logout or revocation. Each submitted input needs a trusted complete identity, a version and current permission to retain it. The writer may compare complete chunks even when their offsets have changed. Cuts may vary between calls. To change methods on individual chunks, use the uncached `retain_with` path.

A hit skips encoding and produces a normal independent block reference. All ordinary storage creation and comparison checks, including those for dictionaries, still apply. Any failure clears transient cache contents and counters. Previously committed storage is unchanged, and interrupted operations may leave orphans. Store pins only after successful operations. A trusted caller can inspect `SeriesStats` and clear the cache explicitly. Avoid exposing equality or cache telemetry to an untrusted client. Dropping buffers does not guarantee secure erasure.

Set either limit to zero to disable reuse. A frame larger than the entire byte limit bypasses the cache. Entries are evicted in insertion order. The frame byte limit counts encoded contents including headers. Budget additional memory for the entry index and queue, block processing, input, store and private decoder resources. A small cache or diffuse edits can add work and save none. Use this only where representative tests justify it.

## Exchanging standard bodies

Use `Engine::encode_body` and `decode_body` when the recipient needs one complete, bounded result with no private framing. Identity borrows the input and expects level 0. The optional `gzip` feature supports levels 0–9. The default `zstd` feature uses the linked library's accepted levels, including negative levels. Pin a level and method explicitly. Check `Coding::available()` before offering it. Changing coding requires host agreement.

```rust
use custom_compression::{Engine, standard::Coding};
let engine = Engine::default();
let source = b"approved report".repeat(400);
let encoded = engine.encode_body(&source, Coding::Zstd, 1)?;
// Convey the original identity and chosen coding through a trusted mechanism.
let result = engine.decode_body(&encoded.bytes, encoded.coding, encoded.original)?;
assert_eq!(result.as_ref(), source);
# Ok::<(), custom_compression::Error>(())
```

The source must fit the block, range, total, read-work and u32 size limits. The body must fit encoded-block and stored-byte limits and the expansion policy. A compressed writer requires `max_working_bytes` to cover the larger of the original length and the encoded body length. It checks that the same configuration can allocate the entire decoded result. The receiver needs room for the entire decoded result. Caller-owned input, the codec's own memory and transport buffers are additional. Apply deadlines to the whole request as well as to block work. The [format profile](format.md#standard-exchange-bodies) bounds header and window sizes. Always retain an independently authorized unencoded fallback. Avoid mixing secrets and untrusted content in the same compression context.

```sh
cargo run --locked --features cli,gzip --bin ccpack -- body-encode source.bin copy.gz --coding gzip --level 1
cargo run --locked --features cli,gzip --bin ccpack -- body-decode copy.gz result.bin --coding gzip --length ORIGINAL_BYTES --expect ORIGINAL_SHA256
```

The command prints the original digest, original length and number of bytes written. Pass trusted numeric length and hexadecimal digest at decode. Inputs and outputs are single bodies. Use packed archives for large streams or random access. Never store the standard body alone as a self-describing recovery artifact.

## Reusing Zstandard setup

With the `zstd` feature, call `Engine::with_zstd_reuse(max_idle_bytes)` to start a fresh allowance. A dictionary still needs to be installed in each engine that will use it. The default keeps no idle context. The allowance applies to both directions together, shared by all clones. One encoder and one decoder at most can wait for the next operation. Their keys distinguish the standard-body window, a block's optional dictionary identity and the encoder level. Use the same configuration for a sequence of small jobs. Verify every result as before.

```rust
use custom_compression::{CodecId, Engine, Options};
let producer=Engine::default().with_zstd_reuse(2 << 20);
let exact=Options::require(CodecId::ZSTD);
let packets=[b"bearing".repeat(90), b"washers".repeat(80)];
for input in &packets {
    let encoded=producer.encode(input,exact)?;
    let recovered=Engine::default().decode(&encoded)?;
    assert_eq!(&recovered,input);
}
if let Some(state)=producer.zstd_reuse_stats() {
    assert!(state.encoder_bytes+state.decoder_bytes<=state.max_idle_bytes);
}
# Ok::<(), custom_compression::Error>(())
```

This counts idle native context sizes reported by the codec. Active jobs, the allocator, dictionary registry, buffers and Rust bookkeeping cost extra. If no compatible context is idle, a worker starts fresh. Concurrent callers share no mutable codec state while running. Configure input and workload limits and bound active workers separately. A hit counts taking an idle context even if that job later fails. A native error discards the active context. Later verification failures still reject the operation.

Treat idle workspace as sensitive. Scope each engine and all its clones to one trusted population. Drop the entire group at a policy change. Passing zero disables reuse on the returned engine only. There is no memory erasure guarantee. Never infer access or successful delivery from these statistics. The dictionary, authorization checks, expected identity and all format requirements still apply.

## Seek an offline entry

Open a job pack against its approved root and current gate. Match the entry's revision, output and view against the application request before starting the reader. The catalog determines entry order. Do not use input order as an entry number.

```rust
use custom_compression::library::{JobEntry, JobReader, ReadStats};
use std::io::{Read, Seek, SeekFrom};
fn inspect<R: Read + Seek>(
    pack: &mut JobReader<'_, R>,
    index: usize,
    approved: JobEntry,
    start: u64,
) -> Result<([u8; 32], ReadStats), Box<dyn std::error::Error>> {
    if pack.entry(index)? != approved {
        return Err("different offline selection".into());
    }
    let mut file = pack.entry_file(index, 16 << 10)?.with_buffer_limit(64 << 10);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = [0; 32];
    file.read_exact(&mut bytes)?;
    Ok((bytes, file.stats()))
}
```

Each read and seek checks the job and this entry, including EOF and cache hits. One call to `read` stages at most the requested step and range limit, verifies every needed block and rechecks permission before copying the result. A later error cannot revoke bytes already released by previous reads. Discard partial results from a multi-read operation if it fails. Drop any consumer-side caches and handles when access changes.

The file keeps up to one verified entry block across reads, capped at 256 KiB by default. Use `with_cache_limits(256 << 10, 8)` to retain up to eight verified blocks totaling at most 256 KiB on just this handle. Either limit set to zero disables retention. Changing limits discards prior blocks and resets cache counters. The first block inserted is the first evicted. Hits leave insertion order alone. A block larger than the byte cap can still serve adjacent references within one read.

`cache_stats()` reports current and peak retained allocation capacity, current and peak block counts, hits and evictions. Hits count block visits including adjacent references. These counters can include work before a failed read. A read or seek failure drops the retained bytes, including on revocation, expiry or cancellation. The standard `read_exact`, `read_to_end` and `read_to_string` helpers also discard the cache if they report an error. Drop the handle on errors from external wrappers or decoders. Access checks still run for cached reads, seeks and end of file. Cache memory is allocated on demand. Allow separately for lookup tables, active decoding, staged output, the catalog and consumer buffers. `stats()` counts successful reads and excludes the earlier catalog open. Keep a separate handle for each consumer and close it when its grant ends.

Cached data is an immutable snapshot of previously verified blocks. Later storage damage can go unnoticed on a hit. A successful seek says nothing about unread data. Use `restore_to_staging` to reread and verify the whole entry, or `verify` to check all entries against the opened catalog. Reopen against the trusted root to check the catalog again.

## Choose a layout for each offline result

Use `export_to_staging` for one common setting. To vary the settings use `export_plan_to_staging`. For instance, a host may already know the exact lengths of the approved pieces in a page. Cumulative end offsets can align matching images across pages even if each page starts with a different header.

```rust
use custom_compression::{CodecId, Options, Result, StreamOptions};
use custom_compression::library::{
    Job, JobGate, JobItem, JobReceipt, Library, Selection, Store, ViewPin,
};

fn stage<S: Store>(
    library: &Library<S>,
    job: Job,
    gate: JobGate<'_>,
    page: ViewPin,
    ends: &[u64],
    clip: ViewPin,
    out: impl std::io::Write,
) -> Result<JobReceipt> {
    let page_options = StreamOptions {
        block_size: 256 << 10,
        encoding: Options::default(),
    };
    let clip_options = StreamOptions {
        block_size: 8 << 10,
        encoding: Options::require(CodecId::STORE),
    };
    let list = [
        JobItem::new(Selection::View(page), page_options).with_ends(ends),
        JobItem::new(Selection::View(clip), clip_options),
    ];
    library.export_plan_to_staging(job, &list, gate, out)
}
```

The offsets are relative to the exact selected output, starting from zero. For parts of lengths 12, 31 and 7, pass `&[12, 43, 50]`. Never pass offsets in the original when exporting a view. Every span must fit the configured block size. Use an empty slice for an empty result. Without explicit ends, the block size is a fixed interval. Boundaries affect access and compression only. They confer no rights. Each unique framed block in the pack is stored once. A different required codec on identical bytes can add a second representation. A fallback that produces exactly the same frame can share it.

The export keeps one assembly buffer sized to the largest planned part and tables bounded by the entry, reference and metadata limits. If method or level settings vary, an additional digest lookup can grow to one entry per stored frame. Trying a different encoding of previously seen bytes uses the block budget even when the combined storage budget would reject a new frame. Account for decode, active encode and index memory separately. The caller owns the plan, output sink and independent pins. Keep output private, discard partial writes on any failure and recheck approval and the lease after flushing and before installing it.

## Resume a job download

Use `Engine::resume_job_to_staging` with an independently authenticated root and the same live gate as `open_job`. The source implements `Read + Seek` and can be backed by immutable, authorized remote byte ranges. The destination implements `Read + Write + Seek`. Open it exclusively for this recipient, job, generation and root in protected staging. Use a fresh file when beginning a download. Never pass another user's partial copy, the source itself or an existing installed result.

```rust
use custom_compression::{Digest, Engine, Result};
use custom_compression::library::{JobDownload, JobGate};
use std::io::{Read, Seek, Write};

fn fetch(engine: &Engine, source: impl Read + Seek, root: Digest,
         rights: JobGate<'_>, scratch: &mut (impl Read + Write + Seek)) -> Result<JobDownload> {
    engine.resume_job_to_staging(source, root, rights, scratch, 256 << 10)
}
```

1. Authenticate the caller and the source independently before transferring anything. The reader must acquire the bounded catalog before it knows which entries to check. A gate is a cooperative local check. Restrict metadata at the service too. When adapting a remote range API, pin an immutable object, validate the returned interval and length, use exact stored offsets and apply independent request, retry and time limits.
2. On each attempt, the library checks the source catalog against the trusted root and checks all current permissions. It hashes complete frames at the expected offsets in staging. By default a partial or damaged frame is fetched again from the start. Consecutive missing frames owned by the same entry can share a request. A destination longer than the approved pack is rejected. Headers and catalog are rewritten from the approved source. The request cap applies to individual source reads including metadata. Use a positive size within both `max_range_bytes` and `max_working_bytes`. Budget the copy window, bounded catalog and decoder separately.
3. No error permits use or publication. Retry after a transient interruption only while the same host approval and ownership still hold. Keep partial data private and untrusted. Discard on withdrawal, expiry or a change of scope, generation, job, root or recipient. Limit the number, age and disk use of partial files. A scratch file can contain unverified or private data.
4. A successful transfer flushes the scratch stream, reopens it against the root and verifies every decoded entry, including repeated references. Recheck access at handoff. The host still has to synchronize durable writes and install atomically in its protected location. A crash before installation leaves only untrusted staging. Continue enforcing the job's lease and rights when opening it.

`JobDownload` separates source bytes (`catalog_bytes + fetched_bytes`), bytes retained in place (`reused_bytes`) and local reads (`inspected_bytes + verified_bytes`) from local writes (`written_bytes`). Verification can exceed pack size when entries refer to the same blocks. Counts exclude transport framing, storage metadata and I/O below the supplied streams. The library does not repair an independently stored source or validate source frames it had no reason to fetch.

### Keep a large partial frame

For slow links where interruptions often fall inside large frames, a host can opt in to checking the prefix at the very end of staging. In the example below the prefix must contain at least 16 KiB and the entire stored frame must be at most 1 MiB. The request cap is independent. Zero for either partial-frame threshold disables the option.

```rust
use custom_compression::{Digest, Engine, Result};
use custom_compression::library::{JobDownload, JobDownloadOptions, JobGate, PartialFrame};
use std::io::{Read, Seek, Write};

fn continue_download(engine: &Engine, source: impl Read + Seek, root: Digest,
                     gate: JobGate<'_>, file: &mut (impl Read + Write + Seek))
                     -> Result<(JobDownload, Option<PartialFrame>)> {
    let policy = JobDownloadOptions::new(512 << 10).with_partial_frame(16 << 10, 1 << 20);
    engine.resume_job_to_staging_with(source, root, gate, file, policy)
}
```

The library hashes the saved prefix and the incoming suffix as one frame. If that digest disagrees with the approved catalog, the library fetches the prefix once, using as many bounded reads as necessary. A bad suffix still fails the full readback. No source frame byte is requested twice in the same attempt. The host transport can have its own retry costs. Budget an extra local prefix read, up to one frame of hashing, and possible extra round trips.

The second tuple element identifies the inspected frame by its zero-based ordinal, with saved and full stored lengths. Its `prefix_bytes` are included in `inspected_bytes`. If `repaired` is true the replacement bytes count toward `fetched_bytes`. Otherwise the same amount counts toward `reused_bytes`. Only previously complete, matching frames count toward `reused_blocks`. The same private staging and installation rules apply.
