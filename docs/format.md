# Experimental binary formats

All integers are unsigned little-endian unless indicated otherwise. All byte offsets start at zero. A reader must reject unsupported versions, unknown flags, extra bytes, inconsistent lengths and unsupported dependencies. Apply application limits before allocating. All SHA-256 values are 32 bytes in their natural digest order.

## CCB1 block

| Offset | Width | Value |
| ---: | ---: | --- |
| 0 | 4 | ASCII CCB1 |
| 4 | 2 | Codec identifier |
| 6 | 2 | Transform identifier |
| 8 | 1 | Flag bit 0 indicates a dictionary |
| 9 | 3 | Zero |
| 12 | 4 | Original length |
| 16 | 4 | Intermediate length before applying the codec, equal to original length for transform zero |
| 20 | 4 | Encoded payload length |
| 24 | 32 | SHA-256 of original bytes |
| 56 | 0 or 32 | SHA-256 of the exact external dictionary if flagged |
| 56 or 88 | Variable | Exactly one encoded payload |
| End minus 4 | 4 | CRC-32/ISO-HDLC over all preceding block bytes |

The length is exactly 60 plus payload length and any 32-byte dictionary reference. Codec zero stores its input as is. Codec 1 stores one standard [Zstd frame](https://www.rfc-editor.org/rfc/rfc8878.html) and is the only codec with an external dictionary in this version. Codec 2 stores one [LZ4 block](https://github.com/lz4/lz4/blob/dev/doc/lz4_Block_format.md) without a length prefix. IDs 32768 through 65535 are reserved for explicitly registered site methods. Each incompatible decoding change needs a separate ID. Agree on these IDs out of band.

First check lengths and CRC, resolve the method and any required dictionary, then decode exactly the intermediate length, reverse the transform and verify the original length and digest. Reject concatenations. The CRC detects accidental damage to encoded bytes, even when it would leave the decoded content unchanged. Neither embedded check establishes provenance. A trusted external identity is required to distinguish a substituted, internally consistent original.

The [stored test vector](../vectors/plain.ccb) contains ASCII `abc`. It was generated independently from the table above.

## CCS1 indexed stream

| Segment | Bytes | Contents |
| --- | ---: | --- |
| Magic | 4 | ASCII CCS1 |
| Records | Variable | For each nonempty original slice, one u32 framed length followed by exactly that many bytes of CCB1 |
| Terminator | 4 | Zero |
| Index | 40 × count | In record order, u32 framed length excluding the prefix, u32 original length, SHA-256 of the entire CCB1 block |
| Footer | 80 | u32 count, u64 total original length, SHA-256 of concatenated originals, index root, ASCII CEND |

The index root is SHA-256 of the concatenation of the four magic bytes, the exact index bytes, the first 44 footer bytes, and the four end bytes. Empty streams have zero records, no index entries and the digest of zero bytes as the original digest. Their total length is 88. All records must have nonzero lengths. Reject any bytes after the footer.

Sequential recovery checks every frame and reconstructs the expected index, footer and length. Compare them to the input verbatim. Check the whole original against an external identity before release. A seekable reader uses the final 80 bytes to locate the table. Require an independently trusted root, exact coverage of both record bytes and original bytes, consistent lengths, terminator and markers. Verify each accessed length prefix, framed digest, block and original slice length. An unread block may still be damaged. The index and individual reads can only establish what they checked.

The [one-record vector](../vectors/plain.ccs) wraps the stored block above. It is 195 bytes long and has index root `6115528cae54b0f8fa24e1545a36e6094eb14880bcfd33d2e1b9fa9e91f870f1`.

## Transform identifiers

Every transform resets at a block or section boundary and consumes exactly its declared input and output lengths. Operations on fixed-width integers use little-endian words, arithmetic modulo the word width and no alignment padding. A partial word is an error. Site transform IDs 32768 through 65535 have the same out-of-band registration rule as codecs. Other unassigned IDs are unsupported.

| ID | Contract |
| ---: | --- |
| 0 | Identity |
| 1, 2, 3 | For words of 2, 4, 8 bytes respectively, emit byte zero of every word, then byte one of every word, and so on |
| 4, 5, 6 | Subtract the preceding word, initially zero, then group bytes as for 1, 2, 3 respectively |
| 7, 8 | Packed second differences for 4, 8 byte words respectively |
| 9 | Decimal digit pairs with escapes for high bytes |
| 10 | Exact binary64 tags |
| 11 | Exact binary64 tags with input presence bytes |
| 12 | A table of independently transformed sections |

For 7 and 8, take consecutive differences twice. Initialize both the previous word and previous difference to zero. Interpret the resulting word as a signed two's-complement integer. Map nonnegative x to 2x and negative x to −2x−1. Form consecutive groups of up to 128 words, continuing the predictor across groups. Precede each group with one byte holding the minimum number of bits needed for its largest mapped value. Zero requires zero bits. Write each mapped word at that width, least significant bit first, filling low bits of each byte first. Pad the final byte of each group with high zero bits. Reject larger than necessary widths, widths above the word size, nonzero padding and surplus bytes. The original length fixes the number of words.

For 9, greedily pair adjacent ASCII digits from the left. Replace each pair by a byte equal to 128 plus its two-digit value. Copy other ASCII literally. Escape bytes 128–255 as 255 followed by the original high byte. Reject 228–254 in code position, incomplete escapes and escaped ASCII.

For 10, replace each little-endian IEEE binary64 with one tag and its following payload. For 11 the original value starts with a presence byte. Copy 0 (missing) and 1 (null) as single tags with no payload. A present value has original prefix 2 followed by eight original bytes. Replace the prefix and value together with the appropriate numeric tag and payload. Restore prefix 2 for every numeric tag in mode 11.

| Tag | Value |
| ---: | --- |
| 2–249 | The tag minus two as binary64 |
| 250 | Signed 16-bit integer converted to binary64 |
| 251 | Signed 32-bit integer converted to binary64 |
| 252, 253 | Signed 32-bit integer converted to binary64 and divided by 1,000 or 1,000,000 respectively, using round to nearest with ties to even |
| 254 | Eight verbatim bytes |

Only use a shorter tag if decoding reproduces the exact original bits. Preserve negative zero, payload bits and any exceptions verbatim. Tag 255 is invalid. Tags 0 and 1 are invalid in mode 10.

For 12, a u16 section count from 1 through 4,096 precedes the table. Each 10-byte entry records the u16 transform ID (only 0–11), u32 original length, and u32 transformed length. Both lengths are nonzero. The transformed sections immediately follow the table, in order with no padding. Check both sums and require exact coverage. The table and its data together form the intermediate bytes fed to the codec. Sections share the block identity and codec. To read parts independently, use separate CCS1 segments.

## CMR1 revision manifest

The protected catalog pin contains a revision (u128 scope, u128 item, u64 version), an original identity (u64 length and SHA-256) and the SHA-256 of all manifest bytes. Neither a pin nor a content digest is a bearer credential.

| Segment | Bytes | Contents |
| --- | ---: | --- |
| Marker | 4 | ASCII CMR1 |
| Revision | 40 | Scope, item and version |
| Original | 40 | Length and digest |
| Counts | 8 | u32 block count, u32 dictionary count |
| Dictionaries | 36 each | SHA-256 and u32 byte length, strictly increasing by digest |
| Blocks | 40 each | u32 CCB1 length, u32 original slice length, SHA-256 of the framed block |

Look up blocks and dictionaries using the manifest scope, object type and digest. A revision may repeat block references. Empty originals have zero blocks. Verify the independent pin, exact metadata size, totals, nonempty chunks, bounds and total coverage. Dictionary count cannot exceed block count. Store each required dictionary once per scope. Each block dictionary reference must have an entry in the manifest. Reject missing or altered dependencies on access. Check a restored whole against the separately trusted original. No predecessor reference exists.

## CMI1 optional source index

Each independently pinned layout can use an immutable original for its verbatim blocks. This placement leaves CMR1, CCB1 and CVR1 unchanged. The host protects the source pin and the index identity (u64 length and 32-byte digest). A view keeps its own pin. A separate supplemental store contains the exact manifest, all listed dictionaries, original blocks without mapped payloads, selected recipes and their literal blocks. A literal is retained even if its key also has a mapping.

| Field | Bytes | Meaning |
| --- | ---: | --- |
| Marker | 4 | ASCII CMI1 |
| Manifest | 32 | Exact CMR1 digest from the protected pin |
| Count | 4 | Number of verbatim occurrences |
| Entries | 40 × count | Zero-based u32 ordinal in the CMR1 part list, 32 bytes from CCB1 offsets 24 through 55, 4 original CRC bytes |

Ordinals strictly increase, stay in bounds and identify records whose stored length equals plain length plus 60. Repeated keys must agree on lengths, content digest and CRC. Use the earliest indexed occurrence for a lookup. A canonical writer records every verified verbatim occurrence. There are no trailers. Empty inputs and layouts with no mapped blocks have a 40-byte index.

For a mapped entry, add preceding CMR1 plain lengths to locate the bytes. Rebuild CCB1 with codec, transform and flags zero, all three lengths equal to the declared plain length, the saved plain digest, the exact source interval and saved CRC. Verify the complete stored frame against its CMR1 digest before decoding. A matching length alone never admits a block. For independent recovery without the index, compute the plain digest and CRC over the corresponding bytes and accept only an identical stored-frame digest. Use the ordinary verified supplemental object for any other representation.

## CVR1 view recipe

The application approves a view pin binding the source pin, specification, output identity and SHA-256 of the complete recipe. Look up the recipe under the source scope and digest. Validate every binding before reading dependencies. Use an authorization decision specific to that exact recipe digest.

| Segment | Bytes | Contents |
| --- | ---: | --- |
| Marker | 4 | ASCII CVR1 |
| Source | 112 | Revision, original identity, manifest SHA-256 |
| Specification | 72 | u16 kind, u8 fidelity, u8 zero, u32 quality, request SHA-256 and producer configuration SHA-256 |
| Result | 40 | Output length and SHA-256 |
| Count | 4 | u32 number of pieces |
| Pieces | Variable | Each starts with a one-byte tag |

Tag 1 carries a u64 original offset and u64 length. Tag 2 carries a separate literal stored as a u32 framed length, u32 decoded length and SHA-256 of an entire CCB1 block in the same scope. Literals carry no external dictionary. All pieces have positive lengths. Sum the decoded lengths with overflow checks and require exact coverage of the result. An empty view has zero pieces. A range can skip nonintersecting dependencies. A full view verifies its complete output identity.

Kinds 1 through 14 denote page, page group, package member, thumbnail, region, drawing, playback, audio, waveform, caption, text, tile, poster and search index in that order. Deny unrecognized values by default. Coordinate host-defined values in the deployment catalog, preferably from 32768 through 65535. An older catalog may already use 14 for another purpose. Preserve its historical meaning for those exact recipes. Recognize a search index only through a trusted catalog entry matching the complete specification, producer, source and recipe. If assignments overlap, use a new ID for newly created local recipes, or keep search disabled until the host can distinguish them. Never relabel an existing recipe in place.

Fidelity 1 through 6 denotes preview, exact pixels in the declared raster space, exact extracted member, original streams, exact samples and other derived output. These are producer declarations. Validate content-specific properties before granting access. No declaration converts a view into a verified original.

## CCL1 compact file

Keep the [pin](#portable-catalog-pins-and-local-store-convention) of the original, the pins of all selected views and the SHA-256 of the **entire directory** in an independent trusted catalog. A compact file is an immutable physical placement of one revision. It can recover the entire original. It is unsuitable for direct release to a view-only recipient. Existing block, dictionary, manifest and recipe identities do not change.

| Directory field | Bytes | Contents |
| --- | ---: | --- |
| Marker | 4 | ASCII CCL1 |
| Directory length | 4 | u32 including all 16 header bytes |
| Manifest length | 4 | u32 size of the complete CMR1 record |
| View count | 4 | u32 number of following length-prefixed recipes |
| Manifest | variable | CMR1 for the pinned revision |
| Recipes | variable | For each selected view in the specified order, u32 size and the complete CVR1 |

Verify the directory length before allocating, then the digest before parsing. Require the complete manifest binding. Require a matching source pin in every recipe and distinct recipe digests. Apply all CMR1 and CVR1 structural rules. Sum the output lengths of all views under a separate ceiling. Reject unconsumed directory bytes.

The body begins at the directory length. Enumerate every required object in the following order.

1. Each dictionary in CMR1 order, already strictly sorted by digest.
2. Each stored block in CMR1 occurrence order.
3. Each literal block in directory recipe order and then instruction order within its recipe. Source instructions require no additional body objects.

Append the exact object bytes on the first occurrence of a key. The key consists of the object kind (dictionary or block) and its declared digest within this scope. Repeated declarations must agree on stored and decoded sizes. A frame appearing as both original and literal takes one body slot. Sum **only the first occurrences** to derive offsets. No extra lengths, padding, trailers or externally resolved dependencies are allowed. The file size must match the computed end exactly.

Before decoding, verify the stored length and digest against the selected object declaration. Check the ordinary CCB1 and dictionary rules. A successful range does not certify unrelated objects. A physical audit checks the directory and the bytes of every distinct object. To test logical recovery, also verify the complete original and the outputs of every selected recipe. Neither a digest nor possession of a view pin grants access.

The [reference file](../vectors/plain.ccl) uses a 482-byte directory followed by a single 63-byte frame for both occurrences of `abc` in the original and the literal in `bcabc`. See [recovery](recovery.md#recover-a-compact-file) for the two separately pinned outputs.

## CCP1 job pack

Export the exact outputs authorized for one job in one scope. An entry is an original or an independently identified view, in either case an output that can be recovered on its own. Numeric IDs are never paths. A pack contains no user-supplied names, active code, site-specific transforms, source manifests, external dictionary references or instructions to follow.

| Segment | Size | Contents |
| --- | ---: | --- |
| Marker | 4 | ASCII CCP1 |
| Data | Variable | Nonempty CCB1 frames with codecs 0, 1 or 2, transform zero, no dictionaries, no length prefixes |
| Block table | 40 × blocks | As for each CMR1 block, in physical order |
| Entries | 192 × entries + 4 × references | Each entry header immediately followed by its zero-based u32 block numbers |
| Footer | 112 | Job, counts, logical bytes, root and ASCII PEND |

The footer begins with u128 scope, u128 job ID, u64 issued time, u64 expiry time and u64 generation. Times are UTC seconds since the Unix epoch. Next come u32 block count, u32 entry count, u32 reference count, u64 total output length across all entries, 32-byte root and end marker. The root is SHA-256 of the concatenation of the marker, complete block table, complete entries including references, first 76 footer bytes and the end marker. Require a trusted root independent of the pack.

An entry header has the following fields in order.

| Bytes | Field |
| ---: | --- |
| 40 | Revision in CMR1 order |
| 4 | Zero for an original or one for a view |
| 32 | Approved recipe digest or all zeros for an original |
| 72 | View specification as in CVR1 or all zeros for an original |
| 40 | Output length and SHA-256 |
| 4 | Reference count for this entry |

Require at least one entry. Reject scope mismatches, invalid intervals, unknown flags, repeated entries and nonzero original-only padding. Use strictly increasing numeric item then version order. Within a revision list the original first if present, then views in increasing recipe digest order. Store each framed block only once. The first use of a new ordinal must be the next unused table index. Check exact coverage of the data, index, every entry and all referenced blocks, including the zero-block case. Charge logical size for every repeated output occurrence. Enforce the storage, metadata and chunk limits before allocating space in the pack. An encoder may need a larger temporary buffer than its final output or it may reproduce an existing frame. Account for this scratch separately using the block and working memory limits. Reserve mandatory metadata and check capacity for each distinct frame before appending any of its bytes.

Validate the catalog prior to using its identifiers. Check the host's expected job, generation and half-open time interval and recheck authority during use. For a range, verify every touched frame against the pinned block table and its recovered length and identity. For complete recovery also compare the output to the entry's identity. A full scan covers every entry. A valid pack conveys neither an entitlement nor a guarantee of currency by itself.

The independently generated [615-byte example](../vectors/plain.ccp) has one stored block, two entries and three references. The original is `abcabc` and the view is `abc`. Its root is `7e2472599a12162f791415bb8a12096ec87f9f62e7ac186aa44f829f25a1978b`.

## Portable catalog pins and local store convention

The host may persist a trusted selection with `Selection::to_bytes`. Verify with `Selection::from_bytes` against a separately trusted SHA-256 of the complete record. These records bind data for restoration. Store permissions, holds, freshness and the catalog's own trust evidence separately.

| Marker | Bytes | Fields after the marker |
| --- | ---: | --- |
| CPN1 | 116 | Revision, original identity, manifest digest |
| CVP1 | 260 | Same 112-byte source binding, 72-byte view specification, 40-byte output identity, recipe digest |

Lengths include the four-byte marker. A view pin exposes the source identity and must remain private even when the view can be shared. Use a view-only job pack when the recipient should not see the source binding.

The local reference backend stores one flat directory with the cooperative lock file `.library.lock`. Each key begins with the scope ID in 32 lowercase hexadecimal digits followed by a period. The four suffix types are `r.ITEM.VERSION`, `b.DIGEST`, `d.DIGEST` and `v.DIGEST` for manifest, encoded block, dictionary and recipe respectively. ITEM and VERSION are fixed-width numeric hex with 32 and 16 digits. DIGEST is the 64-digit lowercase SHA-256 of the entire stored object. These encodings contain no filenames from uploaded data. A complete, quiescent backup of this directory and its protected catalog can be restored without a database. Other storage adapters supply their own export and recovery steps.

## CCT1 transient transfer

Use only within an authenticated, ordered transfer session. These messages never appear as retained dependencies. Reset and send a freshly authorized, independently readable result if prior state is lost. Stored restoration requires none of the transfer history.

An application must authenticate the current request binding and a separate 72-byte receipt. This receipt is the SHA-256 of the entire packet followed by its expected **output** identity (u64 length and SHA-256). A packet contains the following fields.

| Offset | Size | Content |
| ---: | ---: | --- |
| 0 | 4 | `CCT1` |
| 4 | 4 | u32 mode, 0 for plain instructions or 1 for a single CCB1 block |
| 8 | 32 | Digest of the preceding accepted packet, or an application-chosen fresh public start value |
| 40 | Rest | Complete instruction data according to mode |

Mode 1 permits only built-in Zstd or LZ4 without a dictionary or transform. No application codecs, hidden source frames or spare bytes. Decode the entire CCB1 before executing its instructions. Check the receipt and prior digest before decoding. Both modes limit the complete packet to `max_encoded_block` and `max_stored_bytes`, the instruction stream to `max_block` and the instruction count to `max_chunks`. Limit total output to `max_range_bytes`, `max_total_bytes`, `max_read_work` and `max_expansion` times the larger of one and the stored count after offset 40. Also enforce ordinary inner frame limits.

Consume instructions until the exact end. Each begins with a nonzero u32 length and a u32 backward distance.

- Zero distance introduces that many literal bytes of the specified length. Append those bytes to both result and literal history.
- Positive distance identifies the byte that many places before the current end of literal history. Require distance at least length and at most both the agreed history capacity and available literal count. Copy length bytes starting there to the result. Copies do not change literal history.

History is the suffix of literal bytes, including earlier literals in this message. Its negotiated capacity is at most `u32::MAX`. The sender may forget older parts sooner. The receiver must not. Clear both ends on an authority or revision change. A receiver must verify the exact result length and digest before committing history, exposing output or acknowledging the packet digest. Failed validation leaves the last acknowledged state intact. No instructions represent an empty output. A client may hold unrelated extra information in its own catalog, but no decoder may use it as history.

## CCU1 transient updates

These packets are optional and require **both** a trusted complete previous result and an independent expected next version. All fixed integers are little endian. A version stamp is SHA-256 of the four bytes `CCV1`, a 32-byte selection digest, revision u64, result length u64 and SHA-256 of the result. Require the same selection and a strictly greater next revision. The request supplies the 32-byte prior stamp. The expected selection may be implicit in a trusted session. Always supply the next revision and 40-byte identity to the receiver outside the packet.

| Field | Bytes |
| --- | ---: |
| Magic CCU1 | 4 |
| Mode u32 | 4 |
| SHA-256 of CCU1 followed by prior and next stamps in order | 32 |
| Body | variable |
| CRC32 of all preceding bytes in the packet | 4 |

Mode 0 contains edits and mode 2 contains the complete replacement. Set bit 0 for a single CCB1 encoding of that body with Zstandard or LZ4, transform 0 and no dictionary. Reject all other modes. Delimit each packet externally. An inner block in mode 3 must match the trusted next identity.

Read edits until the body ends. Each edit contains three unsigned integers and a literal. Use canonical unsigned base-128 integers with least significant group first, bit 7 indicating continuation, 1 to 5 bytes, no redundant final zero group and a maximum of 2³²−1. Copy the first count from the current base cursor and skip the second count. Append exactly the third count of literal bytes from the script. Advance the cursors. At least one of skip and insert must be positive. Append the entire remaining base as an implicit tail. An empty script is valid only for identical bytes. Reject overrun, incomplete coverage, excess instructions, incorrect size or digest, stale context or a failed application check.

The original and target must each fit the block, working, total, range, read work and u32 bounds. Bound the packet by encoded block and stored byte limits. Bound target expansion relative to the **whole packet**. Bound the decoded script by both block and intermediate limits. Count a replacement as one instruction against the chunk count. A compressed script plus the target must fit the working byte limit. Inner blocks retain their own checks. The working byte limit covers a block's scratch and output, separately from caller-owned inputs, packet assembly, instructions, codec internals and host validation. Bound aggregate concurrency separately.

Choose and validate the application context outside the packet. Use separate contexts when the schema, ordering, selection or sharing boundary changes. Keep independent test cases for both the base and the intended target. See the [update tests](../tests/updates.rs).

## Standard exchange bodies

This interchange profile has no additional private header. Supply the chosen method and trusted length and SHA-256 externally. Identity is exactly the original bytes. An empty original has zero identity-body bytes and a real member or frame for compressed methods. Byte equality of independent **compressed** outputs is unnecessary.

* The gzip method accepts one [RFC 1952](https://www.rfc-editor.org/rfc/rfc1952.html) member using DEFLATE. Bound its header, including optional fields, to 65,536 bytes. Never use a name in a header as a destination. Require a complete stream, checksum, original size, no trailing bytes and a match to the trusted identity.
* The Zstandard method accepts one ordinary [RFC 8878](https://www.rfc-editor.org/rfc/rfc8878.html) frame with no external dictionary. Reject skippable frames, a nonzero dictionary identifier and trailing data. If present, the declared original size must agree. Apply the 8 MiB window bound in [RFC 9659](https://www.rfc-editor.org/rfc/rfc9659.html#section-3) on both sides. A single-segment frame uses its original size as the window. For other frames validate the window descriptor before native frame inspection. Encoders can emit large results using a smaller window.

General streams in these formats may fall outside this restricted profile. Do not claim to support arbitrary HTTP content coding or enabled encodings merely from support for these functions.

## Approved text and optional search indexes

These are opaque derived view payloads for the optional formats crate. The original and the general storage reader have no dependency on them. Discard and regenerate them if incompatible. Require a trusted view pin and current access to both the text and its exact index. The host must separately authorize the destination.

`PAG1` is the four bytes of its name, a positive u32 page count, then strictly increasing records of u32 page number (from 1), u32 byte length and that many nonblank UTF-8 bytes. Control characters other than CR, LF and tab are prohibited. The text view uses kind 11 and request bytes `plain-page-text-v1`. The caption alternative uses the restricted plain WebVTT producer, kind 10, with its language and duration context. See [supported search profiles](capabilities.md#files-and-records).

Both index layouts use kind 14 with derived fidelity, quality zero and producer bytes `whole-term-v1`. Concatenate the four-byte marker, Rust's Unicode version as three bytes, a one-byte caption flag, u16 requested partitions and the complete 260-byte text view pin for the request. The pin includes the revision, text producer and exact approved output. Integer fields are little endian unless marked variable. Variable numbers are unsigned u32, least significant seven bits per byte first, bit 7 set on all but the last byte, at most five bytes and shortest encoding only. Omit no required field and allow no trailing bytes.

The first 20 bytes consist of a marker, u16 requested partitions (one power of two between 1 and 256), u16 flags (0 page, 1 caption), then three u32 counts for locations, distinct terms and postings. A posting counts each normalized term once per location. A key is a nonempty normalized term in at most 255 UTF-8 bytes. Compare keys in byte order. Each term has a positive variable posting count and a list of locations. Start each list at zero. A page step is the positive variable difference from the previous page. A time step is the variable gap from the previous cue end, then a positive variable duration, both in milliseconds. Adjacent intervals can have zero gap. Arithmetic must fit u32, with intervals inside the approved track.

- `SIX1` follows the common fields with one absolute u32 end offset per requested partition. Empty partitions are permitted. Route a key with the low bits of the first SHA-256 byte of its normalized UTF-8 representation, masked by the partition count minus one. Partition contents repeat a u8 key length, that many key bytes, the posting count and the individual steps. Reject unsorted, duplicate or misrouted keys.
- `SIX2` adds the absolute u32 directory end. For T terms use K = min(T, requested partitions) groups. Include K absolute u32 end offsets followed by K strictly increasing first keys, each prefixed by a u8 length. A group at zero-based position i contains term ordinals from floor(i × T / K) through floor((i + 1) × T / K) exclusive. No groups exist when T is zero. Choose the last first key at or below the target. For the first entry read only its posting count and list. For every later entry read a u8 common byte count and u8 suffix length, then the nonempty suffix, posting count and list. Reconstruct the full key before checking UTF-8. Require an exact longest common prefix, increasing keys and the next group's exclusive upper bound. A single posting uses one step. For multiple postings encode maximal runs of identical steps as a positive variable run length followed by that step. Run lengths must sum to the exact posting count.

Bodies immediately follow the directory in order, ending at the exact payload size. Directory and partition lengths are logical lengths. An encoder may group adjacent partitions into one verified frame, or split a long one across frames. Neither choice changes the logical bytes. A range read checks the directory and the requested partition. Global agreement across partitions and semantic validity remain producer obligations. To validate a newly supplied index independently, reconstruct the entire expected payload from its approved text and compare bytes before accepting it.
