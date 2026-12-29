"""Verify the external reader enforces the bounded body profile."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from check_standard import reference, verify


class Receiver(unittest.TestCase):
    def test_empty_requires_a_real_frame(self):
        for body in (b"", bytes.fromhex("502a4d1800000000")):
            with self.subTest(body=body), self.assertRaises(ValueError):
                verify("zstd", body, b"")
        with self.assertRaises(ValueError):
            verify("gzip", b"", b"")

    def test_only_one_complete_body(self):
        payload = b"exact" * 25
        for coding in ("gzip", "zstd"):
            body = reference(coding, payload)
            empty = reference(coding, b"")
            verify(coding, body, payload)
            for frame in (empty + body, body + empty, body + b"\0", body[:-1]):
                with self.subTest(coding=coding, n=len(frame)), self.assertRaises(ValueError):
                    verify(coding, frame, payload)


if __name__ == "__main__":
    unittest.main()
