# Contributing

Start with the [guide](docs/guide.md), [wire definitions](docs/format.md) and [operating boundaries](SECURITY.md). Use an issue to discuss a change that would alter the format, dependency graph or compatibility contract. Keep sensitive reports out of public issues and pull requests.

Follow the [code of conduct](https://github.com/Echo-Scorpion/custom-compression/blob/main/CODE_OF_CONDUCT.md) when discussing designs, reviewing patches and comparing results.

## Work locally

Use Rust 1.93, rustfmt, Clippy, a native C compiler for the default build and Python 3.14 for the independent reader. Run `cargo fetch --locked` once, then follow the [verification checklist](docs/verification.md). For a focused check, run these commands.

```sh
cargo fmt --all -- --check
cargo test --locked --offline -p custom-compression
cargo test --locked --offline -p compression-formats
```

Run the workspace checks before submitting. Explain any missing checks. Keep a change small enough to review and use the repository's existing terminology. Do not commit compiler output, captured documents, private URLs, credentials, personal details, real dictionaries or machine-specific paths.

## What to test

- Keep the crate-level prohibition on unsafe Rust. Preserve the minimal build and optional dependency boundaries. Give new parsing and decoding operations explicit input, output and work limits.
- Include a synthetic round trip and meaningful malformed, truncated, wrong-identity and over-budget cases. Check that errors leave no usable partial output. For access changes, exercise denial, revocation and cache hits.
- Give new encodings a stable identifier and a documented, bounded reader. Never reuse an existing identifier for incompatible bytes. Update the reference, examples, vectors and recovery instructions together. Keep a portable export path.
- Compare equivalent end results on the same machine. Count headers, dictionaries, indexes, cold reads, validation and acknowledgments. Report median and p95 separately and distinguish observations from estimates.
- Check dependency sources and licenses for every affected feature and target. Keep the lockfile, both dependency inventories and notices in sync. Record how synthetic fixtures were made. Include only material you have permission to contribute under the applicable terms.

Contributions to this project's own code and documentation use the [Apache License 2.0](LICENSE). Keep existing copyright and attribution notices. Explain third-party terms before adding any third-party material. Do not include release, publication or visibility changes in an ordinary contribution.
