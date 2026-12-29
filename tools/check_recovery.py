"""Run isolated Python recovery on output from a real Rust encoder."""

import argparse
import hashlib
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        tmp = Path(folder)
        data = tmp / "encoded"
        status = subprocess.run(
            [
                "cargo",
                "run",
                "--locked",
                "--offline",
                "--release",
                "--quiet",
                "--all-features",
                "-p",
                "custom-compression",
                "--example",
                "recovery_cases",
                "--",
                str(data),
            ],
            cwd=ROOT,
            check=True,
            stdout=subprocess.PIPE,
            text=True,
        )
        roots = dict(line.split() for line in status.stdout.splitlines())
        isolated = tmp / "isolated"
        isolated.mkdir()
        shutil.copyfile(ROOT / "tools" / "recover.py", isolated / "recover.py")

        def verify(name, mode, original, *options):
            compact = "--compact-sha256" in options
            label = "compact-" + name if compact else name
            target = isolated / (label + "." + original.name)
            source = data / ("store" if mode == "backup" else name)
            if compact:
                source = data / "revision.ccl"
            args = [sys.executable, "-I", "-B", "recover.py", mode, source, target, *options]
            if mode == "backup":
                args.extend(["--pin", data / name, "--pin-sha256", roots[name]])
            if mode in ("archive", "block"):
                args.extend(["--expect", sha(original)])
            if mode in ("job", "archive"):
                args.extend(["--root", roots[name]])
            proc = subprocess.run(
                args, cwd=isolated, check=False, capture_output=True, timeout=90, text=True
            )
            if proc.returncode or original.read_bytes() != target.read_bytes():
                raise RuntimeError(f"Independent verification failed for {name} {proc.stderr}")
            print(label, target.stat().st_size, "exact bytes")

        verify("plain.ccb", "block", data / "view.bin")
        verify(
            "combined.ccs",
            "archive",
            data / "combined.bin",
            "--dictionary",
            data / "trained.dict",
            "--dictionary",
            data / "raw.dict",
        )
        verify("original.pin", "backup", data / "combined.bin")
        verify("view.pin", "backup", data / "view.bin")
        compact = ["--compact-sha256", roots["revision.ccl"]]
        verify("original.pin", "backup", data / "combined.bin", *compact)
        verify("view.pin", "backup", data / "view.bin", *compact)
        for codec in ("raw", "zstd", "lz4"):
            name = f"{codec}.ccp"
            args = ["--scope", "12", "--job", "9", "--generation", "13"]
            verify(name, "job", data / "combined.bin", *args, "--entry", "0")
            verify(name, "job", data / "view.bin", *args, "--entry", "1")


if __name__ == "__main__":
    run()
