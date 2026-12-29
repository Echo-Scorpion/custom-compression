# Capability and recovery guide

Choose the result first. An **original** must match every byte. A **range** reproduces one authorized interval of that original. A **view** has a separate identity, purpose, fidelity and access decision. Keep the original independently recoverable whenever it is required. Treat an unsupported file as opaque bytes if retention is authorized and within limits. Rejection of a damaged or unavailable encoding is a recovery failure, never permission to display it as raw data.

## What is in each build

| Build | What it can do | What else you need |
| --- | --- | --- |
| `custom-compression` without defaults | Store blocks, built-in reversible transforms, indexing, policies, memory store, revision and view APIs, identity exchange and trusted extension registration | Enable each additional decoder or supply another verified copy. Store has framing overhead. |
| Default core | Adds Zstandard, LZ4 and FastCDC boundaries | Keep every referenced dictionary. FastCDC is a writer choice. Existing block boundaries are recorded. |
| `train` | Train Zstandard dictionaries and enable Zstandard | Provide representative, authorized samples. Test on a different corpus and count the dictionary cost. |
| `cli`, `file-store` | `cli` adds the Rust tool and enables the reference filesystem store. The store can be enabled alone. | Build with the codecs needed at restore time. Secure the destination and stage writes. |
| `gzip`, `zstd` | Independently negotiated single gzip member or ordinary Zstandard frame | Agree on the coding, length and trusted digest. Gzip is available only for exchange bodies. |
| `compression-formats` | Separate crate with file-aware planning, view helpers and recovery extensions | Its defaults enable packages and Zstandard. Select other features explicitly. |

The core package includes the library, tests, examples, byte vectors, guides and independent Python recovery script. The formats crate lives alongside it in the source repository. Neither package supplies a sandbox, media player or document rendering runtime.

## Files and records

| Input | Specialized option | Boundary and fallback |
| --- | --- | --- |
| Records, messages, exports | Reversible numeric, presence, decimal spelling and mixed sections. Independent page blocks. Explicit standard exchange, exact previous-reply updates or scope-bound reuse. | Retain original framing and validation. Compare unwrapped messages and application-known row changes with compression. A small reply can lose on CPU. |
| PDF and scans | Check the identity and record of an externally produced page selection. Prepare reusable spans and approved text search. | The host supplies an isolated renderer, validates the pages and approves the result. No general rewrite, redaction, signature validation or authorization inference. |
| Office and ZIP | Supported classic ZIP members, reusable boundaries and bounded inspection of supported stored or deflated entries | Restrict interpretation to accepted entries. Keep unsupported packages whole. A member reader cannot edit or render a workbook. |
| Photos and raster drawings | Optional `images` supports selected static JPEG, PNG and WebP for oriented previews, crops and bounded tile access. `jpeg-recovery` can restore supported JPEG bytes. | Decoded pixels and recompressed previews cannot substitute for an approved file. Keep animation, unsupported color or depth, HEIC and other profiles opaque. |
| Engineering exports | Narrow ASCII DXF entities, binary STL records, optional reversible facet transform | Keep complete models and dependencies separately. A navigation view cannot establish engineering measurements. |
| Audio and sensor files | Single interleaved integer PCM WAVE, 1–8 channels at 8, 16, 24 or 32 bits. Stage a seekable archive with all non-audio bytes. Use optional prediction or restricted FLAC. | Retain headers, ancillary chunks and padding. RF64, float data, compressed codecs and other arrangements can use opaque storage. Waveforms are views. |
| Movies and captions | Narrow progressive MP4 with one AVC video track and optional AAC-LC. File-backed indexing, initialization, restart-aware seeks, optional prepared playback, posters and WebVTT search | Retain the accepted original. Use generic storage for unsupported files. Playback can require an entire earlier interval. Conversions are optional and separately approved. |
| Any other bytes | Choose a raw delivery, a stored stream or independently compressed blocks. Use exact identities across revisions. | Already encoded data often benefits more from reuse, selective access and avoiding duplicates than another codec pass. Measure with framing and dependencies. |

See `crates/formats/README.md`, `crates/formats/SEARCH.md` and `crates/formats/PLAYBACK.md` in the source repository for the file profiles. See [the format reference](format.md) for the portable byte definitions.

## Reader compatibility

