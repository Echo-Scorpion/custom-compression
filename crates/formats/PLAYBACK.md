# Preparing large progressive MP4 files

Use [`FileMovie`](src/video/file.rs) inside an isolated producer that can already access the entire approved input. Only the optional formats package parses media. The underlying storage and recovery formats are unchanged. The [small-file path](README.md) remains available for in-memory editing, previews and posters. Both parsers share table validation, packet checks, seek rules and the playback specification.

## Workflow

1. Protect the exact original length and digest outside the worker. Supply an immutable local file or a stable, bounded `Read + Seek` implementation. A seek must address that same version for the entire operation. Set per-request I/O timeouts and restrict worker memory, disk, network and elapsed time.
2. Use `FileMovie::stage` and a **new, private** output. The output can contain substantial unverified data when an error occurs. Discard everything on any failure, including cancellation or flush failure. Make durable storage and publication a separate host decision. `FileMovie::open` performs the same checks with a discard sink when the host already has the exact approved playback identity.
3. Review all tracks, metadata, user data and padding before approving the output. Bind the approval to the exact revision, intended use, producer, output identity and current business policy. A digest computed by the producer alone is insufficient authorization.
4. Choose `with_index_storage` before asking for `boundaries`. Retain the original from byte zero with `Retention::expected` set. Reopen or rewind the source first. The plan also works with an existing trusted pin for the same original. Use `prepare` or `prepare_with` to verify the full output from stored bytes under live producer and original grants. Store the resulting view pin separately. View-only recipients must never receive source pins or private storage keys.
5. Detach `into_playback_index` for the **playback** byte positions. Keep this object protected with its view pin. Before using it, check the output identity and the current grant to that exact recipe. The plan's own audio and video offsets refer to the **original**. Use `PlaybackIndex::capacity_bytes()` to charge the resident index and its heap buffers. Separately budget the decoder, initialization bytes, any open file tables, frame cache, transient work and allocator overhead. Rebuild the detached index if lost. A different rendition or revision requires independent checks.
6. Use a freshly authorized `ViewFile` and `PlaybackIndex::seek`. Include the initialization prefix for a cold decoder. A warm decoder may reuse those bytes only for the same checked output with live permission. Split requests longer than the configured read step. A range can start before the requested time and include both tracks. Decode in sample order, drain delayed frames and select by presentation time. A separate edit and approval are required to restrict the audience to part of a movie. Never treat a seek window as a redaction.
7. Restore the verified original through its own pin, independent of the recipe. If the format worker cannot safely handle a file, ordinary lossless retention still works.

The example on [the type](src/video/file.rs) uses two tiny generated vectors. For durable storage use fresh staging, separate approval, two pins, a reopened store and independent verification. See the [file-backed tests](tests/file_movie.rs).

## What is checked

