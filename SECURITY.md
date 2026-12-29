# Security policy and operating boundaries

## Reporting a problem

Only the current development branch is maintained. There is no supported production release or guaranteed response time. Keep an independent original and a tested restore path.

[Report a vulnerability privately on GitHub](https://github.com/Echo-Scorpion/custom-compression/security/advisories/new). If the form is unavailable, use an established confidential channel to the maintainer. If you have no channel, open an issue titled *Request for a private security contact* with no technical details. Keep suspected security defects, reproductions and sensitive information out of public issues, discussions and pull requests.

In private, include the commit, platform, features, limits, observed impact and the smallest synthetic example that demonstrates the problem. Exclude secrets, live access material and personal or customer data. Coordinate disclosure with the maintainer. This software has no independent production certification.

## What the host must establish

| Situation | What the reader can check | Required host decision |
| --- | --- | --- |
| Bytes replaced together with their embedded checks | Structure, length, consistency and a supplied expected identity | Bind the approved identity or index root to the revision in a separately trusted record. Use verified APIs for acceptance. |
| Correct prior revision replayed | Exact identity and, for an offline job, the expected scope, job, generation and time inputs | Select the current approved revision using independent state. Protect that state from rollback and use a trusted clock. |
| Only a page, clip or range is allowed | Requested offsets and the parts needed to produce the requested result | Recheck the exact operation on each read and before release. Never grant a reader of one result unrestricted access to backing files or neighboring bytes. |
| Compression or deduplication across recipients | Only the content relationships and limits the host supplies | Separate stores, registries, dictionaries, indexes, codec reuse pools, sessions and transfer histories by authorized sharing scope. |
| Incomplete, unavailable or untrusted dependency | Missing identity, unknown method, malformed or damaged data | Fail closed. Use a separately authorized and verified fallback or restore a known-good copy. Never infer permission from a cache hit. |
| A valid file contains dangerous active content | Exact reconstruction within the supported profile | Enforce file policy and open it only in an appropriate isolated viewer. No sanitizer, redaction or safe execution guarantee is implied. |

`decode` and checks derived solely from the payload establish internal consistency. For a complete original supply an independently obtained identity to `decode_verified` or an equivalent verified path. A range check covers the trusted index and material used for that range. It cannot attest to untouched payloads. Verify all objects when accepting a backup.

These files, catalogs, indexes, dictionaries, temporary outputs and job packs can contain plaintext and identifying metadata. Supply storage protection, authenticated transport, access control, auditing and key management outside the library. An offline recipient can keep bytes already delivered. Expiry and later revocation cannot erase them. Treat logs, hashes and timing data as potentially sensitive. Do not mix attacker-controlled material with secrets in an observable compression context. The length side channel is described in [RFC 7932](https://www.rfc-editor.org/rfc/rfc7932.html).

## Keep work bounded

* Before parsing, cap the input and choose application limits for the smallest acceptable job. Apply an aggregate ceiling to retries, nested packages, repeated range reads and concurrent requests. Rate-limit repeated failures. The [capability guide](docs/capabilities.md) lists the engine defaults.
* Budget for native workspaces, application buffers, mappings, training, held dictionaries, stacks and allocator overhead in addition to library-owned buffers. Even a valid frame can need substantial memory. See [RFC 8878 section 8](https://www.rfc-editor.org/rfc/rfc8878.html#section-8).
* Cancellation and deadlines are cooperative. They cannot preempt a running third-party codec, system call or sort. Restrict wall time, memory, file descriptors, disk, network and worker privileges separately. Never run a plugin named by untrusted data. Site implementations are trusted in-process code.
* Treat archive member names as data. Choose destination paths independently. Never extract an arbitrary package tree into a live location. Bound member counts, total size, pixels, frames, duration and recursion before provisioning dependent work. Use isolated, patched workers for file conversion. The format helpers provide no OS sandbox.

## Release and recovery

Use a private, locally controlled staging directory and a new output. Treat scratch buffers and partial writes as unusable on **any** error, including final verification, authorization, flush or cancellation. An earlier successful chunk does not commit a stream. Commit only after full verification of the requested result and a final rights check. The host must handle concurrent publications, crash consistency, backups, retirement and erasure across replicas. An immutable store depends on its storage and access guarantees.

A plan or successful benchmark only describes measured alternatives. An untrusted timing, identity, quality or availability claim cannot establish eligibility. Test under realistic contention and stop optional preparation when a hard budget is exhausted. Recheck fallback eligibility independently. See [the operator checklist](docs/recovery.md) for a restore drill and [the dependency notice](THIRD_PARTY.md) for build boundaries.
