# Changes

## Unreleased

Initial standalone source candidate for the 0.1.0 workspace.

- Added bounded blocks and indexed streams with Store, optional LZ4 and Zstandard, dictionaries, reversible transforms and trusted codec registration.
- Added scoped revision storage, verified range reads, separately approved views, offline packs, resumable downloads, standard exchange bodies and delivery policies.
- Included independent byte vectors, the Python recovery reader and Rust command-line tools.
- Separated optional ZIP, PDF-record, image, drawing, audio, video, caption and search profiles into the formats crate.

The source tree includes no application-specific framing adapter. Identifier 0x8101 (DFR1) has no bundled implementation. Keep a matching independent reader for stored material that needs it.

All formats are experimental. Before changing an encoding, add an explicit compatibility case, preserve earlier readers and verify a portable export. See the [wire definitions](docs/format.md) and [recovery guide](docs/recovery.md).
