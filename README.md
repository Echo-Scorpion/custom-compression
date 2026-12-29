# Custom Compression

[![Rust and recovery checks on main](https://github.com/Echo-Scorpion/custom-compression/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Echo-Scorpion/custom-compression/actions/workflows/ci.yml) · [Apache-2.0](LICENSE)

A Rust library for lossless compression when readers often need just part of a file. Encode a message, seek to one page of a larger archive or retain several revisions without storing every unchanged chunk again. A separate formats crate handles selected document, image, audio and video layouts.

**Development status** · Experimental 0.1.0 source candidate. Cargo publication is disabled. Keep your original and a tested recovery path. The wire formats and API can change.

[Guide](docs/guide.md) · [Capabilities](docs/capabilities.md) · [Format reference](docs/format.md) · [Recovery](docs/recovery.md) · [Security](SECURITY.md)

## Try it

Use Rust 1.93 or newer with a linker. The default Zstandard feature also needs a C compiler. Use the MSVC C++ build tools on Windows or a C toolchain on Linux. For a smaller build, set `default-features = false` to keep stored blocks, transforms, verified reads and extension registration.

Run the [included example](examples/site_runs.rs) with the default codecs disabled. If you already have a checkout, start with the last command at its root.

```sh
git clone https://github.com/Echo-Scorpion/custom-compression.git
cd custom-compression
cargo run --locked -p custom-compression --no-default-features --example site_runs
```

```text
checked 259 original bytes, 68 site bytes, 319 portable bytes
```

The synthetic mask starts with 256 zero bytes. Its custom run-length codec needs 8 payload bytes plus 60 bytes of framing. A reader without that codec rejects the block. The example registers the decoder, verifies the original and exports a portable stored block with the same 60-byte overhead. See [how to keep a custom method recoverable](docs/guide.md#keep-a-site-method-recoverable). Other inputs can grow.

See [measured gzip and Zstandard sizes for five synthetic inputs](docs/verification.md#when-compression-adds-bytes).

## Use the library in an application

From the repository root, create `compression-demo` next to `custom-compression`.

```sh
cd ..
cargo new --bin compression-demo
cd compression-demo
```

Add this line under `[dependencies]` in the application's `Cargo.toml`.

```toml
custom-compression = { path = "../custom-compression" }
```

Replace `src/main.rs` with this example.

```rust
use custom_compression::{Engine, Identity, Options, Result};

fn main() -> Result<()> {
    let engine = Engine::default();
    let input = b"batch-7,005.000\n".repeat(512);
    let expected = Identity::of(&input);
    let block = engine.encode(&input, Options::default())?;
    let restored = engine.decode_verified(&block, expected)?;
    assert_eq!(restored, input);
    println!("Recovered {} bytes exactly", restored.len());
    Ok(())
}
```

Run `cargo run --quiet`. The expected output is `Recovered 8192 bytes exactly`. For an actual transfer, supply the expected identity from a trusted catalog or authenticated channel. An embedded checksum alone cannot identify which object you requested.

## Choose a path

| When you need | Start with | Cost to check |
| --- | --- | --- |
| A single bounded response | `Engine::encode` and `decode_verified`, or the borrowed and caller-buffer [variants](docs/guide.md#blocks) | A block has at least 60 bytes of overhead. Compare tiny messages with sending the original. |
| A page from a large file | An [indexed stream](docs/guide.md#streams-and-random-access) and a separately trusted index root | Smaller blocks reduce extra decoding but enlarge the index. Compare page-aligned boundaries with fixed sizes. |
| Revisions and approved previews | [Retention and reads](docs/guide.md#retaining-revisions), scoped stores, manifests and view recipes | Keep the original recoverable. A view has its own identity and authorization. Avoid recompressing already compact media without evidence. |
| Typed data or an application codec | [Sections and trusted extensions](docs/guide.md#structured-data-and-extensions) | Preserve original framing. Distribute compatible readers and test vectors for custom methods. |
| Independent recovery | [Rust and Python readers](docs/recovery.md) with separate trust records | Keep every required dictionary, pin and decoder. Unsupported methods fail closed. |

The default features are `zstd`, `lz4` and `cdc`. Optional `train` enables Zstandard dictionary training, `gzip` enables gzip exchange, `file-store` adds disk storage and `cli` builds `ccpack`. Use the companion `compression-formats` in `crates/formats` for bounded file-aware processing. See the [feature and recovery matrix](docs/capabilities.md).

`Options::default()` makes a local block decision. Without a dictionary it stores inputs below 128 bytes and otherwise tries Zstandard if enabled, then LZ4 if Zstandard is unavailable. It keeps compressed bytes only when they save space. It does not time a network.

The [delivery policy](docs/guide.md#delivery-policy) compares measurements you supply for equivalent, authorized results. By default, a candidate must be within 10% of the fastest eligible median and within 10% of the fastest eligible p95. Two different methods can set those baselines. It chooses the smallest eligible transfer within the configured limits. There may be no qualifying choice. Measure the actual route, including validation, metadata, acknowledgments and first use.

## Build and verify

The status above tracks `main`. To verify a specific revision, select the run with the matching commit SHA.

Run these commands at the repository root. The full independent checks also use Python 3.14 with standard-library Zstandard support.

```sh
cargo fetch --locked
cargo test --locked --workspace --all-features
cargo test --locked -p custom-compression --no-default-features --example site_runs
python -I -B tools/vectors.py
```

[Verification and manual release checks](docs/verification.md) include the minimal build, interoperable readers, offline testing, CLI installation and package inspection. [Contributions](CONTRIBUTING.md) should include synthetic examples and compatibility checks. See the [glossary](GLOSSARY.md) and [change notes](CHANGELOG.md).

## License

Copyright 2026 Echo-Scorpion. First-party code and documentation are licensed under the [Apache License 2.0](LICENSE). See [NOTICE](NOTICE) and the [dependency and fixture notes](THIRD_PARTY.md). Third-party terms remain with their respective owners.
