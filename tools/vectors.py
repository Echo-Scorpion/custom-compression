"""Build the public framing examples with the standard library alone."""

import argparse
import hashlib
import struct
import zlib
from pathlib import Path


def sha(value):
    return hashlib.sha256(value).digest()


def u32(value):
    return struct.pack("<I", value)


def u64(value):
    return struct.pack("<Q", value)


def u128(value):
    return value.to_bytes(16, "little")


def identity(body):
    return u64(len(body)) + sha(body)


def update_example(mode, target, data):
    context = b"CCV1" + bytes([7]) * 32
    prior = sha(context + u64(10) + identity(b"A" * 300))
    after = sha(context + u64(11) + identity(target))
    transition = sha(b"CCU1" + prior + after)
    if mode & 1:
        # A complete, literal-only LZ4 block, composed independently of Rust.
        payload = bytes([len(data) << 4]) + data
        body = (
            b"CCB1" + u32(2) + u32(0) + 2 * u32(len(data)) + u32(len(payload)) + sha(data) + payload
        )
        data = body + u32(zlib.crc32(body))
    packet = b"CCU1" + u32(mode) + transition + data
    return packet + u32(zlib.crc32(packet))


def examples():
    for bit, suffix in [(0, ""), (1, "-lz4")]:
        changed = b"A" * 257 + b"B" + b"A" * 42
        edits = b"\x81\x02\x01\x01B"
        yield f"update{suffix}.ccu", update_example(bit, changed, edits)
        yield f"replace{suffix}.ccu", update_example(2 | bit, b"replaced", b"replaced")

    # Example-only site codec 0x9001. Pairs are (positive count, value).
    # A run of 256 zero bytes splits into a full pair and a one-byte tail.
    mask = bytes(256) + bytes([1, 1, 7])
    runs = bytes([255, 0, 1, 0, 2, 1, 1, 7])
    site = b"CCB1" + u32(0x9001) + u32(0) + u32(len(mask)) * 2 + u32(len(runs)) + sha(mask) + runs
    yield "site-runs.ccb", site + u32(zlib.crc32(site))

    plain = b"abc"
    body = b"CCB1" + bytes(8) + u32(3) * 3 + sha(plain) + plain
    block = body + u32(zlib.crc32(body))
    yield "plain.ccb", block
    record = u32(len(block)) + u32(3) + sha(block)
    tail = record + u32(1) + identity(plain)
    root = sha(b"CCS1" + tail + b"CEND")
    yield "plain.ccs", b"CCS1" + u32(len(block)) + block + u32(0) + tail + root + b"CEND"

    scope = u128(18)
    revision = scope + u128(370) + u64(4)
    pin = revision + identity(plain * 2)
    manifest = b"CMR1" + pin + u32(2) + u32(0) + record * 2
    spec = struct.pack("<HBBI", 11, 6, 0, 0) + sha(b"first") + sha(b"demo")
    recipe = (
        b"CVR1" + pin + sha(manifest) + spec + identity(plain) + u32(1) + b"\x01" + u64(0) + u64(3)
    )
    # The compact file uses one physical block for two occurrences of the
    # original and a literal in the view. The selected output is "bcabc".
    source = pin + sha(manifest)
    approved = source + spec + identity(b"bcabc")
    mixed = b"CVR1" + approved + u32(2) + b"\x01" + u64(1) + u64(2) + b"\x02" + record
    body = manifest + u32(len(mixed)) + mixed
    directory = b"CCL1" + u32(16 + len(body)) + u32(len(manifest)) + u32(1) + body
    yield "plain.cpn", b"CPN1" + source
    yield "plain.cvp", b"CVP1" + approved + sha(mixed)
    yield "plain.ccl", directory + block

    original = revision + bytes(108) + identity(plain * 2) + u32(2) + u32(0) * 2
    view = revision + u32(1) + sha(recipe) + spec + identity(plain) + u32(1) + u32(0)
    footer = (
        scope
        + u128(9)
        + u64(1577836800)
        + u64(4102444800)
        + u64(13)
        + u32(1)
        + u32(2)
        + u32(3)
        + u64(9)
    )
    tail = record + original + view + footer
    root = sha(b"CCP1" + tail + b"PEND")
    yield "plain.ccp", b"CCP1" + block + tail + root + b"PEND"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write-to", type=Path, help="write a new directory instead of comparing")
    args = parser.parse_args()
    if args.write_to:
        args.write_to.mkdir()
    for name, data in examples():
        if args.write_to:
            with (args.write_to / name).open("xb") as dst:
                dst.write(data)
        elif data != (Path(__file__).resolve().parents[1] / "vectors" / name).read_bytes():
            raise ValueError(f"{name} differs")
        print(name, len(data), sha(data).hex())
        if name.endswith(".ccl"):
            print("directory", sha(data[: int.from_bytes(data[4:8], "little")]).hex())
        if name.endswith((".ccs", ".ccp")):
            print("root", data[-36:-4].hex())


if __name__ == "__main__":
    main()
