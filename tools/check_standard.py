"""Check complete standard bodies against Python 3.14 in both directions."""

import argparse
import gzip
import hashlib
import random
import subprocess
import tempfile
import zlib
from pathlib import Path

from compression import zstd


def cases():
    yield b""
    yield b"01.000"
    yield ("A-123456-Ø,part replacement section,-0.0000,0.320500\r\n" * 3001).encode()
    yield random.Random(831).randbytes(120003)
    yield b"Z" * ((8 << 20) + 5798)


def reference(method, data):
    if method == "gzip":
        return gzip.compress(data, compresslevel=6)
    if method == "zstd":
        return zstd.compress(
            data,
            options={
                zstd.CompressionParameter.checksum_flag: 1,
                zstd.CompressionParameter.content_size_flag: 0,
                zstd.CompressionParameter.window_log: 23,
            },
        )
    return data


def verify(method, packed, plain):
    if method == "zstd":
        if not packed.startswith(bytes.fromhex("28b52ffd")):
            raise ValueError("expected an ordinary frame")
        options = {zstd.DecompressionParameter.window_log_max: 23}
        reader = zstd.ZstdDecompressor(options=options)
        decoded = reader.decompress(packed, len(plain) + 1)
        if not reader.eof or reader.unused_data:
            raise ValueError("expected one complete frame")
    elif method == "gzip":
        reader = zlib.decompressobj(16 + zlib.MAX_WBITS)
        decoded = reader.decompress(packed, len(plain) + 1)
        if not reader.eof or reader.unused_data or reader.unconsumed_tail:
            raise ValueError("expected one complete gzip member")
    else:
        decoded = packed
    if decoded != plain:
        raise ValueError("different original")


def check(exe, folder):
    def run(*args, accept=True):
        p = subprocess.run([exe, *args], capture_output=True, text=True, check=False, timeout=60)
        if (p.returncode == 0) != accept:
            raise ValueError(f"{args[0]} unexpected result {p.returncode} {p.stderr[:120]}")
        return p.stdout.splitlines()

    totals = 0
    negatives = 0
    for i, plain in enumerate(cases()):
        raw = folder / f"source-{i}"
        raw.write_bytes(plain)
        sha = hashlib.sha256(plain).hexdigest()
        for method, level in [("identity", "0"), ("gzip", "6"), ("zstd", "1")]:
            name = f"{i}-{method}"
            body = folder / f"rust-{name}"
            ext = folder / f"python-{name}"
            restored = folder / f"result-{name}"
            receipt = run("body-encode", raw, body, "--coding", method, "--level", level)
            if (
                f"original-sha256 {sha}" not in receipt
                or f"original-length {len(plain)}" not in receipt
            ):
                raise ValueError("unexpected sender identity")
            encoded = body.read_bytes()
            verify(method, encoded, plain)
            data = reference(method, plain)
            ext.write_bytes(data)
            flags = ["--coding", method, "--length", str(len(plain)), "--expect", sha]
            run("body-decode", ext, restored, *flags)
            if restored.read_bytes() != plain:
                raise ValueError("Rust produced different bytes")
            invalid = []
            if i == 2:
                invalid.extend([data + data, data[:-1], data + b"unexpected"])
                if method in ("gzip", "zstd"):
                    invalid.extend([reference(method, b"") + data, data + b"\0"])
            if i == 0 and method == "zstd":
                invalid.append(bytes.fromhex("502a4d1800000000"))
            if i == 0 and method == "gzip":
                invalid.append(b"")
            if invalid:
                failed = folder / f"failed-{name}"
                for variant in invalid:
                    ext.write_bytes(variant)
                    run("body-decode", ext, failed, *flags, accept=False)
                    if failed.exists():
                        raise ValueError("a rejected operation left an output")
                    negatives += 1
            totals += len(plain) * 2
            print(name, len(plain), len(encoded), len(data), flush=True)
    print(
        totals, "verified original bytes in both directions,", negatives, "invalid inputs rejected"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ccpack", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="standard-") as directory:
        check(args.ccpack.resolve(strict=True), Path(directory))
