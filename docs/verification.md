# Building, testing and preparing source

These commands start from the root of a clean Git checkout with both packages. The core also builds on its own from an unpacked Cargo archive. Only the full checkout contains the workspace distribution checks, companion crate and CI configuration.

## Tools and reproducibility

Use Rust 1.93.0 with Cargo, rustfmt and Clippy, Git, Python 3.14.0 with `compression.zstd`, and a platform linker. A native C compiler is needed for the default Zstandard builds. Use the MSVC C++ build tools and Windows SDK on Windows, or a C toolchain and development headers on Linux. The reference setup uses 64-bit targets.

Select a pinned Rust toolchain for this shell if needed. These commands show a POSIX shell. On Windows set `$env:RUSTUP_TOOLCHAIN = '1.93.0'` in PowerShell, and use `.exe` for the command-line tools.

```sh
rustup toolchain install 1.93.0 --profile minimal --component rustfmt --component clippy
export RUSTUP_TOOLCHAIN=1.93.0
rustc -Vv
cargo -V
python -V
git rev-parse HEAD
git status --short
cargo fetch --locked
```

The fetch is the only Cargo step that requires registry access when the matching crates are unavailable locally. Select the toolchain and fetch before disconnecting. Use the recorded `Cargo.lock` and a trusted registry cache. For lower memory use set `CARGO_BUILD_JOBS=1`, `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0` and `RUST_TEST_THREADS=1` in the environment. Keep the same settings while comparing results. These instructions reproduce the source selection and checks. Native build output can differ between machines.

## Local checks

```sh
cargo fmt --all -- --check
cargo clippy --locked --offline --workspace --all-targets --all-features -- -D warnings
cargo test --locked --offline --workspace --no-default-features
cargo test --locked --offline --workspace
cargo test --locked --offline --workspace --all-features
cargo test --locked --offline -p custom-compression --no-default-features --example site_runs
cargo doc --locked --offline --workspace --all-features --no-deps
cargo build --locked --offline --release --workspace --bins --all-features
python -I -B tools/vectors.py
python -I -B -W error tools/test_recover.py
python -I -B -W error tools/test_standard.py
python -I -B tools/check_recovery.py
python -I -B tools/check_standard.py target/release/ccpack
```

Set `RUSTDOCFLAGS=-D warnings` for strict documentation checks. Adapt the binary path if `CARGO_TARGET_DIR` is set. The tests cover bounded decoding, damaged input, permission checks, dependency failures, exact reconstruction, standard bodies, synthetic format fixtures and independently generated vectors. The Python checks need only the standard library and the specified Rust build. They do not run a browser, PDF renderer, external player or user study.

The GitHub Actions job runs on public pushes and pull requests targeting `main`. Private pushes and pull requests skip runner allocation. A maintainer can explicitly opt in on a manual dispatch after checking the account's billing and available minutes. A skipped result gives no hosted test evidence. There are no upload, publication or release steps.

## When compression adds bytes

Zstandard reduced 165,055 bytes of repeated text to **89 bytes**. On the pseudorandom input it added 12 bytes, and gzip added 38. Sending the original was smallest in three of the five cases.

These are measured body sizes from the Rust `ccpack` sender. The [test script](../tools/check_standard.py) generates every input. None came from production. Identity sends the input unchanged.

| Case and synthetic input | Identity (bytes) | gzip level 6 (bytes) | Zstandard level 1 (bytes) |
| --- | ---: | ---: | ---: |
| 0 · Empty | **0** | 20 | 9 |
| 1 · `01.000` | **6** | 26 | 15 |
| 2 · One 55-byte UTF-8 line repeated 3,001 times | 165,055 | 575 | **89** |
| 3 · Pseudorandom bytes, seed 831 | **120,003** | 120,041 | 120,015 |
| 4 · One repeated byte (`Z`) | 8,394,406 | 8,182 | **279** |

The counts include each coding's own framing and exclude HTTP headers, transport and storage containers. The comparison measures neither CPU cost nor delivery time. Encoder versions and settings can change the sizes.

