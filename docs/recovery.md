# Recovery without the application

Keep the expected identities, archive roots, job authorizations and dictionary copies with independently protected recovery records. Keep tested decoders separately from the content. Back up source objects and metadata together. Run a restore drill with a new destination before deleting any source.

## Operator checklist

1. Confirm authority and identify the exact expected output. For a job confirm scope, job ID, generation, trusted root, validity period and whether the requested entry is an original or a view. Check a trusted clock. For a single block or indexed stream obtain the original SHA-256. The independent indexed stream reader also requires the root.
2. Work on a copy in a private directory. Constrain memory, elapsed time and temporary storage. Set an output limit appropriate to the task. Keep uploaders and untrusted writers out of this directory. A pack is plaintext and the recovery operator must have permission for the whole pack.
3. Verify the artifact before extraction where possible. Use a new destination on a local filesystem supporting hard links. On failure, quarantine the input, discard incomplete staging, record the cause, restore missing dependencies from backups and retry with fresh files. Never lower integrity checks to open a damaged artifact.
4. Compare the recovered identity with the independent record and reconfirm rights at handoff. A byte match cannot decide whether content is current, safe to open or appropriate for the task. Application data may still require its own schema and state validation. Use the actual approved viewer or processing workflow.
5. Remove private working copies according to host policy. A crash can leave private staging files or directories. File publication does not guarantee survival of power loss on every filesystem.

## Two implementations

The Rust tool is `ccpack` from `cargo build --release --locked --features cli`. Use `--help` for commands. Its default features include Zstd and LZ4. See the [guide](guide.md) for staging, indexed reads and job permissions. The CLI has no site extensions.

