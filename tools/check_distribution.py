"""Check local Cargo packaging against a trusted, clean Git checkout."""

import argparse
import hashlib
import json
import subprocess
import tarfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FORMATS = ROOT / "crates/formats"
MAX_SOURCE = 64 << 20
LICENSE_DIGEST = "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30"
NOTICES = {"LICENSE", "NOTICE", "THIRD_PARTY.md", "THIRD_PARTY_NOTICES.txt"}
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def output(*args):
    return subprocess.check_output(args, cwd=ROOT).decode("utf-8")


def package_files(folder):
    prefix = "" if folder == ROOT else "crates/formats/"
    tracked = {
        p.removeprefix(prefix)
        for p in output("git", "ls-files", "-z").split("\0")
        if p.startswith(prefix)
    }
    expected = NOTICES | {"Cargo.toml", "Cargo.toml.orig", "Cargo.lock", "README.md"}
    expected.update(p for p in tracked if p.startswith(("src/", "tests/", "vectors/")))
    if folder == FORMATS:
        return expected | {"PLAYBACK.md", "SEARCH.md"}

    expected.update(p for p in tracked if p.startswith("examples/"))
    expected.update(p for p in tracked if p.startswith("docs/") and p.endswith(".md"))
    return expected | {
        "CHANGELOG.md",
        "CONTRIBUTING.md",
        "GLOSSARY.md",
        "SECURITY.md",
        "tools/recover.py",
        "tools/test_recover.py",
        "tools/vectors.py",
        "tools/check_recovery.py",
        "tools/check_standard.py",
        "tools/test_standard.py",
    }


def check_workspace():
    require(not output("git", "status", "--porcelain"), "use a clean Git checkout")
    raw = output(
        "cargo", "metadata", "--locked", "--offline", "--all-features", "--format-version", "1"
    )
    meta = json.loads(raw)
    local = set()
    registry = set()
    for pkg in meta["packages"]:
        if pkg["source"]:
            require(pkg["source"] == REGISTRY, "unexpected registry or Git dependency")
            name, ver, terms = pkg["name"], pkg["version"], pkg["license"]
            require(terms, f"missing license declaration for {name}")
            registry.add(f"| `{name}` | `{ver}` | `{terms}` |")
            continue
        require(pkg["license"] == "Apache-2.0" and pkg["publish"] == [], "package policy")
        require(pkg["repository"] == release()["repository"], "repository mismatch")
        folder = Path(pkg["manifest_path"]).parent.resolve()
        local.add((pkg["name"], folder))
        digest = hashlib.sha256((folder / "LICENSE").read_bytes()).hexdigest()
        require(digest == LICENSE_DIGEST, "Apache license differs from official text")
        notice = (folder / "NOTICE").read_text(encoding="utf-8")
        require("Copyright 2026 Echo-Scorpion" in notice, "missing copyright notice")
        inventory = folder / "THIRD_PARTY.md"
        for path in (inventory, folder / "THIRD_PARTY_NOTICES.txt"):
            require(path.read_bytes() == (ROOT / path.name).read_bytes(), "different notices")
    require(
        local == {("custom-compression", ROOT), ("compression-formats", FORMATS)},
        "unexpected local dependency",
    )
    inventory = (ROOT / "THIRD_PARTY.md").read_text(encoding="utf-8").splitlines()
    require(
        {row for row in inventory if row.startswith("| `")} == registry,
        "dependency table differs from locked metadata",
    )

    print(len(registry), "registry declarations matched")
    return Path(meta["target_directory"]) / "package"


def release():
    return tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]


def lock_members(data):
    registry = set()
    local = {}
    seen = set()
    for package in tomllib.loads(data.decode("utf-8"))["package"]:
        name, version = package["name"], package["version"]
        require((name, version) not in seen, "repeated package in lock")
        seen.add((name, version))
        if "source" in package:
            registry.add((name, version, package["source"], package["checksum"]))
        else:
            require(name not in local and "checksum" not in package, "unexpected local package")
            local[name] = version
    return registry, local


def check_lock(data, reference, expected_local):
    registry, local = lock_members(data)
    approved, _ = lock_members(reference.read_bytes())
    require(registry <= approved, "unrecognized dependency in lock")
    require(local == expected_local, "unexpected path or workspace package")
    return len(registry)


def check_generated(files, crate, folder):
    original = release()
    normalized = tomllib.loads(files["Cargo.toml"].decode("utf-8"))
    pkg = normalized["package"]
    require(pkg["publish"] is False and pkg["name"] == crate, "identity or publication policy")
    for key in ("version", "edition", "rust-version", "license", "repository", "authors"):
        require(pkg[key] == original[key], f"changed {key}")
    require("workspace" not in normalized, "unresolved workspace")
    for kind in ("dependencies", "build-dependencies", "dev-dependencies"):
        for dep in normalized.get(kind, {}).values():
            require("path" not in dep and "git" not in dep, "nonportable package dependency")
    local = {crate: pkg["version"]}
    if folder == FORMATS:
        dep = normalized["dependencies"]["custom-compression"]
        require(dep["version"] == "=" + original["version"], "unpaired core dependency")
        local["custom-compression"] = original["version"]
    count = check_lock(files["Cargo.lock"], ROOT / "Cargo.lock", local)
    require(".cargo_vcs_info.json" in files, "missing source revision")
    info = json.loads(files[".cargo_vcs_info.json"])
    prefix = "" if folder == ROOT else folder.relative_to(ROOT).as_posix()
    require(info["path_in_vcs"] == prefix and not info["git"].get("dirty"), "dirty or wrong source")
    require(
        info["git"]["sha1"] == output("git", "rev-parse", "HEAD").strip(),
        "wrong source revision",
    )
    return count


def check_package(directory, crate, folder):
    expected = package_files(folder)
    basename = f"{crate}-{release()['version']}"
    path = directory / (basename + ".crate")
    prefix = basename + "/"
    files = {}
    remaining = MAX_SOURCE
    with tarfile.open(path, "r:gz") as archive:
        for entry in archive:
            require(entry.name.startswith(prefix) and entry.isreg(), "package member type")
            name = entry.name.removeprefix(prefix)
            require(name in expected or name == ".cargo_vcs_info.json", "unexpected package member")
            require(name not in files and 0 <= entry.size <= remaining, "package size or duplicate")
            remaining -= entry.size
            with archive.extractfile(entry) as fp:
                body = fp.read()
            require(len(body) == entry.size, "truncated member")
            if name not in {"Cargo.toml", "Cargo.lock", ".cargo_vcs_info.json"}:
                source = "Cargo.toml" if name == "Cargo.toml.orig" else name
                require(body == (folder / source).read_bytes(), f"changed source {source}")
            files[name] = body
    require(expected <= files.keys(), f"incomplete {crate} package")
    dependencies = check_generated(files, crate, folder)
    with path.open("rb") as fp:
        digest = hashlib.file_digest(fp, "sha256").hexdigest()
    print(crate, digest, len(files), "files", dependencies, "locked registry packages")
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--extract", type=Path, help="new directory for both verified sources")
    args = parser.parse_args()
    directory = check_workspace()
    packages = {"custom-compression": ROOT, "compression-formats": FORMATS}
    checked = {name: check_package(directory, name, folder) for name, folder in packages.items()}
    if args.extract:
        args.extract.mkdir()
        for crate, files in checked.items():
            for name, contents in files.items():
                item = args.extract / crate / name
                item.parent.mkdir(parents=True, exist_ok=True)
                with item.open("xb") as dest:
                    dest.write(contents)


if __name__ == "__main__":
    main()
