"""Independent recovery for trusted operators. Run with python -I -B.

No Rust, application, external codec discovery or network access. Supply pins
through a trusted channel. Use a private directory on a filesystem supporting
hard links. Zstandard requires Python 3.14 with compression.zstd.
"""

import argparse
import contextlib
import hashlib
import os
import stat
import struct
import sys
import tempfile
import time
import zlib
from array import array
from bisect import bisect_right
from pathlib import Path

MiB = 1 << 20
BLOCK = 16 * MiB
FRAME = 32 * MiB
STORED = 80 << 30
LOGICAL = 64 << 30
COUNT = 262144
METADATA = 16 * MiB


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(data):
    return hashlib.sha256(data).digest()


def exact(src, count):
    data = src.read(count)
    require(len(data) == count, "truncated input")
    return data


def size_of(src):
    info = os.fstat(src.fileno())
    require(stat.S_ISREG(info.st_mode) and info.st_size <= STORED, "input type or size")
    return info.st_size


class Output:
    def __init__(self, dst, limit):
        self.dst = dst
        self.left = limit
        self.length = 0
        self.check = lambda: None

    def emit(self, data):
        self.check()
        require(len(data) <= self.left, "output budget")
        if self.dst is not None:
            require(self.dst.write(data) == len(data), "short write")
        self.length += len(data)
        self.left -= len(data)


@contextlib.contextmanager
def private_output(path, limit):
    if path is None:
        out = Output(None, limit)
        yield out
        out.check()
        return
    with tempfile.TemporaryDirectory(prefix=".recover-", dir=path.parent) as temp:
        pending = Path(temp) / "staged"
        with pending.open("xb") as stage:
            out = Output(stage, limit)
            yield out
            stage.flush()
            os.fsync(stage.fileno())
        out.check()
        # Atomic no-replace publication on a trusted, same-volume filesystem.
        os.link(pending, path)


def lz4(payload, size):
    """One LZ4 block with an external exact size and no external history."""
    output = bytearray()
    pos = 0

    def length(code):
        nonlocal pos
        if code == 15:
            while True:
                require(pos < len(payload), "truncated LZ4 length")
                extra = payload[pos]
                pos += 1
                code += extra
                require(code <= size, "LZ4 size")
                if extra != 255:
                    break
        return code

    while pos < len(payload):
        token = payload[pos]
        pos += 1
        count = length(token >> 4)
        require(pos + count <= len(payload) and len(output) + count <= size, "LZ4 literals")
        output.extend(payload[pos : pos + count])
        pos += count
        if pos == len(payload):
            require(len(output) == size and count >= min(5, size), "LZ4 tail")
            return output
        require(pos + 2 <= len(payload) and size - len(output) >= 12, "LZ4 match")
        offset = int.from_bytes(payload[pos : pos + 2], "little")
        pos += 2
        count = length(token & 15) + 4
        require(0 < offset <= len(output) and len(output) + count <= size, "LZ4 copy")
        # Overlapping matches repeat their prefix. Limit each expansion step.
        while count:
            part = min(offset, count)
            start = len(output) - offset
            output.extend(output[start : start + part])
            if offset < 65536:
                offset *= 2
            count -= part
    raise ValueError("missing LZ4 tail")


def zstandard(payload, size, dictionary):
    try:
        from compression import zstd
    except ImportError as exc:
        raise ValueError("install Python 3.14 with compression.zstd") from exc
    require(payload[:4] == b"\x28\xb5\x2f\xfd", "Zstd marker")
    options = {zstd.DecompressionParameter.window_log_max: 25}
    try:
        ref = None
        if dictionary is not None and len(dictionary) >= 8:
            ref = zstd.ZstdDict(dictionary, is_raw=not dictionary.startswith(b"\x37\xa4\x30\xec"))
        decoder = zstd.ZstdDecompressor(zstd_dict=ref, options=options)
        body = decoder.decompress(payload, max_length=size + 1)
    except zstd.ZstdError as exc:
        raise ValueError("invalid Zstd frame or dictionary") from exc
    require(decoder.eof and not decoder.unused_data and len(body) == size, "Zstd coverage")
    return body


