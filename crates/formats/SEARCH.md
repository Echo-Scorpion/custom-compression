# Find approved pages and timed cues

Use `compression_formats::search` when the host can supply approved UTF-8 text for exactly one revision. A match is a navigation hint. Confirm instructions, quantities and revision state at a separately authorized destination. The index can reveal the vocabulary and all its locations. Protect it as closely as the text.

## Choose a read path

| Situation | Call | What it reads |
| --- | --- | --- |
| One small lookup | `Search::scan` | The approved text once, with full validation |
| Several lookups on a short page list or caption track | `Search::with_text` | Approved text once and a working copy of its decoded strings |
| Repeated searches in a large manual | `Search::find` | Verified directory and at most one logical partition per lookup |
| Many searches under one grant | `Search::with_index` | Verified directory once, then the selected partitions with at most one verified frame buffered |

All four return distinct locations in source order. A page is one-based. A caption interval includes its start and excludes its end, in milliseconds from the start of the media. The returned revision comes from the text view. Retain its complete pin in the trusted catalog. A page lookup must match the selected page in that revision. Check the playback index against the authorized output identity before turning a timestamp into byte ranges. A keyframe can precede the result. Decode forward to the presentation time.

Use the crate's [tested example](src/search/mod.rs) to build a page index. For timed data, use `Transcript::render`, approve the resulting WebVTT view, then use `Search::captions` with the same language and duration. Existing `Transcript::search` supports a different operation, a substring in previously verified captions. Callers of that lower-level routine own all live permission checks.

## Trust and scope

1. Retain the exact original. Keep its independently trusted pin outside the storage backend.
2. In a restricted producer, supply only the page excerpts or timed captions the host approves. Review the contents, destination mapping and producer identity. Bind the producer to its version and configuration. The library neither extracts arbitrary text nor establishes the accuracy of a page number or a caption.
3. Prepare the text view. A search index is optional. Its creation requires current original, producer and exact text-view grants. Store the returned view pins in the trusted catalog after approval. Every index recipe is a separate authorization decision, even if its logical bytes match another recipe.
4. Call a search method for one principal, one text view and one revision. The host callback must check that the view and revision are current and the grant still applies. Indexed lookup checks both view grants, including on a miss or a repeat. It does not fetch the original or require original access. Search can use an intact index without reloading the text, so retirement and revocation must be reflected in the callback. A complete storage audit requires full reads.
5. Authorize each requested page, clip, playback or original separately. Keep source pins, internal counters, query logs and index contents off the client. Use opaque host navigation handles if a revision ID is sensitive. Do not combine users or scopes in a cache. End an operation on logout or a policy change.

A scoped operation is a callback confined to one current principal. It rechecks access per term and before returning. Inside it, stage results locally until the outer call succeeds. The host must prevent side effects from releasing staged data early. An I/O or access failure ends the read session. Search has no catch-all fallback on denial, corruption or expiry. A host can separately perform an authorized scan when an optional index is unavailable. Rebuild a discarded index from its approved input. Original recovery needs neither it nor the text.

## Term rules and scope of validation

A term is one or more Rust Unicode alphanumeric characters with internal ASCII hyphens or underscores. Split on every other character and trim leading and trailing hyphens and underscores. A query must already be one whole term. Lowercase the entire term with Rust's Unicode tables. The raw term and lowercase form must each fit 255 UTF-8 bytes. Longer terms in the text are skipped. Oversized queries are rejected. There is no accent removal, Unicode normalization, full case folding, locale handling, segmentation by language, wildcard, phrase or fuzzy matching. For example, `m-05-03` matches `M-05-03` and `05` does not. Punctuation, including the decimal point, separates terms. Never use a match for numeric comparison.

The writer binds the layout, Unicode version, page or caption context, partition count and complete text view pin to the index. A change requires the matching configuration or a rebuild. Verify the entire text on a scan. With an index, validate all directory entries and the complete selected partition, including any postings beyond the result limit. Lookups can succeed if an unrelated storage frame is damaged. Directory counts that concern several partitions and semantic correctness depend on producer approval. Neither a digest nor structural validation establishes the truth of an index.

## Select a layout and a budget

`Layout::Hashed` is the default. One stable hash places each normalized term into a partition. `Layout::Sorted` groups neighbors in lexical order, shares prefixes and encodes repeated address steps as counted runs. It is effective for catalog labels and regular cue spacing. A vocabulary change can move many sorted boundaries. Compare the **added** bytes across successive revisions. Use the same `with_layout` and `with_partitions` on the producer and reader. Choose a power of two from 1 to 256. The default is 16.

`prepare` keeps the directory and each nonempty partition separate, splitting large pieces at the configured block size. `prepare_grouped` lets adjacent small partitions share a literal frame within a byte target from 1 to the block size. Larger partitions stand alone. The directory stays separate. Grouping can reduce headers and increase decoded bytes per random read. A corrupt frame affects all partitions sharing it. Logical bytes stay identical. Keep the resulting recipe and its permission distinct. Choose using actual searches and count incremental storage, build time and the cost of the approved text.

| SearchLimits field | Default | Applies to |
| --- | ---: | --- |
| `max_text_bytes` | 8 MiB | Size of the approved text view, including its envelope |
| `max_locations` | 16,384 | Pages or cues |
| `max_terms` | 100,000 | Unique normalized index keys |
| `max_postings` | 1,000,000 | Distinct term and location pairs |
| `max_index_bytes` | 16 MiB | Uncompressed index length including its directory |
| `max_partition_bytes` | 256 KiB | Each logical, uncompressed partition |
| `max_hits` | 256 | Returned locations per query. Zero can report presence via `truncated` |

An additional match sets `truncated`. Text scans have no term table. Limit text, locations and hits separately from index limits. Oversized or skewed indexes can be rejected even if the text fits. An individual read must also fit the engine limits. `FormatLimits` applies to producers and caption parsing. The manifest, recipe, decoded frames, session copy, term map, sorted entries, posting buffers, output allocation, scratch space and codec internals cost additional memory. The index byte limit bounds the final logical output. Limit worker memory and concurrent operations externally. Use deadlines and query quotas.

`SearchResult.stats` counts all storage reads in a standalone query. Inside a scope it covers the incremental work for that term. The scoped reader's `stats()` includes opening and every successful read. Count the latter once. Keep measured CPU and backing bytes separate from actual network delivery.

Call `buffers()` inside the scoped operation to inspect retained capacities. A scan reports the UTF-8 copy, reserved once using the validated view length, and the address table including unused slots. An index reports the directory, file tables and most recently buffered frame. These counts exclude temporary memory during preparation, parsing and decoding, dictionary maps, allocator overhead, backing storage and returned results. Enforce process limits separately.
