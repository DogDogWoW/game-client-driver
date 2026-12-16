"""Build Windows x64 release archives from tested Driver executables."""

import argparse
from hashlib import file_digest
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import tempfile
import tomllib
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

from export_knowledge import export


ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-pc-windows-msvc"
PUBLISHABLE = ("game-driverctl", "driver-mock", "driver-signal-garden", "driver-s9a5")
RELEASE = re.compile(r"v[0-9]+\.[0-9]+\.[0-9]+", re.ASCII)
BUILD_PATH = re.compile(
    rb"(?i)(?:[A-Za-z]:[\\/](?:Users|home|workspace|build|runner|agent|a)[\\/]"
    rb"|/(?:home|Users)/[^\x00/\r\n ]+/|[\\/]\.cargo[\\/](?:registry|git)[\\/])"
)


def run(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True, encoding="utf-8")


def digest(path):
    with path.open("rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def document(value):
    return (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode()


def executable(path):
    data = path.read_bytes()
    if data[:2] != b"MZ":
        raise ValueError(f"not a Windows executable: {path.name}")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe:pe + 6] != b"PE\0\0\x64\x86":
        raise ValueError(f"not an x64 executable: {path.name}")
    # Refuse CodeView/PDB references and paths in narrow and wide strings.
    if re.search(rb"RSDS.{20}[^\0\r\n]+\.pdb\0", data, re.IGNORECASE | re.DOTALL):
        raise ValueError(f"debug symbols reference in {path.name}")
    for pattern in [BUILD_PATH, *(re.compile(re.escape(p.encode()), re.I)
                                  for p in (str(ROOT), str(ROOT).replace("\\", "/"),
                                            os.environ.get("USERPROFILE"),
                                            os.environ.get("CARGO_HOME")) if p)]:
        if any(pattern.search(candidate) for candidate in (data, data.replace(b"\0", b""))):
            raise ValueError(f"local build path in {path.name}")
    return data


def dependency_licenses():
    args = [word for package in PUBLISHABLE for word in ("-p", package)]
    tree = run("cargo", "tree", "--locked", "--target", TARGET, "--edges", "normal",
               "--prefix", "none", "--format", "{p}", *args)
    cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    licenses = {}
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    for crate in lock["package"]:
        name, version = crate["name"], crate["version"]
        if "source" not in crate or not re.search(rf"(?m)^{re.escape(name)} v{re.escape(version)}(?: |$)", tree):
            continue
        stem = f"{name}-{version}"
        matches = list((cargo / "registry/src").glob(f"*/{stem}"))
        if not matches:
            raise ValueError(f"missing registry sources for {stem}")
        folder = matches[0]
        metadata = tomllib.loads((folder / "Cargo.toml").read_text(encoding="utf-8"))["package"]
        license_paths = [path for path in folder.iterdir()
                         if path.is_file() and re.match(r"(?i)(?:licen[sc]e|notice|copyright)|unlicense", path.name)]
        if metadata.get("license-file"):
            path = (folder / metadata["license-file"]).resolve()
            if not path.is_relative_to(folder.resolve()):
                raise ValueError(f"external license file for {stem}")
            if path not in license_paths:
                license_paths.append(path)
        if not license_paths or not metadata.get("license"):
            raise ValueError(f"missing license declaration for {stem}")
        for path in license_paths:
            licenses[f"LICENSES/{stem}/{path.name}"] = path.read_bytes()
        licenses[f"LICENSES/{stem}/SPDX.txt"] = (metadata["license"] + "\n").encode()
    return licenses


def write_zip(path, members):
    with ZipFile(path, "x", compression=ZIP_DEFLATED, compresslevel=9) as archive:
        for name, data in sorted(members.items()):
            info = ZipInfo(name)
            info.external_attr = 0o100644 << 16
            archive.writestr(info, data, compress_type=ZIP_DEFLATED, compresslevel=9)
    with ZipFile(path) as archive:
        if archive.testzip() is not None:
            raise ValueError(f"failed to verify archive {path.name}")


def pack(args):
    release = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    if not RELEASE.fullmatch(args.tag) or args.tag != f"v{release}":
        raise ValueError("tag must match the workspace software version")
    commit = run("git", "rev-parse", "HEAD").strip()
    if not args.candidate:
        if commit != run("git", "rev-parse", "--verify", f"refs/tags/{args.tag}^{{commit}}").strip():
            raise ValueError("checkout does not match the release tag")
        if run("git", "status", "--porcelain"):
            raise ValueError("formal releases require a clean checkout")
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/game-client-driver", args.repository):
        raise ValueError("invalid Driver repository slug")

    if args.output.exists() and any(args.output.iterdir()):
        raise ValueError("release output directory must be empty")
    version = json.loads(run(str(args.bin / "game-driverctl.exe"), "version", "--json"))["result"]
    if (version["version"], version["os"], version["arch"]) != (release, "windows", "x86_64"):
        raise ValueError("CLI metadata does not match the candidate")
    adapter = {
        "id": "s9a5", "platform": "windows-x64", "host": "GameNative (SPV1)",
        "plugin": "driver_s9a5.dll",
        "client_build": re.search(r'CLIENT_BUILD: &str = "([^"]+)"', (ROOT / "crates/driver-s9a5/src/lib.rs").read_text(encoding="utf-8"))[1],
    }
    assets = {
        "tools": ("driver-tools-windows-x64.zip", {
            "skills/game-client-driver/SKILL.md": (ROOT / "skills/game-client-driver/SKILL.md").read_bytes(),
            "game-driverctl.exe": executable(args.bin / "game-driverctl.exe"),
            "examples/mock-town.json": (ROOT / "crates/game-driverctl/examples/mock-town.json").read_bytes(),
            "快速开始.md": (ROOT / "docs/使用指南/预编译组件.md").read_bytes(),
        }),
        "mock": ("driver-mock-windows-x64.zip", {
            "driver-mock.exe": executable(args.bin / "driver-mock.exe"),
            "模拟环境.md": (ROOT / "docs/使用指南/模拟环境.md").read_bytes(),
        }),
        "signal-garden": ("driver-signal-garden-windows-x64.zip", {
            "driver-signal-garden.exe": executable(args.bin / "driver-signal-garden.exe"),
            "check_agent.py": (ROOT / "crates/driver-signal-garden/check_agent.py").read_bytes(),
            "信号花园.md": (ROOT / "docs/使用指南/信号花园.md").read_bytes(),
        }),
        "s9a5": ("driver-s9a5-windows-x64.zip", {
            "driver_s9a5.dll": executable(args.bin / "driver_s9a5.dll"),
            "adapter.json": document(adapter),
            "配置模板.md": (ROOT / "docs/版本适配/S9A5/配置模板.md").read_bytes(),
            "接入指南.md": (ROOT / "docs/版本适配/S9A5/接入指南.md").read_bytes(),
        }),
    }
    args.output.mkdir(parents=True, exist_ok=True)
    knowledge_version = (ROOT / "scripts/knowledge-version.txt").read_text(encoding="utf-8").strip()
    url = f"https://github.com/{args.repository}/releases/download/{args.tag}/"
    source = f"https://github.com/{args.repository}/tree/{commit}"
    common = {
        "LICENSE": (ROOT / "LICENSE").read_bytes(),
        "THIRD_PARTY_NOTICES.md": (ROOT / "docs/项目维护/第三方声明.md").read_bytes(),
        "对应源码.txt": (source + "\n").encode(),
    }
    licenses = dependency_licenses()
    with tempfile.TemporaryDirectory(prefix="driver-release-", dir=args.output.parent) as staging:
        temporary = Path(staging)
        exported = temporary / "knowledge"
        export(commit, knowledge_version, exported, "s9a5")
        assets["knowledge"] = ("driver-knowledge.zip", {
            path.relative_to(exported).as_posix(): path.read_bytes()
            for path in exported.rglob("*")
            if path.is_file() and path.relative_to(exported).parts[0] in {"manifest.yaml", "units", "content"}
        })
        records = []
        for asset_id, (name, files) in assets.items():
            path = temporary / name
            write_zip(path, files | common | (licenses if asset_id != "knowledge" else {}))
            entry = {"id": asset_id, "name": name, "url": url + name,
                     "size": path.stat().st_size, "sha256": digest(path)}
            if asset_id == "knowledge":
                entry["package_version"] = knowledge_version
            records.append(entry)
        manifest = temporary / "driver-manifest.json"
        manifest.write_bytes(document({
            "schema_version": "1.0", "component": "driver", "version": release, "tag": args.tag,
            "commit": commit, "platform": "windows-x64", "candidate": args.candidate,
            "provides": {"agent_api": version["agent_api"], "driver_api": version["driver_api"]},
            "adapters": ["mock", "signal-garden", "s9a5"],
            "source": source, "assets": records, "adapter_metadata": {"s9a5": adapter},
            "provenance": {"type": "github-artifact-attestation",
                           "repository": args.repository, "workflow": ".github/workflows/release.yml"},
        }))
        ready = sorted(path for path in temporary.iterdir() if path.is_file())
        sums = temporary / "SHA256SUMS"
        sums.write_text("".join(f"{digest(path)}  {path.name}\n" for path in ready),
                        encoding="utf-8", newline="\n")
        for path in [*ready, sums]:
            path.replace(args.output / path.name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=lambda s: Path(s).resolve(), required=True)
    parser.add_argument("--output", type=lambda s: Path(s).resolve(), required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--repository", default="DogDogWoW/game-client-driver")
    parser.add_argument("--candidate", action="store_true")
    pack(parser.parse_args())
