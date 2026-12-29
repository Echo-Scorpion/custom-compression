# Compression Formats

Use this optional Rust crate alongside [Custom Compression](https://github.com/Echo-Scorpion/custom-compression). It helps split files into useful ranges, prepare separately approved views and recover selected encodings. Keep an opaque, byte-for-byte path for every file, including formats this crate cannot interpret.

## Try a ZIP member

From the workspace root use `cargo test --locked -p compression-formats --test packages`. To use the default ZIP features in a project next to the source checkout, add this to `Cargo.toml`.

```toml
[dependencies]
compression-formats = { path = "../custom-compression/crates/formats" }
```

Run the example from the project with `cargo run -- ../custom-compression/crates/formats/vectors/simple.zip`. The test fixture is a small, generated two-entry ZIP.

```rust
use compression_formats::{FormatLimits, package::Package};
use std::{env, fs};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = env::args_os().nth(1).ok_or("supply the sample ZIP path")?;
    let bytes = fs::read(path)?;
    let package = Package::open(&bytes, FormatLimits::default())?;
    let member = package.member("word/document.xml").ok_or("missing member")?;
    let content = member.read()?;
    assert_eq!(content, b"<p>quantity 001.000</p>".repeat(100));
    println!("{} members, exact XML recovered", package.members().len());
    Ok(())
}
```

Expected output is `2 members, exact XML recovered`. Only read a known small local fixture this way. Apply a size limit before loading any user-supplied file.

## Scope and limits

The defaults enable `packages` and `zstd`. Use `default-features = false` for file planning, drawing, video, search, caption, PDF-record and integer WAVE helpers without the default codecs. Enable `images`, `jpeg-recovery`, `flac` or `recovery` only where required.

Use this crate at ingestion or on a restricted preparation service. Keep ordinary retention and recovery in `custom-compression`. The service must check the original against its approved identity, limit its own process, enforce tenant separation and authorize the **actual result** before making a view pin available. A content hash cannot establish that a page, crop or media track is appropriate to release.

`FormatLimits` bounds input, output, decoded data, expansion, pixels and pieces according to the operation. Use tighter limits for the task and cap memory, CPU time, temporary files, descriptors, output and concurrency outside the process. Limits on byte counts do not constrain all allocations in third-party codecs. Disable network and unneeded filesystem access. Treat uploaded files as hostile. A failure to prepare a view must leave the exact original recoverable. Avoid exposing decoder errors or duplicate status across scopes.

## Exact byte reuse

`Plan::from_matches` accepts an independently approved result and ordered, non-overlapping matches in that result. It rechecks all spans against the source and fills every gap with the actual output bytes. It accepts repeated and reordered source ranges. `Plan::prepare` checks the source pin and delegates full result verification to `Library::prepare_view`. This interface also works with a new file format without a core change. Use `boundaries` to split long source spans to fit retention limits.

## Packages

The default `packages` feature reads a strict subset of [classic ZIP](https://pkware.cachefly.net/webdocs/casestudies/APPNOTE.TXT). Open with `Package::open`. Use `boundaries` to separate payloads from changing local headers so an unchanged member can survive a revision. Validate the selected payload with `Member::read`. For a view, use `prepare_member`, store the returned ticket with its recipe pin, authorize that particular stream and use `ticket.extract` on the verified result. The recipe reuses the compressed member stream. The ticket binds the member name digest, method, original identity and CRC. Never turn names into filesystem paths automatically. A member can include private data, executable content or references outside the package.

Supported inputs are single-disk unencrypted stored or raw DEFLATE entries, including data descriptors, with unambiguous names and no ZIP64. Opening checks directory layout, local headers, structural budgets and claimed decoded sizes. Reading checks [stream completion and byte counts](https://docs.rs/flate2/latest/flate2/struct.Decompress.html), length and CRC. Duplicate or unsafe names, overlap, incompatible features, over-budget streams and ambiguous extensions are outside this path. Opening a package does not validate Office semantics or sanitize XML.

## Static PDF views

The host supplies a separately checked PDF preview, page-selection record and any independent renderer. Exclude forms, active features, parse errors, unsupported files or over-budget pages from this path. A visual match at one resolution does not establish text, accessibility, signature, color or printing equivalence.

Copied PDF resources can include hidden content. Use a separate redaction and sanitization process. For restricted viewing, approve a flat rendering without source resources and check the displayed content for disclosure. Keep authorization for the original separate.

The worker record PVR1 contains the magic followed by six little-endian u32 values for mode (1 static, 2 raster), first one-based page, count, total pages, DPI and match count. Two 32-byte SHA-256 digests identify the source and target, followed by triples of little-endian u64 source offset, target offset and length. `PreparedPdf::open` validates the record and exact matches. Compare its selection and target to host-approved values before calling `prepare`. Rust does no PDF rendering.

## Pictures and large rasters

Enable `images` for static JPEG, PNG and WebP. `Raster::decode` checks input and decoded area, uses [decoder limits](https://docs.rs/image/0.25.10/image/struct.Limits.html), rejects unsupported profiles, animation and higher bit depths, and applies the [decoder's orientation](https://docs.rs/image/0.25.10/image/trait.ImageDecoder.html) to an RGBA8 plane. For [WebP](https://developers.google.com/speed/webp/docs/riff_container), the encoded frame and any extended canvas must agree and fit the pixel budget. Coordinates are zero-based in the oriented plane. Rectangles extend right and down, excluding the far edges. Exact pixel claims relate only to that decoder and plane. A different decoder, color management system or source metadata may change display. Retain the supplied file for original use. Unsupported formats such as HEIC, protected media and animated PNG can still be stored as opaque bytes.

* `thumbnail` takes a bounding box and never upscales. It averages premultiplied samples in stored space. Treat it as a preview.
* `region` preserves all four channels, including invisible color samples. `visible_region` composites onto an approved background to avoid exporting hidden RGB. Neither function can decide whether the visible content is permitted.
* `ImageView::prepare` retains the approved PNG. It can be prepared independently of a tile index.
* `TileGrid::new` binds the source pin, oriented dimensions, tile edge and limits. A privileged `ensure` decodes the original only on a miss and publishes index entries only after the batch succeeds. Bound the index with `max_parts` and evict cold regions explicitly. `entries` and `open` exchange trusted catalog entries. Releasing a recipe requires a host retention decision. Eviction alone does not free bytes or withdraw permissions.
* `read` decodes only covering tiles and rechecks permission for every tile. For restricted viewing, an authorized service can assemble and prepare an approved region and grant **only its recipe**. Never send surrounding tiles or their pins to a crop-only user. Save an often-requested crop directly. Reusable tiles make more sense when the requested area varies.

Enable `jpeg-recovery` to register `images::ExactJpeg` under ID 0x8102 in a worker. The JLR1 record has magic, original unoriented width and height, and payload length as little-endian u32 values, followed by the [Lepton 0.5.8](https://docs.rs/lepton_jpeg/0.5.8/lepton_jpeg/) payload. The encoder requires an exact comparison including JPEG metadata. This is a version-pinned experiment for colder data. Run a single-threaded conversion inside a process with independent resource limits, retain an ordinary recovery option and validate against the camera population.

## Engineering exports

`drawing` is independent of image codecs. For an [ASCII DXF](https://help.autodesk.com/cloudhelp/2026/ENU/AutoCAD-DXF/files/GUID-89CB823D-614D-4D1E-8204-568EC72DF869.htm) with just an ENTITIES section, `Dxf` accepts a small set of independent LINE, POINT, CIRCLE and ARC records. It rejects extra sections, block or external references, unfamiliar fields and malformed geometry. Use `boundaries` to group entities. `layer` prepares exact selected records, preserving number spelling and line endings. Repeated tiny spans can cost more than a separate compressed copy. For unsupported models retain the file and all approved dependencies in their original versions.

`Mesh` checks the size, count, finite components and zero attribute fields of [binary STL](https://www.loc.gov/preservation/digital/formats/fdd/fdd000505.shtml). `triangles` builds a navigation view with a fresh header and a selected range of exact records. Align chunk boundaries with `Mesh::boundaries`. For **complete records after the 84-byte header** optionally register `FacetDelta` under transform ID 0x8201. It differences little-endian component bit patterns modulo 2³², starting with zero for each component. It transposes rows into 50 byte lanes including unchanged final attributes. Unknown transforms fail closed. Prepare a portable export before retiring an extension.

These views omit engineering context. They certify neither measurement accuracy, topology, units, nor fitness for fabrication. Use the approved original and native tools for those tasks.

## Audio and sampled signals

`Wave::open` understands a [RIFF/WAVE](https://learn.microsoft.com/en-us/windows/win32/xaudio2/resource-interchange-file-format--riff-) subset with one interleaved integer PCM data section, including full-width PCM in extensible headers. Use 1–8 channels at 8, 16, 24 or 32 bits. Floating point, multiple or partial streams, playlists, differing valid bits and RF64 require another adapter. `boundaries` keeps all header, padding, sample and ancillary bytes recoverable. The original can include private metadata. Prep only the sample interval for lower-privilege use.

* `frame_at` floors time to the sample containing it. Frame ranges are half open. `clip` writes the accepted format and a new RIFF wrapper around exact source samples, with zeroed padding and no unrelated metadata.
* `waveform` preserves both signed peaks of each channel in each time bin. PEK1 has magic, channels and bits (u16), rate (u32), starting frame and count (u64), bins (u32) and four zero bytes. For each bin in order, read signed i32 low and high for each channel. All fields are little-endian. The result is a derived view with separate rights.
* Register `PcmDelta` at transform ID 0x8202 to try sample prediction followed by an ordinary codec. Use only on aligned PCM chunks. APD1 starts with magic, single-byte channels and bit depth, two zero bytes and eight one-byte predictor orders. Unused orders are zero. Predict each channel from zero, the previous sample or twice the previous sample minus its predecessor. Start with zero history and use modulo arithmetic at signal precision. For 8-bit unsigned data subtract 128. Fold signed residuals to unsigned with ZigZag and store a plane for each channel and significance byte, least significant first. The encoder scores a prefix, while the decoder follows explicit orders. `PcmDelta::reader` can reconstruct mixed supported formats.
* With `flac` the optional `Flac` codec at ID 0x8103 uses [flacenc](https://docs.rs/flacenc/0.5.1/flacenc/) and [Claxon](https://docs.rs/claxon/0.4.3/claxon/). Each payload is a native [FLAC stream](https://www.rfc-editor.org/rfc/rfc9639.html) with only a STREAMINFO metadata block and known sample count. Limit to 8, 16 or 24 bits, at least 16 frames, 4096 frames per coding block and up to 655350 Hz. Very short tails or unsupported formats can use ordinary blocks. Byte budgets, frame checks and the enclosing original identity still apply. Trust only streams generated by the preparation process. This is a site codec, not a general FLAC validator. Check sample fidelity with an independent reader before using unfamiliar signal types.

### Keep a complete WAVE file and read sample intervals

`Wave::pack_to_staging` writes an ordinary CCS1 archive from a checked file in memory. It retains the prefix through the data length, complete interleaved sample frames, then the original pad and suffix. Empty regions add no blocks. `WaveOptions` has distinct sample and metadata policies. It defaults to ordinary compression and 24,000 frames per sample block, further capped by the engine's byte limit. Shorten this for frequent small seeks. Every block costs at least 104 bytes in framing and index space plus 88 bytes per archive. Format input, total output, part and engine limits all apply. On failure discard the entire stage.

For prediction, register `PCM_DELTA` with `PcmDelta::new(wave.format())?` on a dedicated writer and choose `Options::default().with_transform(PCM_DELTA)` for samples. Leave metadata untransformed. For reading, register `PcmDelta::reader()` at the same ID. Keep the receipt separately, check its original identity against the approved output, and retain all dependencies. The independent Python recovery reader supports APD1 by explicit choice.

`WaveArchive::open(engine.open_archive(file, trusted_root)?, limits)?` inspects the headers after the 88 + 40 × blocks bytes of index and envelope I/O. `inspection()` reports additional decoded and stored bytes, including record lengths on disk. A file written with the WAVE splitter needs no sample block to open. Other splits can mix headers and samples. The engine range limit must allow a full header block. `read_frames(start..end)` returns only requested interleaved PCM. It verifies each intersecting block. Each operation charges whole blocks against the smaller of the engine's `max_read_work` and the format's `max_decoded_bytes`. One inspection charges all header blocks together. The format's output limit bounds requested sample bytes. Use full verified recovery to check unrelated blocks and the entire file identity.

For a known file, `Wave::sample_range` maps frames to original byte positions. `ArchiveReader::decoded_span` predicts the whole blocks needed without touching payloads. Verify current access before reading and before releasing data. A frame index confers no access rights. A clip-only recipient can receive an archive of the independently approved standalone clip. Keep the source archive, metadata and surrounding frames private.

### Stage long recordings

For a stable, seekable file use `FileWave::open_with_control(handle, expected, limits, &control)`. The trusted `expected` is the entire input's identity. Inspection reads the RIFF fields needed to identify the format and sample interval. Treat these as provisional. Configure the writer for that format. `file.pack_to_staging(&engine, destination, options)` reads the complete source sequentially, checks the format and sample boundaries on the bytes actually staged, and checks the input identity before writing the final index and footer. Use the engine's control during this phase. Keep the source stable throughout. Publish only after successful completion and a fresh authorization check.

The writer checks framing, block count and the known size of untransformed Store segments before it starts staging. It checks variable compressed sizes as each block is produced. Set the file input and archive output budgets explicitly when a recording exceeds the defaults. Seekable input uses one read buffer up to the largest planned block, plus engine workspace, codec memory, the index and the host's I/O buffers. Header inspection charges only the fields it reads to the decoded byte limit. The RIFF length and platform address bounds still apply. An unsupported file can always use ordinary exact streaming, subject to the host's limits.

## Playback

`Movie::open` accepts a narrow progressive MP4 profile with one AVC track, optional AAC-LC, four-byte AVC unit lengths, one contiguous media box, local references, a leading or final movie box, simple edits, square pixels, unscaled display and a contiguous presentation timeline. It uses the [sample tables](https://developer.apple.com/documentation/quicktime-file-format/sample_table_atom), [chunk positions](https://developer.apple.com/documentation/quicktime-file-format/chunk_offset_atom) and [sync sample numbers](https://developer.apple.com/documentation/quicktime-file-format/sync_sample_atom). It checks packet coverage, clock consistency including movie duration, sizes, order and declared restart samples. The [profile and staging guide](PLAYBACK.md#what-is-checked) details the common configuration and picture requirements. The [MPEG-4 audio entry](https://developer.apple.com/documentation/quicktime-file-format/mpeg-4_audio_codec) must describe mono or stereo AAC-LC with a matching channel count and a standard sample rate up to 65535 Hz matching both the decoder configuration and the track clock. Preview verification also compares decoder configuration bytes. It cannot establish visual safety or full codec conformance. Reject complex edits, fragmentation, side references, unsupported track structures or excessive work for this feature. Original opaque recovery remains available for WebM, protected content and all other formats.

`fast_start` moves the movie index to the front by changing local 32- or 64-bit offsets. It preserves all streams and metadata, including potentially sensitive bytes. Approve only for full playback. Inspect and pin the result. `boundaries` splits at the media extent and restart points. `Movie` builds an in-memory output. [`FileMovie`](PLAYBACK.md) operates on a seekable file, checks the whole source as it streams and supports privately staging an output larger than the in-memory limits. It can store the whole changed movie box or only the changed offset tables. Keep the latter separate only when the storage and access tradeoff warrants it. Both reuse media from the retained original.

Use `into_index` on the **actual playback output**. Store the detached index with the approved pin and compare `identity()` to the view output before using it. `seek` selects by presentation time but supplies restart and target indices in decoding order. A cold reader also requests the header and a trailing movie box if present. `ranges(false)` assumes the decoder already has initialization metadata. Feed the selected packets in decode order and drain delayed frames. The window includes audio lead-in when available. It is a byte selection for a player with permission for the complete view. It grants no independent clip rights or frame-accurate audio editing guarantee. Use `Reader::into_view_file` for clients accepting standard Rust Read and Seek. Reapply host authorization for each operation.

`Plan::prepare_with` and `GeneratedView::prepare_with` accept `StreamOptions` before the authorization callback. Start with `library.view_options()` and try shorter literal blocks on prepared video. Larger blocks can help full reads. Small blocks can reduce the work of fetching a seek window. A different recipe requires an exact access decision even when its approved output is identical.

Supply externally produced preview and poster files only after approval. `preview` checks the bytes, frame timestamps, aspect ratio and audio packets. A same-resolution preview can lose detail. `poster` checks an approved frame time and PNG dimensions. The host checks visual correspondence and decides if the image is legible.

`Transcript` renders a restricted [WebVTT](https://www.w3.org/TR/webvtt1/) track from approved, ordered, non-overlapping, plain single-line cues, with millisecond resolution and duration below 100 hours. It escapes markup. Search only a current verified caption view. Results bind to the revision, with no automatic playback permission. Language identifiers are host labels. The substring search uses lowercasing without normalization or stemming.

For exact identifiers across approved captions or page excerpts, use [whole-term search](SEARCH.md). A direct scan, an in-memory text reader and two selective index layouts work without optional codecs. A match identifies one or more destinations in the same revision. Authorize the destination separately.

## Recovery build

From the workspace root run `cargo build --locked -p compression-formats --features recovery --bin ccpack-formats` for JPEG (JLR1), FLAC, facet and PCM (APD1) support. Use it in a constrained process for verified artifacts. The recovery command does not include a reversible DEFLATE method. Keep existing matching readers available for every retained encoding. See the workspace recovery guide and [third-party and fixture notes](THIRD_PARTY.md).

Copyright 2026 Echo-Scorpion. First-party source is licensed under [Apache-2.0](LICENSE). See [NOTICE](NOTICE).