The independent [Python reader](../tools/recover.py) runs with the standard library alone. Use Python 3.14 with [compression.zstd](https://docs.python.org/3.14/library/compression.zstd.html) for the complete portable profile. The script implements the [LZ4 block format](https://github.com/lz4/lz4/blob/dev/doc/lz4_Block_format.md), stored data, all built-in byte transforms including mixed sections, dictionary lookup by digest, archive validation, job catalog validation and staged recovery. It can also restore a pinned original or view from a quiescent copy of the local reference store. Site methods are disabled by default. It cannot load arbitrary code, discover remote object stores, inspect media, contact a permissions service or validate a business record. Export site-specific and retained data to the portable profile before retiring infrastructure.

For a verified producer using the [APD1 integer sample transform](capabilities.md#extension-register) at site ID `0x8202`, append `--transform apd1` to the Python block, archive or backup command. This enables only that transform in a top-level block. It uses no media runtime. The ordinary codec, size, integrity and dependency checks still apply. Portable jobs reject extensions. Recovery restores exact bytes without interpreting permissions or WAVE headers. Use the Rust formats build for FLAC and other documented site codecs.

Copy `recover.py` alone and run with `-I -B`. The following values are for the synthetic [examples](../vectors/) only. Obtain actual pins separately. Omit the output argument for verification only. A job verification without `--entry` walks every entry. A selected extraction verifies the catalog and selected content, leaving other payloads unchecked.

```powershell
$digest = 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad'
$archive = '6115528cae54b0f8fa24e1545a36e6094eb14880bcfd33d2e1b9fa9e91f870f1'
$job = @('--root', '7e2472599a12162f791415bb8a12096ec87f9f62e7ac186aa44f829f25a1978b', '--scope', '12', '--job', '9', '--generation', '13')
python -I -B tools/recover.py block vectors/plain.ccb --expect $digest
python -I -B tools/recover.py archive vectors/plain.ccs result.bin --expect $digest --root $archive
python -I -B tools/recover.py job vectors/plain.ccp @job
python -I -B tools/recover.py job vectors/plain.ccp view.bin --entry 1 @job
```

For Rust archive reads and for Python block and archive commands, use `--dictionary PATH` once per required external dictionary. Choose the output budget separately for each reader.

* **Python** accepts `--max-output BYTES` in each mode. The default is 1 GiB. The permitted range is zero through 64 GiB inclusive. It caps a block at 16 MiB, framed or transformed data at 32 MiB, a Zstd window at 32 MiB, an external dictionary at 8 MiB and the set at 16 MiB. It supports up to 262,144 records or references and a 16 MiB job index including its footer. Output is sequential. The archive, job and compact-file readers need seekable input. Recovery from a shared original also seeks within that file.
* **Backup views** have a separate 512 MiB Python decode budget. Each newly decoded source or literal block costs its full original length, even for a one-byte slice. The reader reuses the most recent block while its identity and role still match. For example, a view taking one byte from each of 33 distinct 16 MiB blocks exceeds the budget after the first 32. Increasing `--max-output` does not raise this limit. Original recovery instead budgets the length of the complete original.
* **Rust** commands use the [engine defaults](capabilities.md#engine-defaults), including a 64 GiB ceiling for a decoded archive, a 16 MiB block limit and a 64 MiB range limit. Neither Rust command supports `--max-output`. For a lower ceiling use a configured `Engine` with the applicable `Limits` fields or enforce a host quota on private staging and output. Apply the [format limits](capabilities.md#format-worker-defaults) as well for the optional decoders.

## Reproduce the recovery checks

Run these commands from the workspace root or the unpacked core with Python 3.14 and the locked Rust dependencies cached. Run `cargo fetch --locked` before going offline. For standalone core checks use an extraction directory outside any enclosing Cargo workspace.

```powershell
python -I -B tools/vectors.py
python -I -B -W error tools/test_recover.py
python -I -B tools/check_recovery.py
```

The first command reconstructs the checked-in bytes independently. The second tests the standalone reader from a clean directory. The third uses a locked offline Cargo build with cached dependencies to generate synthetic cross-reader cases. It compares the exact bytes of a block, a stream with all three codecs and all transforms, raw and trained dictionaries, a copied local store with a pinned original and view, and three job packs with an original and a view. No serializer or media dependencies are needed.

## Restoring a local store backup directly

When retaining an item, persist `Selection::Original(pin).to_bytes()` or `Selection::View(view_pin).to_bytes()` with the trusted catalog. Protect a SHA-256 of that exact pin file separately. Keep the recovery operator, the original pin, any view pins and the store inside the same authorized environment. An operator who can read these files can access other data in that backup. Do not distribute a whole store to a view-only recipient.

Make a **quiescent copy** of the directory, including its `.library.lock` file and every object. Verify the copy is isolated and exclude concurrent writers. Restore to a new file outside it. Assuming the protected digest is already available in `$pinDigest` and the matching trusted record is in `approved.pin`, the following commands show separate verification and restore steps.

```powershell
ccpack audit backup approved.pin --pin-sha256 $pinDigest
ccpack restore backup approved.pin result.bin --pin-sha256 $pinDigest
python -I -B tools/recover.py backup backup second.bin --pin approved.pin --pin-sha256 $pinDigest
```

The Rust reader requires the existing cooperative lock. Python assumes the copy is static and does not participate in locking. The command checks the selected output and its required dependencies. A successful view restore says nothing about unreferenced original ranges. Use a separate original audit for that purpose. Use the retention review in a live, exclusive host to verify an entire inventory.

Build the optional `ccpack-formats` binary with `cargo build --release --locked -p compression-formats --features recovery --bin ccpack-formats`. Its commands match `ccpack`. It adds the supported JPEG and FLAC site codecs and the facet and PCM transforms under the [format worker defaults](capabilities.md#format-worker-defaults). Run this build only for trusted, producer-verified inputs in an externally constrained process. These third-party decoders have additional resource and distribution considerations. Keep the matching build or reproduce the required limits if they were customized. A different third-party extension requires its own trusted reader or portable export. The application can register its own methods on an engine and run the same commands with `custom_compression::cli::execute`.

## Recover from a shared original

An optional [source index](format.md#cmi1-optional-source-index) layout needs the immutable original and its own supplemental store. Keep the original, all supplemental objects, the exact index and the matching catalog pins as a set. An ordinary backup command without the source options cannot find mapped blocks in the supplement. Preserve the original stores until a complete migration is authorized, audited and independently backed up.

Use the same protections as a local store backup. Supply the trusted SHA-256 of the pin file and the index from the independent catalog. Give the Rust tools the existing supplemental directory including its lock file. These examples use the standard portable methods. For a supported site codec choose the matching `ccpack-formats` build.

```powershell
ccpack audit supplement approved.pin --pin-sha256 $pinDigest --source original.bin --index layout.cmi --index-sha256 $indexDigest
ccpack restore supplement approved.pin result.bin --pin-sha256 $pinDigest --source original.bin --index layout.cmi --index-sha256 $indexDigest
python -I -B tools/recover.py backup supplement second.bin --pin approved.pin --pin-sha256 $pinDigest --source original.bin
```

Both commands check every byte of the shared raw file against the original identity even when recovering a view. Both also verify the selected result. For a complete audit repeat for the original and for each retained view. Independent Python recovery needs no CMI1 file. For a missing original frame only, it constructs a candidate untransformed Store frame from the manifest range and requires the exact stored digest. It never replaces a present but damaged frame, synthesizes a literal or recompresses data. It still needs the ordinary supported codecs, dictionary files and transformed objects. Native site transforms require the matching reader. A successful Python recovery does not certify a lost or damaged Rust index. If an index is lost, restore it from a known-good copy or regenerate a fresh layout from an audited store and protect the new binding before serving it.

## Recover a compact file

Use the original CPN1 or approved CVP1 record and its trusted digest, plus the separate [CCL1 directory digest](format.md#ccl1-compact-file). Run from a trusted host permitted to hold the entire file. No source directory or external dictionary is needed. Both tools check the entire physical file including unrelated view data. They decode and verify the selected result. Repeat for the original and every approved view to check all logical outputs. A missing decoder for a selected result still prevents recovery. For APD1 with a supported underlying codec, the Python reader also works with `--transform apd1`. Other site methods require a matching reader, such as the formats build for supported JPEG, FLAC and facet data.

These values and filenames belong only to the tiny synthetic vectors. The first output is `abcabc`. The second is `bcabc`. Supplying an existing output path fails. For an audit use `ccpack audit` in place of `ccpack restore` and omit the output. Omit the output for a Python audit as well.

```powershell
$directory = '988bf7acd657e06b443aec58b9c6b28fbf365c1db353967394f8beb6f62e42e3'
$original = '8ee56d48776f9c8271c927f55b75052b60e66fa6d6ed9affa5afa8c23ee6766c'
$view = 'dd90610096f9344910a88a1fe904f7216cd180a7d430d549b47c44e468c1864e'
ccpack restore vectors/plain.ccl vectors/plain.cpn exact.bin --pin-sha256 $original --compact-sha256 $directory
python -I -B tools/recover.py backup vectors/plain.ccl page.bin --pin vectors/plain.cvp --pin-sha256 $view --compact-sha256 $directory
```

The command-line profile accepts a directory up to 16 MiB, at most 64 views totaling at most 64 GiB, and a complete compact file up to 80 GiB. The Rust opener also enforces 64 MiB of table construction space. The independent Python reader uses its own bounded object tables, with different memory overhead. For Python set `--max-output` explicitly when recovering originals or views over 1 GiB. The [separate 512 MiB decode budget](#two-implementations) still applies to views. Store these limits and decoder dependencies with the backup. Test before using a custom producer profile that exceeds either tool's limits.