For the supported progressive profile, one local [media box](https://developer.apple.com/documentation/quicktime-file-format/movie_data_atom) contains the packets of one AVC video and optional AAC-LC audio. Require a file type box at byte zero and a movie box immediately after it or at the end. Allow explicit-size padding boxes. Reject open-ended boxes, external references, fragmented input, missing or contradictory tables, gaps in packet coverage, unsupported edits, unsupported display geometry and overflowing offsets. See the [track restrictions](README.md) for more detail. Require unit playback rate, identity [movie geometry](https://developer.apple.com/documentation/quicktime-file-format/movie_header_atom), distinct nonzero [track identifiers](https://developer.apple.com/documentation/quicktime-file-format/track_header_atom/track_id) and enabled tracks marked for movie playback. Header and timeline validation do not establish full decoder conformance, content safety or transcription quality.

For this feature the [AVC configuration](https://developer.apple.com/documentation/quicktime-file-format/avc_decoder_configuration_atom) must describe Baseline, Main or High profile, with one sequence and one picture parameter set. The record must use four-byte lengths for packets and match the profile, compatibility and level bytes of the sequence header. Permit the optional High profile 8-bit 4:2:0 extension without extra sequences. Each sample must contain an ordinary non-IDR or IDR slice. Allow multiple slices of the same type, supplemental information, access unit delimiters and filler. Reject other unit types, including in-band parameter changes. This is a deliberate subset of [H.264](https://www.itu.int/rec/T-REC-H.264/en). Entropy-coded slices and parameter set bodies still need a real decoder.

A bounded first pass reads the top-level headers and the movie box. Each track's [chunk offsets](https://developer.apple.com/documentation/quicktime-file-format/chunk_offset_atom) must address local samples. The ordered video and audio spans must cover the complete media payload exactly once. During the full sequential pass, check the same top-level positions, movie bytes, original size and SHA-256. Check four-byte AVC lengths and the declared restart flags against IDR units while streaming through a five-byte prefix buffer. A packet may span many reads. The worker has no dependency on FFmpeg or an image decoder for this operation.

A final movie box moves immediately after the file type box. Add the movie box size to every 32-bit or 64-bit chunk offset. Refuse a 32-bit overflow instead of changing the table type. No sample is recoded. Preserve everything else, including opaque metadata. The output length equals the original length. A movie already indexed at the front needs just a source reference.

## Storage choices

| Strategy | Original chunk boundaries | New literal bytes for a trailing movie box |
| --- | --- | --- |
| `IndexStorage::Whole` (default) | Media edges and video restart positions | Entire relocated movie box |
| `IndexStorage::OffsetTables` | Also isolate each table of offset entries | Only the shifted entries, reusing intervening original bytes |

Use `boundaries` for ordinary restart alignment or `restart_boundaries` for short jumps. The latter isolates the first complete frame and audio span of each restart so a first-frame read need not touch the entire surrounding block. When the audio track ends at or before a restart, the seek omits that track. It merges sorted endpoints from the overlapping audio portion and the video-only portion without another sample array. This also handles a short audio track stored after the video. If audio overlaps across restarts, a shared chunk may contribute to both windows. Reading a few frames farther may require an additional block. Compare both against the actual mix of seeks.

Both split long spans at the requested block size. The layout choice changes the physical recipe and may change its grant. It does not change playback bytes. The producer can check `media_range()` and `offset_tables()` to select methods in `retain_with`. Compare raw storage for already compressed media against automatic encoding. Compare the existing four-byte shuffle and delta transforms on the isolated offset arrays. DELTA32 interprets four-byte lanes as little-endian bit patterns, even though MP4 stores offsets big-endian. This reversible byte transform is independent of the actual relocation arithmetic. Use a block size divisible by four for these transforms and keep unaligned bytes in ordinary blocks. A smaller index can require more block reads.

### Keeping several tables in one block

To keep the whole-index layout and compress fields differently, use `FileMovie::original_regions` on the checked source and pass `map.plan(&chunk, encoding)` to `Library::retain_planned`. Use `FileMovie::prepare_grouped` for the approved playback bytes. This second operation computes positions in the relocated index, including the new offsets. Source coordinates cannot be reused for those literals. Choose the boundary and target size as usual. Let media chunks use Store when recompression has no benefit.

`IndexTransforms::default()` uses DELTA32 for offsets, SHUFFLE32 for explicit sample sizes and leaves run tables alone. Set each independently to NONE, DELTA32, SHUFFLE32 or PACK32. Run tables cover sample-to-chunk entries, decode times, composition times and sync samples. These optional hints process groups of four original bytes, including both halves of a 64-bit offset. They never change a sample, a timestamp or the number of references. Partial words at block edges stay plain. A group has one block identity and one decompression cost, even on a one-word read. Layouts that split tables can still be cheaper if the operation skips most fields.

## Limits and accounting

| MovieLimits setting | Default |
| --- | ---: |
| `max_file_bytes` | 8 GiB each for input and equal-length staged output |
| `max_movie_bytes` | 16 MiB |
| `max_boxes` | 16,384 parsed boxes |
| `max_samples` | 1,000,000 across tracks |
| `max_pixels` | 32,000,000 per declared video frame |
| `max_video_packet_bytes` | 32 MiB |
| `max_nal_units` | 4,000,000 |
| `max_work_bytes` | 128 MiB |
| `max_read_bytes` | 8 GiB plus 17 MiB for inspection |
| `max_operations` | 1,000,000 I/O attempts |
| `step_bytes` | 4 MiB, at most the file length |

The actual file length must also fit `usize`. The work charge includes one movie buffer, one scanning buffer, parsed box records, five table ranges per track (80 bytes on 64-bit hosts) and a per-sample allowance of `size_of::<Sample>() + 32` for sample, presentation and restart arrays. It excludes vector spare capacity, allocator overhead, stack and fixed parser state, host-provided handles and sinks, later retention boundaries and all storage operations. `MovieStats` reports the work charge, buffer capacities, sample and box totals, maximum coded video packet size, AVC units, bytes and I/O calls. The discard sink still counts as output. Cancellation and deadlines are checked around I/O and between major steps. They cannot interrupt a blocked host call, an allocation, a sort or the inner table loops.

The format limits are separate from engine limits. For example, the default 512 MiB read-work budget applies to full view preparation and verification. Increase it explicitly to cover all decoded source chunks and literals for larger authorized files, or decline the view. Tune the per-range and chunk count limits separately. The independent Python backup reader has its own work cap. Test full recovery against the intended reader before relying on any configuration.