The [29 December 2026 verification run](https://github.com/Echo-Scorpion/custom-compression/actions/runs/52580269071/job/162695082261) tested [0.1.0 source at `a388ae1`](https://github.com/Echo-Scorpion/custom-compression/commit/a388ae1b1ff7c5e3523eeb50375fbd4bfb90f3d9) on Ubuntu 24.04 with Rust 1.93.0 and Python 3.14.0. To repeat the check from the repository root with the default target directory, run these commands.

```sh
cargo fetch --locked
cargo build --locked --offline --release --workspace --bins --all-features
python -I -B tools/check_standard.py target/release/ccpack
```

On Windows use `target/release/ccpack.exe`. Python decodes the Rust output and Rust decodes the Python output. The script checks both against the original bytes.

<details>
<summary>Recorded output from the “Check independent readers” step</summary>

Each row gives the case and coding, input bytes, Rust body bytes and Python body bytes. The final total counts each input for all three codings in both directions.

```text
0-identity 0 0 0
0-gzip 0 20 20
0-zstd 0 9 13
1-identity 6 6 6
1-gzip 6 26 26
1-zstd 6 15 19
2-identity 165055 165055 165055
2-gzip 165055 575 575
2-zstd 165055 89 90
3-identity 120003 120003 120003
3-gzip 120003 120041 120061
3-zstd 120003 120015 120016
4-identity 8394406 8394406 8394406
4-gzip 8394406 8182 8183
4-zstd 8394406 279 279
52076820 verified original bytes in both directions, 15 invalid inputs rejected
```

</details>

## Local install

Install into a new, empty directory outside the source tree. Pick a different directory if the example name exists. The following installs the default codecs and CLI with gzip exchange. Use the separate recovery binary for supported site methods only in a constrained environment.

```sh
cargo install --locked --offline --path . --features cli,gzip --bin ccpack --root ../compression-tools
../compression-tools/bin/ccpack --help
../compression-tools/bin/ccpack decode vectors/plain.ccb ../decoded-abc.bin --expect ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
```

The new file must contain exactly `abc` without a trailing newline. The digest above belongs only to the shipped example. Use the [recovery checklist](recovery.md) for real files.

## Inspect both packages and try the examples

Use a clean committed Git checkout and a **new** sibling directory outside any enclosing Cargo workspace. Cargo removes relative path dependencies during packaging. Until the core is published, Cargo cannot resolve the companion against a registry alone. The command below supplies the checked-out core for that invocation via `--config`. It does not change global settings, deploy anything or put a local path in the normalized manifest.

```sh
cargo package --locked --offline -p custom-compression --all-features
cargo --config "patch.crates-io.custom-compression.path='.'" package --locked --offline -p compression-formats --all-features
python -I -B tools/check_distribution.py --extract ../verified-crates
python -I -B tools/check_examples.py --packages ../verified-crates
```

The two archives are in `target/package/` by default. The checker compares every package member with tracked source or inspects the generated manifest, lock and revision record. It checks license and notice inclusion, registry declarations and locked dependency checksums. Extraction starts only after both checks pass.

The consumer check runs each README in a fresh application. Its temporary formats consumer resolves the matching extracted core with a local Cargo patch. The expected outputs are `Recovered 8192 bytes exactly` and `2 members, exact XML recovered`. For both examples against the checkout use `python -I -B tools/check_examples.py`.

Run the tests again against the extracted code. Invoke from the original checkout root so that the command-line patch resolves the sibling core.

```sh
cargo test --manifest-path ../verified-crates/custom-compression/Cargo.toml --locked --offline --all-features
cargo --config "patch.crates-io.custom-compression.path='../verified-crates/custom-compression'" test --manifest-path ../verified-crates/compression-formats/Cargo.toml --locked --offline --all-features
```

Use both crates from the same checkout for ordinary development. The locally patched test verifies the pair together. It cannot establish registry availability. Keep the source tree, license files, notices, vectors and lockfile together. For a local source archive run `git archive --format=tar --prefix=custom-compression/ -o ../custom-compression-source.tar HEAD` with a fresh output name. Extract in a new location and repeat the offline build, examples and recovery checks. The Git packaging checks require a clean Git checkout.

## Before any future release

1. Record the exact commit, toolchain, target, enabled features, linked native components, test logs and archive hashes. Recheck clean builds on each advertised platform and test a minimal downstream consumer.
2. Check every included file and the proposed public history for private material. Confirm ownership, fixture provenance, SPDX metadata, upstream terms and accompanying notices for each artifact. See [third-party notes](../THIRD_PARTY.md). Review binary and media obligations separately.
3. Validate old readers, dictionaries and compatibility vectors against each changed encoding. Keep a tested migration and independent recovery path. Document exclusions and unsupported inputs in the change notes.
4. Review dependency advisories and the reporting channel in [SECURITY.md](../SECURITY.md). Confirm a confidential contact and response process before inviting public reports.
5. Obtain owner approval for visibility, names, supported versions, package registration order and each publication artifact. Both manifests inherit `publish = false`. A future registry release would need a separately reviewed metadata change and a resolvable matching core. No command here publishes, tags or releases anything.
