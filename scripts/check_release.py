"""Check packaged plugins without loading them and smoke-test the standalone tools."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from zipfile import ZipFile

from package_release import check_pe, digest, tool_contracts


ROOT = Path(__file__).resolve().parents[1]
EXE_FLAGS = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def check(bin_dir, example, garden_script, *, cwd):
    env = dict(os.environ, GAME_DRIVER_LOG="0")
    cli = bin_dir / "game-driverctl.exe"

    def command(*args):
        result = subprocess.run([cli, *args], check=True, capture_output=True,
                                timeout=20, env=env, cwd=cwd, creationflags=EXE_FLAGS)
        payload = json.loads(result.stdout)
        assert payload["ok"], "driver CLI reported an error"
        return payload["result"]

    version = command("version", "--json")
    expected_version = version["version"]
    assert version["dnf_contracts"] == "1.0"
    assert version["agent_api"] and "1.2" in version["agent_api"]
    assert expected_version in subprocess.check_output([cli, "--version"], text=True)
    assert command("doctor", "--json")["version"] == expected_version

    def stop(process):
        if process.poll() is None:
            process.terminate()
        process.wait(timeout=10)

    with ExitStack() as stack:
        targets = []
        for _ in range(2):
            proc = subprocess.Popen([bin_dir / "driver-mock.exe"], env=env,
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                    creationflags=EXE_FLAGS)
            stack.callback(stop, proc)
            targets.append(("--pid", str(proc.pid)))
        pipes = {rf"\\.\pipe\game-driver-{target[1]}" for target in targets}
        for _ in range(60):
            if pipes.issubset(command("sessions")["endpoints"]):
                break
            time.sleep(0.1)
        else:
            raise RuntimeError("Mock pipe did not become available")
        active, peer = targets
        assert {command(*target, "info")["driver"] for target in targets} == {"mock"}
        identities = [command(*target, "ping")["instanceId"] for target in targets]
        assert identities[0] != identities[1]
        assert [command(*target, "snapshot")["scene"] for target in targets] == ["character_select"] * 2
        command(*active, "run", str(example))
        snapshot = command(*active, "snapshot")
        assert (snapshot["scene"], snapshot["position"]["x"]) == ("town", 10)
        assert command(*peer, "snapshot")["scene"] == "character_select"
        assert [command(*target, "ping")["instanceId"] for target in targets] == identities
    print("Mock scenario, independent readback and instance isolation passed")

    result = subprocess.run(
        [sys.executable, "-B", garden_script, bin_dir / "driver-signal-garden.exe", expected_version],
        check=True, capture_output=True, timeout=40, env=env, creationflags=EXE_FLAGS,
    )
    garden = json.loads(result.stdout)
    assert garden["driver"] == "signal_garden" and garden["resumed"] and len(garden["receipts"]) == 4
    print("Signal Garden Agent API, lamp state and session recovery passed")


def stop_isolated_cli(executable):
    # The CLI keeps a session helper alive after its command process exits.
    # Match only the temporary, uniquely extracted executable.
    script = """
$ErrorActionPreference = 'Stop'
Get-Process -Name game-driverctl -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -eq $env:DRIVER_CHECK_CLI } |
    ForEach-Object { $_.Kill(); $_.WaitForExit(5000) | Out-Null }
"""
    powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    subprocess.run([powershell, "-NoProfile", "-NonInteractive", "-Command", script],
                   check=True, env=dict(os.environ, DRIVER_CHECK_CLI=str(executable)),
                   timeout=15, stdout=subprocess.DEVNULL, creationflags=EXE_FLAGS)


def check_plugins(directory):
    manifest = json.loads((directory / "driver-manifest.json").read_bytes())
    sums = (directory / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
    assets = {item["id"]: item for item in manifest["assets"]}
    for key, arch in (("s9a5", "x64"), ("s5a3", "x86")):
        asset = assets[key]
        name = f"driver-{key}-windows-{arch}.zip"
        path = directory / name
        if (asset["name"] != name or asset["size"] != path.stat().st_size
                or asset["sha256"] != digest(path) or f"{asset['sha256']}  {name}" not in sums):
            raise ValueError(f"invalid release asset: {name}")
        with ZipFile(path) as archive:
            adapter = json.loads(archive.read("adapter.json"))
            plugin = f"driver_{key}.dll"
            if (key not in manifest["adapters"] or adapter != manifest["adapter_metadata"][key]
                    or adapter["id"] != key or adapter["platform"] != f"windows-{arch}"
                    or adapter["plugin"] != plugin or not adapter["client_build"].endswith("-" + arch)
                    or [p for p in archive.namelist() if p.endswith(".dll")] != [plugin]):
                raise ValueError(f"invalid adapter metadata or contents: {name}")
            check_pe(archive.read(plugin), plugin, arch)
        print(f"{key} {arch} plugin archive, metadata and digest passed")


def from_archives(directory):
    check_plugins(directory)
    # Extract only the expected payloads into a clean installation.
    files = {
        "driver-tools-windows-x64.zip": ["game-driverctl.exe", "examples/mock-town.json",
                                          "skills/game-client-driver/SKILL.md"],
        "driver-mock-windows-x64.zip": ["driver-mock.exe"],
        "driver-signal-garden-windows-x64.zip": ["driver-signal-garden.exe", "check_agent.py"],
    }
    with tempfile.TemporaryDirectory(prefix="driver-check-", dir=directory.parent) as target:
        clean = Path(target)
        for zip_name, members in files.items():
            with ZipFile(directory / zip_name) as archive:
                for member in members:
                    archive.extract(member, clean)
        with ZipFile(directory / "driver-tools-windows-x64.zip") as archive:
            expected = tool_contracts()
            actual = [p for p in archive.namelist() if p.startswith(("contracts/", "mock-contracts/"))
                      or p == "contracts-manifest.json"]
            if sorted(actual) != sorted(expected):
                raise ValueError("Missing, duplicate or unexpected contract files")
            for name, source in expected.items():
                if archive.read(name) != source:
                    raise ValueError(f"Contract differs from source: {name}")
                archive.extract(name, clean)
        skill = (clean / "skills/game-client-driver/SKILL.md").read_bytes()
        if not skill or skill != (ROOT / "skills/game-client-driver/SKILL.md").read_bytes():
            raise ValueError("Driver Skill differs from source")
        try:
            check(clean, clean / "examples/mock-town.json", clean / "check_agent.py", cwd=clean)
        finally:
            stop_isolated_cli(clean / "game-driverctl.exe")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--dist", type=lambda s: Path(s).resolve())
    group.add_argument("--bin", type=lambda s: Path(s).resolve())
    args = parser.parse_args()
    if args.dist:
        from_archives(args.dist)
    else:
        # Raw cargo binaries use the source tree's contracts/ directory.
        check(args.bin, ROOT / "crates/game-driverctl/examples/mock-town.json",
              ROOT / "crates/driver-signal-garden/check_agent.py", cwd=ROOT)