| Representation | Rust | Independent recovery and limits |
| --- | --- | --- |
| CCB1 blocks and CCS1 streams | Core APIs and `ccpack` with matching features | Python 3.14 `tools/recover.py` covers portable Store, LZ4, Zstandard, supported dictionaries and built-in transforms. Supply external expected identities and the appropriate index root. |
| CMR1 revisions, CVR1 views, CMI1 source indexes, CCL1 compact files | Reference store, source or compact readers with the corresponding binding | Restore pinned, quiescent copies using the [operator guide](recovery.md). Keep original dependencies, index and storage identities. |
| CCP1 job pack | Scoped, time- and generation-checked reader and resumable downloads | Portable methods only. The operator needs a trusted pack root, job context, live authority and permissions for the pack. |
| CCT1 transfer and CCU1 response changes | A live session or a checked previous reply with matching scope | Ephemeral. Recover from independently retained content. The [update tests](../tests/updates.rs) exercise replacements, patches and recovery after errors. |
| Standard exchange | Identity, one gzip member or one Zstandard frame as enabled | Use an independent conforming implementation and validate the complete identity. Keep negotiation and framing outside the body. |
| Registered site identifiers | A trusted matching engine or the optional formats build | The core CLI never loads a site method. The Python reader has one explicit opt-in for APD1. Unavailable decoders require an independently verified fallback. |

### Extension register

Record each extension's ID, decoding specification and version, supported input, size bounds, working memory, read granularity, dependencies, test vectors and compatible decoder build outside the stored object. A new incompatible meaning needs a new ID. IDs from `0x8000` upward are site-specific. Codec and transform IDs use separate registries. Never assign the same ID to two meanings within one registry. Store the decoder and its fixtures alongside the recovery plan. Test a portable re-encoding before retiring the old toolchain.

| ID | Operation in the optional formats recovery build | Limits |
| --- | --- | --- |
| `0x8101` | Reserved here for DFR1 | No encoder or decoder is included. Keep an independently verified reader or portable export before retiring older storage. |
| `0x8102` | JLR1, exact JPEG codec | Verified supported original file with bounded image dimensions |
| `0x8103` | FLAC codec | Restricted native stream, aligned integer samples at 8, 16 or 24 bits |
| `0x8201` | Facet transform | Complete 50-byte binary STL records excluding the file header |
| `0x8202` | APD1 sample transform | Aligned interleaved PCM frames. Python also requires `--transform apd1`. |

Build `compression-formats` with `recovery` for `ccpack-formats`. Review the [dependency notes](../THIRD_PARTY.md) for that profile. Supply the actual site registration and a compatibility fixture if your application has added other methods.

## Engine defaults

| `Limits` setting | Default |
| --- | ---: |
| `max_block` | 16 MiB |
| `max_encoded_block`, `max_intermediate` | 32 MiB each |
| `max_expansion` | 1,048,576 |
| `max_dictionary`, `max_dictionary_set` | 8 MiB and 16 MiB |
| `max_total_bytes`, `max_stored_bytes` | 64 GiB and 80 GiB |
| `max_chunks` | 262,144 |
| `max_range_bytes`, `max_manifest_bytes` | 64 MiB and 16 MiB |
| `max_read_work` | 512 MiB |
| `max_working_bytes` | 64 MiB |
| `max_block_time` | No time cap unless configured |

These are independent upper bounds. Metadata, framing, work, method-specific and address-space limits can reduce the effective capacity. A valid large block can be too expensive to decode under the current budget. Choose smaller limits for small operations. Keep host resources and whole-request time bounded separately as described in the [threat model](../SECURITY.md).

## Format worker defaults

The optional formats crate has separate `FormatLimits` for a single operation. The `ccpack-formats` command registers the JPEG and FLAC codecs with these defaults.

| Setting | Default |
| --- | ---: |
| `max_input_bytes` | 64 MiB |
| `max_output_bytes` | 32 MiB |
| `max_decoded_bytes` | 256 MiB |
| `max_parts` | 16,384 |
| `max_expansion` | 1,024 |
| `max_pixels` | 32,000,000 |

Which limits apply depends on the operation. For example, the FLAC reader rejects reconstructed samples above 1,024 times the compressed payload length even if the engine's expansion limit allows them. Independent block and archive limits still apply. A file-backed adapter may cap metadata and individual operations separately from the source file size. Retain the actual decoder configuration with the recovery record. Constrain the worker process separately.

## Measure before rollout

Choose an approved output and compare equivalent complete operations on the same hardware and route. Include raw, stored and already prepared alternatives. Price requests, metadata, acknowledgments, dependency misses, cold starts, authorization, reads and verification. Do not add modeled link cost to an observed network interval. Evaluate live production and precomputed service separately. Recheck the first usable display or verified download in the real application.

The default [delivery policy](guide.md#delivery-policy) permits up to 10% additional median and p95 time separately. It chooses the fewest transfer bytes among qualifying methods. The policy rejects incompatible identities, insufficient quality and hard resource violations. The host establishes permission before inclusion. There may be no fit. A planner cannot ensure future timing, grant access or install a choice.

Test cold and repeated access separately, including unobserved regions and page-aligned baselines. Retest on the actual workload when contention, client capabilities, access patterns, revisions or link performance change. Record the release and configuration of each client and reader.
