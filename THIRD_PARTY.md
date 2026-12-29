# Third-party components and test data

This inventory covers the two workspace members together, including optional features, build tools and platform-specific registry entries. An individual build normally uses fewer crates. A consuming project's own lockfile can differ.

[LICENSE](LICENSE) and [NOTICE](NOTICE) identify the first-party work. No dependency source tree, compiled library, native runtime, external renderer or codec executable is shipped here. Third-party components remain under their own terms. [Selected upstream notices](THIRD_PARTY_NOTICES.txt) accompany this inventory, including the native Zstandard and Unicode notices. Retain embedded credits. These materials are **not a complete binary distribution notice bundle**.

## Build and redistribution boundaries

- The core has no native compression dependency with defaults disabled. Its default `zstd` path uses `zstd`, `zstd-safe` and `zstd-sys`. The latter builds native C code by default. Its declaration covers BSD-3-Clause **and** BSD-2-Clause components. Check the actual linked library, generated bindings, build options and any system-provided substitutes.
- `lz4_flex`, `fastcdc`, the Rust compression backend used by `flate2` and the image/audio libraries have separate upstream terms. `unicode-ident` includes Unicode-3.0 terms in addition to a choice of licenses. `r-efi` reports LGPL-2.1-or-later as one of several alternatives. Alternatives in the table are upstream declarations, not license elections.
- Exact DEFLATE reconstruction (DFR1) is **excluded**. The `preflate-rs` 0.7.6 path would bring in `cabac` 0.15.0, declared LGPL-3.0-or-later. Neither dependency is in this workspace or its lockfile. Reading supported ZIP entries and gzip exchange through `flate2` does not implement DFR1. Never retire a reader required for existing data.
- `lepton_jpeg` 0.5.8 identifies Microsoft Corporation as the copyright holder and declares Apache-2.0. Several registry archives, including this one and `default-boxed-derive`, lack a separate top-level license file. Check matching upstream releases, attribution, accompanying material and any additional notices before redistributing dependencies or binaries.
- Check the Rust runtime, linker, OS libraries, codecs, media patents and the terms of any separately supplied renderer, transcode tool or dictionary for the intended artifact and jurisdictions. Complete the review before shipping a binary, a vendor tree, or a product containing third-party parts. No rights in third-party software or data are granted by this project's copyright statement.

## Synthetic fixtures

The small test assets are first-party synthetic inputs and outputs. There are no user documents, photographs, speech, music, business records, trained dictionaries or third-party media collections.

- The core `vectors/` files are tiny framed byte sequences reconstructed by `tools/vectors.py`, including manually constructed stored and literal-only payloads.
- In `crates/formats/vectors/` the two ZIP files were generated with Python `zipfile`. They contain repeated fictional XML and the byte values 0 through 239. One uses streaming descriptors.
- `manual.pdf` contains four numbered example pages created with ReportLab. `pages.pdf` and `pages.map` describe a static selection of pages two and three made with pikepdf. The files reference a standard PDF font and include no font programs. The PDF test checks the selection record and exact bytes. It needs no renderer.
- The PNG, JPEG and WebP image cases were created with Pillow from numeric color quadrants, a gradient with varying alpha, flat pixels and synthetic metadata. They include deliberately unsupported profiles. The video poster is a separate generated test-pattern frame.
- `front.mp4`, `tail.mp4`, `intro.mp4`, `preview.mp4`, `poster.png` and `samples.csv` use generated FFmpeg test patterns, silent audio where present and packet descriptions. These exercise offsets, order, seeking and rejection. No external media tools are required to run the Rust tests. Review media-specific distribution requirements separately from the source license.

## Locked dependency declarations

From the workspace root run `cargo metadata --format-version 1 --locked --all-features` for the package records and `cargo tree --locked --workspace --all-features --target all` for dependency edges. Compare each registry entry with `Cargo.lock`. The table preserves legacy slash notation from upstream metadata.