def lanes(data, size, method):
    width = (2, 4, 8)[(method - 1) % 3]
    require(len(data) == size and size % width == 0, "lane size")
    count = size // width
    buf = bytearray(size)
    for lane in range(width):
        buf[lane::width] = data[lane * count : (lane + 1) * count]
    if method >= 4:
        value, mask = 0, (1 << (8 * width)) - 1
        for i in range(0, size, width):
            value = (value + int.from_bytes(buf[i : i + width], "little")) & mask
            buf[i : i + width] = value.to_bytes(width, "little")
    return buf


def second_differences(data, size, width):
    require(size % width == 0, "integer width")
    buf = bytearray()
    mask = (1 << (8 * width)) - 1
    pos, step, value = 0, 0, 0
    while len(buf) < size:
        count = min(128, (size - len(buf)) // width)
        require(pos < len(data) and data[pos] <= 8 * width, "packed width")
        bits = data[pos]
        pos += 1
        end = pos + (count * bits + 7) // 8
        require(end <= len(data), "packed length")
        group = int.from_bytes(data[pos:end], "little")
        used, pos = 0, end
        for _ in range(count):
            code = group & ((1 << bits) - 1)
            used |= code
            group >>= bits
            step = (step + ((code >> 1) ^ -(code & 1))) & mask
            value = (value + step) & mask
            buf.extend(value.to_bytes(width, "little"))
        require(group == 0 and used.bit_length() == bits, "noncanonical packed data")
    require(pos == len(data), "packed trailer")
    return buf


def digits(data, size):
    buf = bytearray()
    codes = iter(data)
    for code in codes:
        if code < 128:
            buf.append(code)
        elif code <= 227:
            pair = code - 128
            buf.extend((48 + pair // 10, 48 + pair % 10))
        else:
            escaped = next(codes, -1)
            require(code == 255 and escaped >= 128, "digit escape")
            buf.append(escaped)
        require(len(buf) <= size, "digit output")
    return buf


def quantities(data, size, present):
    buf = bytearray()
    pos = 0
    while pos < len(data):
        tag = data[pos]
        pos += 1
        if present:
            require(len(buf) < size, "presence size")
            buf.append(min(tag, 2))
            if tag < 2:
                continue
        require(2 <= tag <= 254 and len(buf) + 8 <= size, "quantity tag")
        if tag == 254:
            require(pos + 8 <= len(data), "binary64 size")
            buf.extend(data[pos : pos + 8])
            pos += 8
            continue
        if tag == 250:
            value = struct.unpack_from("<h", data, pos)[0]
            pos += 2
        elif tag > 250:
            value = struct.unpack_from("<i", data, pos)[0] / (1, 1000, 1000000)[tag - 251]
            pos += 4
        else:
            value = tag - 2
        buf.extend(struct.pack("<d", value))
    return buf


def sections(data, size):
    (count,) = struct.unpack_from("<H", data)
    pos = 2 + count * 10
    require(1 <= count <= 4096 and pos <= len(data), "section count")
    buf = bytearray()
    for i in range(count):
        key, plain, encoded = struct.unpack_from("<HII", data, 2 + 10 * i)
        require(
            key <= 11 and 0 < plain <= size - len(buf) and 0 < encoded <= len(data) - pos,
            "section size or method",
        )
        buf.extend(reverse(key, data[pos : pos + encoded], plain))
        pos += encoded
    require(pos == len(data), "section trailer")
    return buf


def reverse(method, data, size):
    if method == 0:
        result = data
    elif method <= 6:
        result = lanes(data, size, method)
    elif method <= 8:
        result = second_differences(data, size, 4 if method == 7 else 8)
    elif method == 9:
        result = digits(data, size)
    elif method <= 11:
        result = quantities(data, size, method == 11)
    elif method == 12:
        result = sections(data, size)
    else:
        raise ValueError("unsupported transform")
    require(len(result) == size, "transform size")
    return result


def pcm_delta(data, size):
    """Restore interleaved integer PCM from APD1's channel and byte planes."""
    require(size > 0 and len(data) == size + 16 and data[:4] == b"APD1", "PCM extent")
    channels, bits = data[4:6]
    require(1 <= channels <= 8 and bits in (8, 16, 24, 32), "PCM format")
    orders = data[8 : 8 + channels]
    require(
        data[6:8] == bytes(2) and not any(data[8 + channels : 16]) and max(orders) <= 2,
        "PCM orders",
    )
    width = bits // 8
    stride = channels * width
    frames, remainder = divmod(size, stride)
    require(remainder == 0, "PCM frame alignment")
    mask = (1 << bits) - 1
    result = bytearray(size)
    for channel, order in enumerate(orders):
        prior = last = 0
        start = 16 + channel * frames * width
        for index in range(frames):
            value = 0
            for lane in range(width):
                value |= data[start + lane * frames + index] << (lane * 8)
            residual = (value >> 1) ^ -(value & 1)
            prediction = 0 if order == 0 else last if order == 1 else 2 * last - prior
            prior, last = last, (prediction + residual) & mask
            offset = index * stride + channel * width
            if bits == 8:
                result[offset] = last ^ 128
            else:
                result[offset : offset + width] = last.to_bytes(width, "little")
    return result


def decode(frame, limit, lookup, portable=False, *, apd1=False):
    require(60 <= len(frame) <= FRAME, "block size")
    data = memoryview(frame)
    header = struct.unpack_from("<4sHHIIII32s", data)
    magic, codec, transform, flags, size, intermediate, stored, expected = header
    require(magic == b"CCB1" and flags in (0, 1), "block header")
    require(not portable or (transform == 0 and flags == 0), "non-portable block")
    require(size <= min(BLOCK, limit) and intermediate <= FRAME, "decoded size")
    start = 56 + flags * 32
    require(start + stored + 4 == len(frame), "encoded size")
    require(zlib.crc32(data[:-4]) == int.from_bytes(data[-4:], "little"), "block CRC")
    require(max(size, intermediate) <= max(1, stored) * MiB, "expansion limit")
    pcm = apd1 and transform == 0x8202
    if pcm:
        require(size > 0 and intermediate == size + 16, "PCM size")
    else:
        require(transform <= 12 and (transform != 0 or size == intermediate), "transform header")
    dictionary = None
    if flags:
        dictionary = lookup(bytes(data[56:88]))
        require(codec == 1 and dictionary is not None, "missing or invalid dictionary")
    result = data[start:-4]
    if codec == 1:
        result = zstandard(result, intermediate, dictionary)
    elif codec == 2:
        result = lz4(result, intermediate)
    else:
        require(codec == 0, "unsupported codec")
    require(len(result) == intermediate, "intermediate size")
    result = pcm_delta(result, size) if pcm else reverse(transform, result, size)
    require(sha(result) == expected, "block digest")
    return result


def record(table, number):
    stored, plain, expected = struct.unpack_from("<II32s", table, number * 40)
    require(60 <= stored <= FRAME and 1 <= plain <= BLOCK, "block lengths")
    return stored, plain, expected


def checked_record(src, lengths, limit, dictionaries, portable=False, *, apd1=False):
    stored, plain, expected = lengths
    require(plain <= limit, "output budget")
    frame = exact(src, stored)
    require(sha(frame) == expected, "stored block mismatch")
    body = decode(frame, plain, dictionaries.get, portable, apd1=apd1)
    require(len(body) == plain, "record coverage")
    return body


def check_root(magic, index, footer, end, trusted):
    require(footer[-4:] == end and footer[-36:-4] == trusted, "index pin")
    actual = hashlib.sha256(magic)
    actual.update(index)
    actual.update(footer[:-36])
    actual.update(end)
    require(actual.digest() == trusted, "index digest")


def archive(args, src, size, out, dictionaries):
    require(size >= 88 and exact(src, 4) == b"CCS1", "archive header")
    src.seek(size - 80)
    footer = exact(src, 80)
    count, length, expected = struct.unpack_from("<IQ32s", footer)
    require(count <= COUNT and length <= out.left, "archive size")
    require(expected == args.expect, "untrusted archive identity")
    end = size - 84 - count * 40
    require(end >= 4, "archive extent")
    src.seek(end)
    require(exact(src, 4) == bytes(4), "missing terminator")
    table = exact(src, count * 40)
    check_root(b"CCS1", table, footer, b"CEND", args.root)
    src.seek(4)
    digest = hashlib.sha256()
    for number in range(count):
        item = record(table, number)
        require(src.tell() + 4 + item[0] <= end, "archive overlap")
        require(int.from_bytes(exact(src, 4), "little") == item[0], "length prefix")
        body = checked_record(
            src, item, length - out.length, dictionaries, apd1=args.transform == "apd1"
        )
        digest.update(body)
        out.emit(body)
    require(src.tell() == end and length == out.length, "archive coverage")
    require(digest.digest() == expected, "archive original")


def job_entries(index, scope, counts):
    blocks, entries, references, total = counts
    pos, previous, used, seen, logical = blocks * 40, None, 0, 0, 0
    entries_at = array("I")
    for _ in range(entries):
        require(pos + 192 <= len(index), "job header")
        region, item, version, kind = struct.unpack_from("<16s16sQI", index, pos)
        require(region == scope and kind in (0, 1), "job entry scope or kind")
        recipe = index[pos + 44 : pos + 76]
        key = int.from_bytes(item, "little"), version, kind, recipe
        require(previous is None or previous < key, "job entry order")
        previous = key
        if kind:
            require(1 <= index[pos + 78] <= 6 and index[pos + 79] == 0, "view flags")
        else:
            require(index[pos + 44 : pos + 148] == bytes(104), "original padding")
        entries_at.append(pos + 148)
        length, _, count = struct.unpack_from("<Q32sI", index, pos + 148)
        pos += 192
        require(seen + count <= references and pos + 4 * count <= len(index), "references")
        numbers = memoryview(index)[pos : pos + 4 * count]
        covered = 0
        for (number,) in struct.iter_unpack("<I", numbers):
            require(number < blocks and number <= used, "block ordinal")
            used += int(number == used)
            covered += record(index, number)[1]
        require(covered == length, "entry length")
        seen += count
        logical += covered
        pos += 4 * count
    require(
        pos == len(index) and (used, seen, logical) == (blocks, references, total), "job coverage"
    )
    return entries_at


def job(args, src, size, out):
    require(size >= 116 and exact(src, 4) == b"CCP1", "job header")
    src.seek(size - 112)
    footer = exact(src, 112)
    scope, job_id, issued, expires, generation = struct.unpack_from("<16s16sQQQ", footer)
    counts = struct.unpack_from("<IIIQ", footer, 56)
    blocks, entries, references, total = counts
    require(blocks <= references <= COUNT and 1 <= entries <= COUNT, "job counts")
    require(total <= LOGICAL and (args.entry is not None or total <= out.left), "job size")
    require(args.entry is None or 0 <= args.entry < entries, "job entry")
    metadata = 112 + 40 * blocks + 192 * entries + 4 * references
    require(metadata <= METADATA and metadata + 4 <= size, "job metadata")
    src.seek(size - metadata)
    index = exact(src, metadata - 112)
    check_root(b"CCP1", index, footer, b"PEND", args.root)
    require(
        (scope, job_id, generation) == (args.scope, args.job, args.generation),
        "wrong scope, job or generation",
    )

    def check():
        require(issued <= time.time_ns() // 1_000_000_000 < expires, "stale job")

    out.check = check
    check()
    offsets, seen, pos = array("Q"), set(), 4
    for number in range(blocks):
        stored, _, digest = record(index, number)
        require(digest not in seen, "duplicate block")
        seen.add(digest)
        offsets.append(pos)
        pos += stored
    require(pos == size - metadata, "job data size")
    for i, header in enumerate(job_entries(index, scope, counts)):
        if args.entry is not None and args.entry != i:
            continue
        length, expected, count = struct.unpack_from("<Q32sI", index, header)
        require(length <= out.left, "entry output")
        numbers = memoryview(index)[header + 44 : header + 44 + 4 * count]
        digest = hashlib.sha256()
        for (number,) in struct.iter_unpack("<I", numbers):
            check()
            src.seek(offsets[number])
            body = checked_record(src, record(index, number), out.left, {}, portable=True)
            digest.update(body)
            out.emit(body)
        require(digest.digest() == expected, "job output")


def pinned(path, limit, expected):
    require(stat.S_ISREG(path.lstat().st_mode), "object type")
    with path.open("rb") as src:
        length = size_of(src)
        require(length <= limit, "object size")
        body = exact(src, length)
        require(not src.read(1), "object changed")
    require(sha(body) == expected, "object identity")
    return body


def checked_source(src, length, expected):
    """Audit the entire original, including unused and repeated spans."""
    require(size_of(src) == length, "source length")
    h = hashlib.sha256()
    left = length
    while left:
        part = exact(src, min(left, MiB))
        h.update(part)
        left -= len(part)
    require(not src.read(1) and h.digest() == expected, "source identity")


def source_frame(src, offset, lengths):
    # The manifest supplies the only candidate offset. A matching encoded
    # frame identity proves that this actually was a plain Store record.
    stored, n, expected = lengths
    require(stored == n + 60, "missing non-verbatim object")
    require(src.seek(offset) == offset, "source position")
    body = exact(src, n)
    frame = bytearray(struct.pack("<4sHHIIII32s", b"CCB1", 0, 0, 0, n, n, n, sha(body)))
    frame.extend(body)
    frame.extend(struct.pack("<I", zlib.crc32(frame)))
    require(sha(frame) == expected, "source block identity")
    return frame


class CompactFile:
    """Checked CCL1 directory. Derive positions from the existing CMR1 and CVR1 records."""

    def __init__(self, src, expected, pin):
        self.src = src
        self.size = size_of(src)
        require(src.seek(0) == 0, "compact header position")
        head = exact(src, 16)
        marker, length, size, count = struct.unpack("<4sIII", head)
        require(marker == b"CCL1" and 16 <= length <= min(self.size, METADATA), "compact size")
        require(count <= 64 and 92 <= size <= length - 16, "compact directory")
        data = head + exact(src, length - 16)
        require(sha(data) == expected, "directory identity")
        pos = 16 + size
        self.manifest = data[16:pos]
        require(sha(self.manifest) == pin[84:116], "manifest identity")
        self.recipes = {}
        output = 0
        for _ in range(count):
            (n,) = struct.unpack_from("<I", data, pos)
            pos += 4
            require(232 <= n <= length - pos, "compact recipe length")
            body = data[pos : pos + n]
            pos += n
            key = sha(body)
            require(body[4:116] == pin[4:116] and key not in self.recipes, "compact recipe pin")
            output += struct.unpack_from("<Q", body, 188)[0]
            require(output <= LOGICAL, "compact view output")
            self.recipes[key] = body
        require(pos == length, "directory trailer")
        self.objects = {}
        self.position = length

    def add(self, kind, record):
        size, plain, key = record
        prior = self.objects.get((kind, key))
        if prior is not None:
            require(prior[1:] == (size, plain), "inconsistent repeated object")
            return
        require(self.position + size <= self.size, "compact file coverage")
        self.objects[kind, key] = (self.position, size, plain)
        self.position += size
        h = hashlib.sha256()
        left = size
        while left:
            n = min(MiB, left)
            h.update(exact(self.src, n))
            left -= n
        require(h.digest() == key, "compact object identity")

    def audit(self, backup):
        # Insertion order is the original declaration order. Physical checks
        # include unrelated views even when recovering only the original.
        for key, size in backup.dictionary_lengths.items():
            self.add("d", (size, 0, key))
        for i in range(len(backup.starts)):
            self.add("b", record(backup.table, i))
        for key, recipe in self.recipes.items():
            _, pieces = backup.read_recipe(b"CVP1" + recipe[4:228] + key)
            for pos in pieces:
                if recipe[pos] == 2:
                    self.add("b", record(memoryview(recipe)[pos + 1 :], 0))
        require(self.position == self.size and not self.src.read(1), "compact file trailer")

    def fetch(self, kind, key, limit):
        if kind == "v":
            body = self.recipes.get(key)
            require(body is not None and len(body) <= limit, "missing compact view")
            return body
        item = self.objects.get((kind, key))
        require(item is not None and item[1] <= limit, "compact lookup")
        start, size, _ = item
        require(self.src.seek(start) == start, "compact object position")
        data = exact(self.src, size)
        require(sha(data) == key, "compact object changed")
        return data


class Backup:
    """One immutable layout, under exclusive operator control."""

    def __init__(self, root, binding, raw=None, *, compact=None, apd1=False):
        self.apd1 = apd1
        self.compact = compact
        scope, item, version, self.length = struct.unpack_from("<16s16sQQ", binding, 4)
        scope = int.from_bytes(scope, "little")
        item = int.from_bytes(item, "little")
        self.root, self.prefix = root, f"{scope:032x}."
        name = self.prefix + f"r.{item:032x}.{version:016x}"
        if binding[:4] == b"CVP1":
            self.recipe, self.pieces = self.read_recipe(binding)
        body = compact.manifest if compact else pinned(root / name, METADATA, binding[84:116])
        require(body[:4] == b"CMR1" and body[4:84] == binding[4:84], "revision binding")
        count, deps = struct.unpack_from("<II", body, 84)
        require(deps <= count <= COUNT and self.length <= LOGICAL, "manifest counts")
        require(len(body) == 92 + 36 * deps + 40 * count, "manifest size")
        self.dictionary_lengths, self.dictionaries = {}, {}
        previous, total = b"", 0
        for offset in range(92, 92 + 36 * deps, 36):
            key, size = struct.unpack_from("<32sI", body, offset)
            total += size
            require(previous < key and 0 < size <= 8 * MiB and total <= 16 * MiB, "dictionary list")
            self.dictionary_lengths[key], previous = size, key
        self.table = memoryview(body)[92 + 36 * deps :]
        self.starts = array("Q")
        logical, stored = 0, len(body) + total
        for i in range(count):
            size, plain, _ = record(self.table, i)
            self.starts.append(logical)
            logical += plain
            stored += size
        require(logical == self.length and stored <= STORED, "manifest coverage")
        self.work = self.length if binding[:4] == b"CPN1" else 512 * MiB
        self.last, self.cached = None, None
        self.raw = raw
        if raw is not None:
            checked_source(raw, self.length, binding[52:84])
        if compact is not None:
            compact.audit(self)

    def fetch(self, kind, key, limit):
        if self.compact is not None:
            return self.compact.fetch(kind, key, limit)
        return pinned(self.path(kind, key), limit, key)

    def path(self, kind, key):
        return self.root / (self.prefix + kind + "." + key.hex())

    def dictionary(self, key):
        size = self.dictionary_lengths.get(key)
        require(size is not None, "unlisted dictionary")
        if key not in self.dictionaries:
            value = self.fetch("d", key, size)
            require(len(value) == size, "dictionary size")
            self.dictionaries[key] = value
        return self.dictionaries[key]

    def frame(self, lengths, offset=None):
        stored, _, expected = lengths
        try:
            frame = self.fetch("b", expected, stored)
        except FileNotFoundError:
            if self.raw is None or offset is None:
                raise
            frame = source_frame(self.raw, offset, lengths)
        require(len(frame) == stored, "stored length")
        return frame

    def load(self, lengths, literal=False, offset=None):
        if (lengths, literal) != self.last:
            plain = lengths[1]
            require(plain <= self.work, "read work")
            frame = self.frame(lengths, None if literal else offset)
            require(not literal or frame[8] == 0, "dictionary-backed literal")
            body = decode(frame, plain, self.dictionary, apd1=self.apd1)
            require(len(body) == plain, "part length")
            self.last, self.cached = (lengths, literal), body
            self.work -= plain
        return memoryview(self.cached)

    def source(self, start, count):
        require(start + count <= self.length, "source range")
        i = bisect_right(self.starts, start) - 1
        while count:
            data = self.load(record(self.table, i), offset=self.starts[i])
            offset = start - self.starts[i]
            n = min(len(data) - offset, count)
            require(n > 0, "source coverage")
            yield data[offset : offset + n]
            start, count, i = start + n, count - n, i + 1

    def read_recipe(self, binding):
        key = binding[-32:]
        recipe = self.fetch("v", key, METADATA)
        require(recipe[:4] == b"CVR1" and recipe[4:228] == binding[4:228], "view binding")
        require(1 <= binding[118] <= 6 and binding[119] == 0, "view flags")
        (count,) = struct.unpack_from("<I", recipe, 228)
        require(count <= COUNT and 232 + count * 17 <= len(recipe), "piece count")
        offsets = array("I")
        pos, stored, covered = 232, len(recipe), 0
        for _ in range(count):
            require(pos < len(recipe), "missing piece")
            offsets.append(pos)
            kind = recipe[pos]
            pos += 1
            if kind == 1:
                start, length = struct.unpack_from("<QQ", recipe, pos)
                require(length > 0 and start + length <= self.length, "invalid source range")
                covered += length
                pos += 16
            elif kind == 2:
                item = record(memoryview(recipe)[pos:], 0)
                stored += item[0]
                require(stored <= STORED, "view size")
                covered += item[1]
                pos += 40
            else:
                raise ValueError("piece kind")
        require(
            pos == len(recipe) and covered == struct.unpack_from("<Q", binding, 188)[0],
            "recipe coverage",
        )
        return recipe, offsets

    def view(self):
        for pos in self.pieces:
            if self.recipe[pos] == 1:
                start, count = struct.unpack_from("<QQ", self.recipe, pos + 1)
                yield from self.source(start, count)
            else:
                yield self.load(record(memoryview(self.recipe)[pos + 1 :], 0), literal=True)


def backup(args, out, raw=None):
    binding = pinned(args.pin, 260, args.pin_sha256)
    original = len(binding) == 116 and binding[:4] == b"CPN1"
    require(original or (len(binding) == 260 and binding[:4] == b"CVP1"), "pin format")
    length, expected = struct.unpack_from("<Q32s", binding, 44 if original else 188)
    require(length <= out.left, "backup output")
    compact = None
    if args.compact_sha256 is not None:
        compact = CompactFile(raw, args.compact_sha256, binding)
        raw = None
    data = Backup(args.input, binding, raw, compact=compact, apd1=args.transform == "apd1")
    pieces = data.source(0, length) if original else data.view()
    digest = hashlib.sha256()
    for part in pieces:
        require(len(part) + out.length <= length, "output coverage")
        digest.update(part)
        out.emit(part)
    require(out.length == length and digest.digest() == expected, "backup identity")
    return "original" if original else "view"


def identifier(value):
    if not 1 <= len(value) <= 32 or any(c not in "0123456789abcdefABCDEF" for c in value):
        raise argparse.ArgumentTypeError("expected 1 to 32 hexadecimal digits")
    return int(value, 16).to_bytes(16, "little")


def recover(args, src, out):
    size = size_of(src)
    if args.mode == "job":
        return job(args, src, size, out)
    dictionaries = {}
    available = 16 * MiB
    for filename in args.dictionary:
        with filename.open("rb") as handle:
            n = size_of(handle)
            require(0 < n <= min(8 * MiB, available), "dictionary budget")
            data = exact(handle, n)
            require(not handle.read(1), "dictionary changed")
            dictionaries[sha(data)] = data
            available -= n
    if args.mode == "archive":
        return archive(args, src, size, out, dictionaries)
    require(size <= FRAME, "block size")
    result = decode(exact(src, size), out.left, dictionaries.get, apd1=args.transform == "apd1")
    require(not src.read(1) and sha(result) == args.expect, "original mismatch")
    out.emit(result)


def pin(value):
    try:
        result = bytes.fromhex(value)
    except ValueError:
        result = b""
    if len(value) != 64 or len(result) != 32:
        raise argparse.ArgumentTypeError("expected a 64-digit SHA-256 value")
    return result


class Once(argparse.Action):
    def __call__(self, parser, namespace, values, option_string=None):
        if getattr(namespace, self.dest) is not None:
            parser.error("duplicate option " + option_string)
        setattr(namespace, self.dest, values)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("mode", choices=("block", "archive", "job", "backup"))
    parser.add_argument("--pin", type=Path, action=Once)
    parser.add_argument(
        "--source", type=Path, action=Once, help="exact shared original for a supplemental backup"
    )
    parser.add_argument(
        "--compact-sha256", type=pin, action=Once, help="trusted CCL1 directory digest"
    )
    parser.add_argument("--pin-sha256", type=pin, action=Once)
    parser.add_argument("input", type=Path)
    parser.add_argument("output", type=Path, nargs="?", help="omit for verification only")
    parser.add_argument("--expect", type=pin, action=Once)
    parser.add_argument(
        "--transform",
        choices=("apd1",),
        action=Once,
        help="allow the specified site transform for blocks, archives and backups",
    )
    parser.add_argument("--dictionary", type=Path, action="append", default=[])
    parser.add_argument("--entry", type=int, action=Once)
    parser.add_argument("--scope", type=identifier, action=Once)
    parser.add_argument("--job", type=identifier, action=Once)
    parser.add_argument("--generation", type=int, action=Once)
    parser.add_argument("--root", type=pin, action=Once)
    parser.add_argument("--max-output", type=int, action=Once, help="byte limit, default 1 GiB")
    args = parser.parse_args()
    if args.transform is not None and args.mode == "job":
        parser.error("job packs cannot use site transforms")
    if args.compact_sha256 is not None and (args.mode != "backup" or args.source is not None):
        parser.error("--compact-sha256 requires backup without --source")
    if args.source is not None and args.mode != "backup":
        parser.error("--source requires backup mode")
    for option in (args.pin, args.pin_sha256):
        if (args.mode == "backup") != (option is not None):
            parser.error("--pin and --pin-sha256 are required for backup mode only")
    if (args.mode in ("archive", "job")) != (args.root is not None):
        parser.error("--root is required for an archive or job only")
    if (args.mode in ("block", "archive")) != (args.expect is not None):
        parser.error("--expect is required for a block or archive only")
    for option in (args.scope, args.job, args.generation):
        if (args.mode == "job") != (option is not None):
            parser.error("--scope, --job and --generation are required for a job only")
    if args.mode == "job" and args.output is not None and args.entry is None:
        parser.error("select one job entry with --entry before writing a file")
    if args.mode in ("job", "backup") and args.dictionary:
        parser.error("only blocks or streams accept external dictionaries")
    if args.mode != "job" and args.entry is not None:
        parser.error("--entry requires job mode")
    limit = (1 << 30) if args.max_output is None else args.max_output
    require(0 <= limit <= LOGICAL, "output budget range")
    if args.mode == "backup":
        path = args.source
        if args.compact_sha256 is not None:
            path = args.input
        else:
            require(args.input.is_dir(), "backup directory")
        if args.output:
            require(
                not args.output.resolve().is_relative_to(args.input.resolve()),
                "output must be outside backup",
            )
        if path is not None:
            require(stat.S_ISREG(path.lstat().st_mode), "source file type")
        source = path.open("rb") if path is not None else contextlib.nullcontext()
        with source as raw, private_output(args.output, limit) as out:
            kind = backup(args, out, raw)
    else:
        kind = args.mode
        with args.input.open("rb") as src, private_output(args.output, limit) as out:
            recover(args, src, out)
    print("Verified", kind, out.length, "bytes")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, OverflowError, struct.error, EOFError, MemoryError) as exc:
        print("Recovery failed", exc, file=sys.stderr)
        sys.exit(1)
