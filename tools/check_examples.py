"""Run the two README programs as independent, locked Rust consumers."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_distribution import FORMATS, ROOT, check_lock, release, require


def example(package, kind):
    text = (package / "README.md").read_text(encoding="utf-8")
    fence = "```" + kind + "\n"
    require(text.count(fence) == 1, f"expected one {kind} example in {package.name}")
    return text.split(fence)[1].split("\n```")[0] + "\n"


def check(folder, package, expected, *args, core=None):
    name = folder.name
    package_path = json.dumps(package.resolve(strict=True).as_posix(), ensure_ascii=False)
    dependency = example(package, "toml").removeprefix("[dependencies]\n")
    version = release()["version"]
    local = {name: "0.0.0", "custom-compression": version}
    if core is not None:
        relative = "../custom-compression/crates/formats"
        lock = ROOT / "Cargo.lock"
        if package != FORMATS:
            # Cargo strips path dependencies from the normalized companion manifest.
            # Resolve the unpublished dependency locally, only in this throwaway client.
            path = json.dumps(core.resolve(strict=True).as_posix(), ensure_ascii=False)
            dependency += f'\n[patch.crates-io]\ncustom-compression = {{ path = {path} }}\n'
            lock = package / "Cargo.lock"
        local["compression-formats"] = version
    else:
        relative = "../custom-compression"
        lock = package / "Cargo.lock"
    require(f'"{relative}"' in dependency, "README path dependency changed")
    dependency = dependency.replace(f'"{relative}"', package_path)
    (folder / "src").mkdir(parents=True)
    (folder / "src/main.rs").write_text(example(package, "rust"), encoding="utf-8")
    (folder / "Cargo.toml").write_text(
        f'[workspace]\nresolver = "3"\n[package]\nname = "{name}"\nversion = "0.0.0"\n'
        'edition = "2024"\npublish = false\n[dependencies]\n' + dependency,
        encoding="utf-8",
    )
    shutil.copyfile(lock, folder / "Cargo.lock")
    env = {
        **os.environ,
        "CARGO_NET_OFFLINE": "true",
        "CARGO_INCREMENTAL": "0",
        "CARGO_BUILD_JOBS": "1",
    }
    env.setdefault("CARGO_TARGET_DIR", str(folder.parent / "build"))
    subprocess.run(
        ["cargo", "metadata", "--offline", "--format-version", "1"],
        cwd=folder,
        env=env,
        stdout=subprocess.DEVNULL,
        check=True,
    )
    check_lock((folder / "Cargo.lock").read_bytes(), lock, local)
    output = subprocess.check_output(
        ["cargo", "run", "--quiet", "--offline", "--locked", "--", *args],
        cwd=folder,
        env=env,
        text=True,
    )
    require(output.strip() == expected, f"different output for {name}")
    print(output.strip())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--packages", type=Path, help="use both verified, unpacked crates")
    directory = parser.parse_args().packages
    core = directory / "custom-compression" if directory else ROOT
    formats = directory / "compression-formats" if directory else FORMATS
    with tempfile.TemporaryDirectory() as directory:
        folder = Path(directory)
        check(folder / "compression-demo", core, "Recovered 8192 bytes exactly")
        check(
            folder / "zip-demo",
            formats,
            "2 members, exact XML recovered",
            (formats / "vectors/simple.zip").resolve(strict=True),
            core=core,
        )


if __name__ == "__main__":
    main()