| Registry crate | Locked version | Declared license |
| --- | --- | --- |
| `adler2` | `2.0.1` | `0BSD OR MIT OR Apache-2.0` |
| `autocfg` | `1.5.2` | `Apache-2.0 OR MIT` |
| `bitflags` | `2.10.0` | `MIT OR Apache-2.0` |
| `block-buffer` | `0.10.4` | `MIT OR Apache-2.0` |
| `built` | `0.7.7` | `MIT` |
| `bytemuck` | `1.25.2` | `Zlib OR Apache-2.0 OR MIT` |
| `byteorder` | `1.5.1` | `Unlicense OR MIT` |
| `byteorder-lite` | `0.1.0` | `Unlicense OR MIT` |
| `cc` | `1.16.0` | `MIT OR Apache-2.0` |
| `cfg-if` | `1.0.5` | `MIT OR Apache-2.0` |
| `claxon` | `0.4.3` | `Apache-2.0` |
| `cpu-time` | `1.0.0` | `MIT/Apache-2.0` |
| `cpufeatures` | `0.2.17` | `MIT OR Apache-2.0` |
| `crc` | `3.4.0` | `MIT OR Apache-2.0` |
| `crc-catalog` | `2.5.0` | `MIT OR Apache-2.0` |
| `crc32fast` | `1.5.0` | `MIT OR Apache-2.0` |
| `crypto-common` | `0.1.7` | `MIT OR Apache-2.0` |
| `default-boxed` | `0.2.0` | `MIT` |
| `default-boxed-derive` | `0.2.0` | `MIT` |
| `digest` | `0.10.7` | `MIT OR Apache-2.0` |
| `errno` | `0.3.15` | `MIT OR Apache-2.0` |
| `fastcdc` | `5.0.0` | `MIT` |
| `fastrand` | `2.5.0` | `Apache-2.0 OR MIT` |
| `fdeflate` | `0.3.7` | `MIT OR Apache-2.0` |
| `find-msvc-tools` | `0.1.18` | `MIT OR Apache-2.0` |
| `flacenc` | `0.5.1` | `Apache-2.0` |
| `flate2` | `1.1.9` | `MIT OR Apache-2.0` |
| `generic-array` | `0.14.7` | `MIT` |
| `getrandom` | `0.4.4` | `MIT OR Apache-2.0` |
| `git-version` | `0.3.9` | `BSD-2-Clause` |
| `git-version-macro` | `0.3.9` | `BSD-2-Clause` |
| `hash32` | `0.3.1` | `MIT OR Apache-2.0` |
| `heapless` | `0.8.0` | `MIT OR Apache-2.0` |
| `image` | `0.25.10` | `MIT OR Apache-2.0` |
| `image-webp` | `0.2.5` | `MIT OR Apache-2.0` |
| `jobserver` | `0.1.36` | `MIT OR Apache-2.0` |
| `lepton_jpeg` | `0.5.8` | `Apache-2.0` |
| `libc` | `0.2.192` | `MIT OR Apache-2.0` |
| `linux-raw-sys` | `0.12.1` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` |
| `log` | `0.4.35` | `MIT OR Apache-2.0` |
| `lz4_flex` | `0.13.2` | `MIT` |
| `md-5` | `0.10.6` | `MIT OR Apache-2.0` |
| `miniz_oxide` | `0.8.9` | `MIT OR Zlib OR Apache-2.0` |
| `moxcms` | `0.8.2` | `BSD-3-Clause OR Apache-2.0` |
| `num-traits` | `0.2.19` | `MIT OR Apache-2.0` |
| `once_cell` | `1.21.4` | `MIT OR Apache-2.0` |
| `pkg-config` | `0.3.34` | `MIT OR Apache-2.0` |
| `png` | `0.18.1` | `MIT OR Apache-2.0` |
| `proc-macro2` | `1.0.112` | `MIT OR Apache-2.0` |
| `pxfm` | `0.2.4` | `BSD-3-Clause OR Apache-2.0` |
| `quick-error` | `2.0.1` | `MIT/Apache-2.0` |
| `quote` | `1.0.47` | `MIT OR Apache-2.0` |
| `r-efi` | `7.2.0` | `MIT OR Apache-2.0 OR LGPL-2.1-or-later` |
| `rustix` | `1.1.7` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` |
| `rustversion` | `1.0.23` | `MIT OR Apache-2.0` |
| `safe_arch` | `0.9.3` | `Zlib OR Apache-2.0 OR MIT` |
| `seq-macro` | `0.3.6` | `MIT OR Apache-2.0` |
| `sha2` | `0.10.9` | `MIT OR Apache-2.0` |
| `shlex` | `2.0.1` | `MIT OR Apache-2.0` |
| `simd-adler32` | `0.3.8` | `MIT` |
| `stable_deref_trait` | `1.2.1` | `MIT OR Apache-2.0` |
| `syn` | `1.0.109` | `MIT OR Apache-2.0` |
| `syn` | `2.0.119` | `MIT OR Apache-2.0` |
| `syn` | `3.0.10` | `MIT OR Apache-2.0` |
| `tempfile` | `3.27.0` | `MIT OR Apache-2.0` |
| `thiserror` | `2.0.24` | `MIT OR Apache-2.0` |
| `thiserror-impl` | `2.0.24` | `MIT OR Apache-2.0` |
| `thread-priority` | `1.2.0` | `MIT` |
| `typenum` | `1.20.1` | `MIT OR Apache-2.0` |
| `unicode-ident` | `1.0.27` | `(MIT OR Apache-2.0) AND Unicode-3.0` |
| `version_check` | `0.9.5` | `MIT/Apache-2.0` |
| `wide` | `0.8.3` | `Zlib OR Apache-2.0 OR MIT` |
| `winapi` | `0.3.9` | `MIT/Apache-2.0` |
| `winapi-i686-pc-windows-gnu` | `0.4.0` | `MIT/Apache-2.0` |
| `winapi-x86_64-pc-windows-gnu` | `0.4.0` | `MIT/Apache-2.0` |
| `windows-link` | `0.2.1` | `MIT OR Apache-2.0` |
| `windows-sys` | `0.61.2` | `MIT OR Apache-2.0` |
| `zstd` | `0.13.6` | `BSD-3-Clause` |
| `zstd-safe` | `7.4.2` | `BSD-3-Clause` |
| `zstd-sys` | `2.2.1+zstd.1.6.0` | `BSD-3-Clause AND BSD-2-Clause` |
| `zune-core` | `0.5.6` | `MIT OR Apache-2.0 OR Zlib` |
| `zune-jpeg` | `0.5.19` | `MIT OR Apache-2.0 OR Zlib` |
