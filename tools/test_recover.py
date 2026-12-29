"""Exercise the recovery command from a directory with no Rust project."""

import hashlib
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
VECTORS = TOOLS.parent / "vectors"
EXPECTED = hashlib.sha256(b"abc").hexdigest()
ARCHIVE = "6115528cae54b0f8fa24e1545a36e6094eb14880bcfd33d2e1b9fa9e91f870f1"
PACK = "7e2472599a12162f791415bb8a12096ec87f9f62e7ac186aa44f829f25a1978b"


def frame(plain, payload, method, transform=0, intermediate=None, dictionary=None):
    if intermediate is None:
        intermediate = len(plain)
    header = struct.pack(
        "<4sHHIIII32s",
        b"CCB1",
        method,
        transform,
        int(dictionary is not None),
        len(plain),
        intermediate,
        len(payload),
        hashlib.sha256(plain).digest(),
    )
    if dictionary is not None:
        header += hashlib.sha256(dictionary).digest()
    data = header + payload
    return data + struct.pack("<I", zlib.crc32(data))


class Recovery(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.work = Path(folder.name)
        self.src, self.dst = self.work / "source", self.work / "output"

    def command(self, *args, success=True):
        shutil.copyfile(TOOLS / "recover.py", self.work / "recover.py")
        result = subprocess.run(
            [sys.executable, "-I", "-B", "recover.py", *args],
            cwd=self.work,
            check=False,
            capture_output=True,
            timeout=10,
        )
        self.assertEqual(result.returncode == 0, success, (args, result.stderr))
        if not success:
            self.assertNotIn(b"Traceback", result.stderr)
        self.assertFalse(any(self.work.glob(".recover-*")))
        return result.stdout if success else result.stderr

    def test_site_example_requires_its_private_decoder(self):
        source = (VECTORS / "site-runs.ccb").read_bytes()
        self.src.write_bytes(source)
        identity = hashlib.sha256(bytes(256) + bytes([1, 1, 7])).hexdigest()
        self.command("block", self.src, self.dst, "--expect", identity, success=False)
        self.assertFalse(self.dst.exists())

    def test_block_pin_limits_integrity_and_no_overwrite(self):
        source = (VECTORS / "plain.ccb").read_bytes()
        self.src.write_bytes(source)
        args = ["block", self.src, self.dst]
        pin = ["--expect", EXPECTED]
        for options in (
            [],
            ["--expect", "00" * 32],
            pin + ["--max-output", "2"],
            pin * 2,
            ["--expect", "xxx"],
        ):
            self.command(*args, *options, success=False)
            self.assertFalse(self.dst.exists())
        for data in [source[:-1], source + b"!", source[:56] + b"def" + source[-4:]]:
            self.src.write_bytes(data)
            self.command(*args, *pin, success=False)
            self.assertFalse(self.dst.exists())
        self.src.write_bytes(source)
        self.command(*args, *pin)
        self.assertEqual(self.dst.read_bytes(), b"abc")
        self.dst.write_bytes(b"existing")
        self.command(*args, *pin, success=False)
        self.assertEqual(self.dst.read_bytes(), b"existing")

    def test_pcm_extension_is_explicit_and_limited_to_its_documented_profile(self):
        # Unsigned mono samples centered to -31, -30 and -29. A second
        # difference predictor produces residuals -31, 32 and 0.
        raw = b"abc"
        payload = b"APD1\x01\x08\0\0\x02" + bytes(7) + bytes((61, 64, 0))
        good = frame(raw, payload, 0, 0x8202, len(payload))
        self.src.write_bytes(good)
        args = ["block", self.src, self.dst, "--expect", EXPECTED]
        flag = ["--transform", "apd1"]
        self.command(*args, success=False)
        self.command(*args, *flag, *flag, success=False)
        self.command(*args, *flag, "--max-output", "2", success=False)
        self.command(*args, *flag)
        self.assertEqual(self.dst.read_bytes(), raw)
        self.dst.unlink()
        for index, value in [
            (0, 66),
            (4, 0),
            (4, 9),
            (5, 7),
            (5, 32),
            (6, 1),
            (8, 3),
            (9, 1),
            (15, 1),
        ]:
            broken = bytearray(payload)
            broken[index] = value
            self.src.write_bytes(frame(raw, broken, 0, 0x8202, len(payload)))
            self.command(*args, *flag, success=False)
        for data in (payload[:-1], payload + b"!", payload[:15]):
            self.src.write_bytes(frame(raw, data, 0, 0x8202, len(data)))
            self.command(*args, *flag, success=False)
        self.src.write_bytes(frame(raw, payload, 0, 0x8203, len(payload)))
        self.command(*args, *flag, success=False)
        self.command(
            "job",
            self.src,
            *flag,
            "--root",
            PACK,
            "--scope",
            "1",
            "--job",
            "1",
            "--generation",
            "1",
            success=False,
        )
        self.assertFalse(self.dst.exists())

        # Independent, single-block CCS1 archive with a separately pinned root.
        index = struct.pack("<II32s", len(good), len(raw), hashlib.sha256(good).digest())
        footer = struct.pack("<IQ32s", 1, len(raw), hashlib.sha256(raw).digest())
        root = hashlib.sha256(b"CCS1" + index + footer + b"CEND").digest()
        self.src.write_bytes(
            b"CCS1"
            + struct.pack("<I", len(good))
            + good
            + bytes(4)
            + index
            + footer
            + root
            + b"CEND"
        )
        archive = ["archive", *args[1:], "--root", root.hex()]
        self.command(*archive, success=False)
        self.command(*archive, *flag)
        self.assertEqual(self.dst.read_bytes(), raw)

    def test_indexed_stream(self):
        source = (VECTORS / "plain.ccs").read_bytes()
        self.src.write_bytes(source)
        args = ["archive", self.src, self.dst, "--expect", EXPECTED, "--root", ARCHIVE]
        self.command(*args)
        self.assertEqual(self.dst.read_bytes(), b"abc")
        self.dst.unlink()
        for bad in [args[:-2], args[:-1] + [PACK], args[:4] + [PACK] + args[5:]]:
            self.command(*bad, success=False)
            self.assertFalse(self.dst.exists())
        for pos in (0, 4, 64, 71, 75, 98, 115, 140, 171, 194):
            data = bytearray(source)
            data[pos] ^= 1
            self.src.write_bytes(data)
            self.command(*args, success=False)
            self.assertFalse(self.dst.exists())

    def test_portable_pack(self):
        source = (VECTORS / "plain.ccp").read_bytes()
        self.src.write_bytes(source)
        pins = ["--root", PACK, "--scope", "12", "--job", "9", "--generation", "13"]
        verify = ["job", self.src, *pins]
        self.assertIn(b"9 bytes", self.command(*verify))
        for i, body in enumerate([b"abcabc", b"abc"]):
            self.command("job", self.src, self.dst, *pins, "--entry", str(i))
            self.assertEqual(self.dst.read_bytes(), body)
            self.dst.unlink()
        for option in [
            pins,
            pins + ["--entry", "2"],
            pins[:-1] + ["14", "--entry", "0"],
            pins[:3] + ["13"] + pins[4:] + ["--entry", "1"],
            pins[:5] + ["5"] + pins[6:] + ["--entry", "1"],
        ]:
            self.command("job", self.src, self.dst, *option, success=False)
            self.assertFalse(self.dst.exists())
        for pos in [0, 4, 60, 67, 123, 400, 575, 591, 612]:
            damaged = bytearray(source)
            damaged[pos] ^= 1
            self.src.write_bytes(damaged)
            self.command(*verify, success=False)
            self.assertFalse(self.dst.exists())

    def test_lz4(self):
        plain = b"abc" * 4 + b"12345"
        payload = b"\x35abc\x03\x00\x5012345"
        args = ["block", self.src, "--expect", hashlib.sha256(plain).hexdigest()]
        self.src.write_bytes(frame(plain, payload, 2))
        self.command(*args)
        for malformed in [
            b"",
            b"\x01\x00\x00",
            payload[:-1],
            payload + b"!",
            b"\x35abc\xff\xff\x5012345",
            b"\xf0\xff\xff",
        ]:
            self.src.write_bytes(frame(plain, malformed, 2))
            self.command(*args, success=False)
        short = b"a" * 23 + b"final"
        self.src.write_bytes(frame(short, b"\x1fa\x01\x00\x03\x50final", 2))
        self.command("block", self.src, "--expect", hashlib.sha256(short).hexdigest())

    def test_long_match(self):
        plain = b"abc" * 152001 + b"12345"
        extra = 3 * 152000 - 19
        payload = (
            b"\x3fabc\x03\x00" + b"\xff" * (extra // 255) + bytes([extra % 255]) + b"\x5012345"
        )
        self.src.write_bytes(frame(plain, payload, 2))
        self.command("block", self.src, "--expect", hashlib.sha256(plain).hexdigest())

    @unittest.skipUnless(sys.version_info >= (3, 14), "needs the standard Zstd module")
    def test_zstandard(self):
        from compression import zstd

        plain = b"metal panels stock 33540" * 900
        args = ["block", self.src, "--expect", hashlib.sha256(plain).hexdigest()]
        payload = zstd.compress(plain, level=3)
        self.src.write_bytes(frame(plain, payload, 1))
        self.command(*args)
        for malformed in (payload[:-1], payload * 2, zstd.compress(plain * 50), b""):
            self.src.write_bytes(frame(plain, malformed, 1))
            self.command(*args, success=False)
        dictionary = b"metal panels stock 33455" * 24
        payload = zstd.compress(plain, zstd_dict=zstd.ZstdDict(dictionary, is_raw=True))
        self.src.write_bytes(frame(plain, payload, 1, dictionary=dictionary))
        path = self.work / "dictionary"
        self.command(*args, success=False)
        path.write_bytes(b"wrong dictionary")
        self.command(*args, "--dictionary", path, success=False)
        path.write_bytes(dictionary)
        self.command(*args, "--dictionary", path)

    def test_structured(self):
        sign = struct.pack("<Q", (1 << 63))
        nan = struct.pack("<Q", 0x7FF8000000000089)
        cases = [
            (0, b"metadata", b"metadata"),
            (1, b"\x01\x00\x02\x00", b"\x01\x02\x00\x00"),
            (5, struct.pack("<II", 3, 6), b"\x03\x03" + bytes(6)),
            (7, struct.pack("<III", 1, 3, 6), b"\x02\x2a"),
            (8, struct.pack("<QQ", 0, 0), b"\x00"),
            (9, b"34.\xff", b"\xa2.\xff\xff"),
            (
                10,
                struct.pack("<d", 1.25) + sign + nan,
                b"\xfc" + struct.pack("<i", 1250) + b"\xfe" + sign + b"\xfe" + nan,
            ),
            (11, b"\x00\x01\x02" + struct.pack("<d", 0), b"\x00\x01\x02"),
        ]
        entries = b"".join(struct.pack("<HII", key, len(a), len(b)) for key, a, b in cases)
        table = struct.pack("<H", len(cases)) + entries + b"".join(b for _, _, b in cases)
        plain = b"".join(a for _, a, _ in cases)
        self.src.write_bytes(frame(plain, table, 0, 12, len(table)))
        args = ["block", self.src, self.dst, "--expect", hashlib.sha256(plain).hexdigest()]
        self.command(*args)
        self.assertEqual(self.dst.read_bytes(), plain)
        self.dst.unlink()
        for broken in (table[:2], b"\x01\x00\x0c" + table[3:], table + b"!", table[:-1]):
            self.src.write_bytes(frame(plain, broken, 0, 12, len(broken)))
            self.command(*args, success=False)
            self.assertFalse(self.dst.exists())
        for method, original, invalid in [
            (7, bytes(8), b"\x01\x00"),
            (7, bytes(8), b"\x02\xf0"),
            (9, b"a", b"\xffa"),
            (11, b"", b"\xff"),
            (12, b"", b"\x00\x00"),
        ]:
            self.src.write_bytes(frame(original, invalid, 0, method, len(invalid)))
            self.command(
                "block", self.src, "--expect", hashlib.sha256(original).hexdigest(), success=False
            )

    def test_shared_original_needs_no_rust_index_or_implicit_frame_substitution(self):
        def sha(data):
            return hashlib.sha256(data).digest()

        def identity(data):
            return struct.pack("<Q32s", len(data), sha(data))

        def record(blob):
            return struct.pack("<II32s", len(blob), 4, sha(blob))

        root = self.work / "extra"
        root.mkdir()
        raw = b"abcdefghabcd"
        prefix = f"{18:032x}."
        first = frame(b"abcd", b"abcd", 0)
        middle = frame(b"efgh", b"egfh", 0, 1)
        literal = frame(b"tile", b"tile", 0)
        rev = struct.pack("<16s16sQ", (18).to_bytes(16, "little"), (41).to_bytes(16, "little"), 5)
        head = rev + identity(raw)
        table = record(first) + record(middle) + record(first)
        manifest = b"CMR1" + head + struct.pack("<II", 3, 0) + table
        source = head + sha(manifest)
        (root / f"{prefix}r.{41:032x}.{5:016x}").write_bytes(manifest)
        mid = root / (prefix + "b." + sha(middle).hex())
        mid.write_bytes(middle)
        (root / (prefix + "b." + sha(literal).hex())).write_bytes(literal)
        pin = self.work / "original.pin"
        pin.write_bytes(b"CPN1" + source)
        args = ["backup", root, self.dst, "--pin", pin, "--pin-sha256", sha(pin.read_bytes()).hex()]
        opt = ["--source", self.src]
        self.src.write_bytes(raw)
        self.command(*args, success=False)
        self.command(*args, *opt)
        self.assertEqual(self.dst.read_bytes(), raw)
        self.dst.unlink()
        self.command(*args, *opt, *opt, success=False)
        self.command("block", mid, "--expect", sha(b"efgh").hex(), *opt, success=False)
        mid.unlink()
        self.command(*args, *opt, success=False)
        mid.write_bytes(middle)
        self.command(*args, *opt, "--max-output", "11", success=False)
        view = b"tiledefgha"
        spec = struct.pack("<HBBI", 11, 6, 0, 1) + sha(b"slice") + sha(b"tool")
        payload = source + spec + identity(view)
        recipe = b"CVR1" + payload + struct.pack("<IB", 2, 2) + record(literal)
        recipe += struct.pack("<BQQ", 1, 3, 6)
        (root / (prefix + "v." + sha(recipe).hex())).write_bytes(recipe)
        pin.write_bytes(b"CVP1" + payload + sha(recipe))
        args[-1] = sha(pin.read_bytes()).hex()
        for damaged in (raw[:-1], raw + b"!", raw[:-1] + b"?", b"!" + raw[1:]):
            self.src.write_bytes(damaged)
            self.command(*args, *opt, success=False)
            self.assertFalse(self.dst.exists())
        self.src.write_bytes(raw)
        self.command(*args, *opt)
        self.assertEqual(self.dst.read_bytes(), view)

        # A view-specific literal must have its own supplemental copy,
        # even when the last source read produced an identical block.
        self.dst.unlink()
        payload = source + spec + identity(b"abcdabcd")
        recipe = b"CVR1" + payload + struct.pack("<IBQQB", 2, 1, 0, 4, 2) + record(first)
        (root / (prefix + "v." + sha(recipe).hex())).write_bytes(recipe)
        pin.write_bytes(b"CVP1" + payload + sha(recipe))
        args[-1] = sha(pin.read_bytes()).hex()
        repeated = root / (prefix + "b." + sha(first).hex())
        self.command(*args, *opt, success=False)
        self.assertFalse(self.dst.exists())
        repeated.write_bytes(first[:-1] + bytes([first[-1] ^ 1]))
        self.command(*args, *opt, success=False)
        self.assertFalse(self.dst.exists())
        repeated.write_bytes(first)
        self.command(*args, *opt)
        self.assertEqual(self.dst.read_bytes(), b"abcdabcd")

    def test_compact_file_needs_both_pins_and_all_physical_bytes(self):
        layout = (VECTORS / "plain.ccl").read_bytes()
        expected = "988bf7acd657e06b443aec58b9c6b28fbf365c1db353967394f8beb6f62e42e3"
        option = ["--compact-sha256", expected]
        self.src.write_bytes(layout)
        for name, body in [("plain.cpn", b"abcabc"), ("plain.cvp", b"bcabc")]:
            pin = VECTORS / name
            args = [
                "backup",
                self.src,
                self.dst,
                "--pin",
                pin,
                "--pin-sha256",
                hashlib.sha256(pin.read_bytes()).hexdigest(),
            ]
            self.command(*args, *option)
            self.assertEqual(self.dst.read_bytes(), body)
            self.command(*args, *option, success=False)
            self.dst.unlink()
            for bad in [
                [],
                option * 2,
                option + ["--source", self.src],
                ["--compact-sha256", "00" * 32],
                option + ["--max-output", "4"],
            ]:
                self.command(*args, *bad, success=False)
                self.assertFalse(self.dst.exists())
            for damaged in [
                layout[:-1],
                layout + b"!",
                layout[:56] + b"!" + layout[57:],
                layout[:-1] + bytes([layout[-1] ^ 1]),
            ]:
                self.src.write_bytes(damaged)
                self.command(*args, *option, success=False)
                self.assertFalse(self.dst.exists())
            self.src.write_bytes(layout)
        self.command("archive", self.src, *option, success=False)

    def test_explicit_pcm_backup(self):
        def digest(data):
            return hashlib.sha256(data).digest()

        block = frame(
            b"abc", b"APD1\x01\x08\0\0\x02" + bytes(7) + bytes((61, 64, 0)), 0, 0x8202, 19
        )
        self.src.mkdir()
        prefix = f"{18:032x}"
        record = struct.pack("<II", len(block), 3) + digest(block)
        rev = struct.pack("<16s16sQ", (18).to_bytes(16, "little"), (41).to_bytes(16, "little"), 5)
        head = rev + struct.pack("<Q32s", 3, digest(b"abc"))
        manifest = b"CMR1" + head + struct.pack("<II", 1, 0) + record
        (self.src / f"{prefix}.r.{41:032x}.{5:016x}").write_bytes(manifest)
        (self.src / f"{prefix}.b.{digest(block).hex()}").write_bytes(block)
        pin = self.work / "pin"
        pin.write_bytes(b"CPN1" + head + digest(manifest))
        args = [
            "backup",
            self.src,
            self.dst,
            "--pin",
            pin,
            "--pin-sha256",
            digest(pin.read_bytes()).hex(),
        ]
        self.command(*args, success=False)
        self.command(*args, "--transform", "apd1")
        self.assertEqual(self.dst.read_bytes(), b"abc")

    def test_backup(self):
        def digest(data):
            return hashlib.sha256(data).digest()

        def identity(data):
            return struct.pack("<Q", len(data)) + digest(data)

        block = (VECTORS / "plain.ccb").read_bytes()
        root = self.src
        root.mkdir()
        prefix = f"{18:032x}"
        record = struct.pack("<II", len(block), 3) + digest(block)
        rev = struct.pack("<16s16sQ", (18).to_bytes(16, "little"), (41).to_bytes(16, "little"), 5)
        head = rev + identity(b"abcabc")
        manifest = b"CMR1" + head + struct.pack("<II", 2, 0) + record * 2
        pin = head + digest(manifest)
        meta = root / f"{prefix}.r.{41:032x}.{5:016x}"
        meta.write_bytes(manifest)
        part = root / f"{prefix}.b.{digest(block).hex()}"
        part.write_bytes(block)
        file = self.work / "trusted"
        file.write_bytes(b"CPN1" + pin)
        args = ["backup", root, self.dst, "--pin", file, "--pin-sha256"]
        self.command(*args, digest(file.read_bytes()).hex())
        self.assertEqual(self.dst.read_bytes(), b"abcabc")
        self.dst.unlink()
        spec = struct.pack("<HBBI", 11, 6, 0, 1) + digest(b"slice") + digest(b"tool")
        payload = pin + spec + identity(b"bcababc")
        recipe = b"CVR1" + payload + struct.pack("<IBQQB", 2, 1, 1, 4, 2) + record
        descriptor = root / f"{prefix}.v.{digest(recipe).hex()}"
        descriptor.write_bytes(recipe)
        file.write_bytes(b"CVP1" + payload + digest(recipe))
        expected = digest(file.read_bytes()).hex()
        self.command(*args, expected)
        self.assertEqual(self.dst.read_bytes(), b"bcababc")
        self.dst.unlink()
        self.command(*args, "00" * 32, success=False)
        self.command("backup", root, root / "forbidden", *args[3:], expected, success=False)
        self.assertFalse((root / "forbidden").exists())
        for damaged in [meta, part, descriptor, file]:
            data = damaged.read_bytes()
            damaged.write_bytes(data[:-1])
            self.command(*args, expected, success=False)
            self.assertFalse(self.dst.exists())
            damaged.write_bytes(data)

    def test_validate_complete_index_before_decoding(self):
        damaged = bytearray((VECTORS / "plain.ccp").read_bytes())
        damaged[60] ^= 1  # payload damage must not mask the invalid second entry
        damaged[386] = 1  # reserved view flag
        root = hashlib.sha256(damaged[:4] + damaged[67:-36] + damaged[-4:]).digest()
        damaged[-36:-4] = root
        self.src.write_bytes(damaged)
        message = self.command(
            "job",
            self.src,
            self.dst,
            "--entry",
            "0",
            "--root",
            root.hex(),
            "--scope",
            "12",
            "--job",
            "9",
            "--generation",
            "13",
            success=False,
        )
        self.assertIn(b"view flags", message)
        self.assertFalse(self.dst.exists())

    def test_view_can_survive_an_unrelated_dictionary_loss(self):
        def sha(value):
            return hashlib.sha256(value).digest()

        scope, item, version = 18, 7, 4
        blob = (VECTORS / "plain.ccb").read_bytes()
        root = self.src
        root.mkdir()
        prefix = f"{scope:032x}"
        rev = struct.pack(
            "<16s16sQ", scope.to_bytes(16, "little"), item.to_bytes(16, "little"), version
        )
        header = rev + struct.pack("<Q32s", 3, sha(b"raw"))
        lost = struct.pack("<32sI", sha(b"dictionary"), 10)
        manifest = (
            b"CMR1"
            + header
            + struct.pack("<II", 1, 1)
            + lost
            + struct.pack("<II32s", 103, 3, sha(b"unavailable"))
        )
        (root / f"{prefix}.r.{item:032x}.{version:016x}").write_bytes(manifest)
        (root / f"{prefix}.b.{sha(blob).hex()}").write_bytes(blob)
        spec = struct.pack("<HBBI", 11, 6, 0, 0) + bytes(64)
        payload = header + sha(manifest) + spec + struct.pack("<Q32s", 3, sha(b"abc"))
        recipe = b"CVR1" + payload + struct.pack("<IBII32s", 1, 2, len(blob), 3, sha(blob))
        (root / f"{prefix}.v.{sha(recipe).hex()}").write_bytes(recipe)
        pin = self.work / "pin"
        pin.write_bytes(b"CVP1" + payload + sha(recipe))
        self.command(
            "backup", root, self.dst, "--pin", pin, "--pin-sha256", sha(pin.read_bytes()).hex()
        )
        self.assertEqual(self.dst.read_bytes(), b"abc")

    @unittest.skipUnless(sys.version_info >= (3, 14), "needs the standard Zstd module")
    def test_dictionary_literal_rejected(self):
        from compression import zstd

        def sha(v):
            return hashlib.sha256(v).digest()

        dictionary = b"required dictionary" * 3
        plain = b"abc"
        body = zstd.compress(plain, zstd_dict=zstd.ZstdDict(dictionary, is_raw=True))
        block = frame(plain, body, 1, dictionary=dictionary)
        root = self.src
        root.mkdir()
        prefix = "0" * 32
        (root / f"{prefix}.d.{sha(dictionary).hex()}").write_bytes(dictionary)
        (root / f"{prefix}.b.{sha(block).hex()}").write_bytes(block)
        rec = struct.pack("<II32s", len(block), 3, sha(block))
        head = bytes(40) + struct.pack("<Q32s", 3, sha(plain))
        manifest = (
            b"CMR1" + head + struct.pack("<II32sI", 1, 1, sha(dictionary), len(dictionary)) + rec
        )
        (root / f"{prefix}.r.{prefix}.{'0' * 16}").write_bytes(manifest)
        spec = struct.pack("<HBBI", 11, 6, 0, 1) + bytes(64)
        payload = head + sha(manifest) + spec + struct.pack("<Q32s", 6, sha(plain * 2))
        recipe = b"CVR1" + payload + struct.pack("<IBQQB", 2, 1, 0, 3, 2) + rec
        (root / f"{prefix}.v.{sha(recipe).hex()}").write_bytes(recipe)
        pin = self.work / "pin"
        pin.write_bytes(b"CVP1" + payload + sha(recipe))
        self.command(
            "backup",
            root,
            self.dst,
            "--pin",
            pin,
            "--pin-sha256",
            sha(pin.read_bytes()).hex(),
            success=False,
        )
        self.assertFalse(self.dst.exists())


if __name__ == "__main__":
    unittest.main()
