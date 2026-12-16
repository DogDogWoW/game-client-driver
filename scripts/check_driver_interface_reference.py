"""Check the public interface names and action fields against the tracked knowledge reference."""

import argparse
import json
from pathlib import Path
import re


ROOT = Path(__file__).resolve().parent.parent
INDEX = ROOT / "docs/接口参考/接口索引.json"
DOCUMENTS = json.loads(INDEX.read_text(encoding="utf-8"))["documents"]
RUNTIME = ROOT / "crates/automation-runtime/src/lib.rs"
S9 = ROOT / "crates/driver-s9a5/src"
MOCK = ROOT / "crates/driver-mock/src"


def text(path):
    return path.read_text(encoding="utf-8")


def section(body, start, end):
    return body.split(start, 1)[1].split(end, 1)[0]


def constant(path, name):
    return re.search(rf'\bconst {name}: &str = "([^"]+)"', text(path))[1]


def listed(check, names, documents):
    body = "\n".join(text(ROOT / DOCUMENTS[name]) for name in documents)
    missing = sorted(set(names) - set(re.findall(r"`([a-zA-Z0-9._/-]+)`", body)))
    if missing:
        raise SystemExit(f"{check} missing from the knowledge reference: {', '.join(missing)}")
    print(f"{check}: {len(set(names))}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", choices=("s9a5", "s5a3", "common"), default="s9a5")
    driver = parser.parse_args().driver
    runtime = text(RUNTIME)
    methods = " ".join([
        section(runtime, "    fn request(", '            _ => Err(error("UNKNOWN_METHOD"'),
        section(runtime, "let reply = match request.method.as_str()", "let session_id = match"),
    ])
    arms = re.findall(r'(("[a-z._]+"(?:\s*\|\s*"[a-z._]+")*)(?:\s+if [^\r\n]*?)?\s*=>)', methods)
    listed("Agent methods and aliases", [name for _, head in arms for name in re.findall(r'"([^"]+)"', head)],
           ["common/session", "common/reads", "common/events", "common/actions"])
    listed("CLI entry points", ["sessions", "start", "run", "watch", "close", "wait.state"], ["common/cli"])
    model = text(ROOT / "crates/driver-dnf/src/model.rs")
    actions = section(model, "pub enum Action {", "\n}")
    rows = dict(re.findall(r"^\| `(\w+)` \| ([^|]*)\|", text(ROOT / DOCUMENTS["dnf/actions"]), re.M))
    variants = re.findall(r"^    ([A-Z]\w*)(?: \{(.*?)\})?,", actions, re.M | re.S)
    if not variants or len(variants) != len(re.findall(r"^    [A-Z]", actions, re.M)):
        raise SystemExit("Could not parse all Action variants")
    print(f"DNF action variants and fields: {len(variants)}")
    for variant, body in variants:
        kind = re.sub(r"(?<!^)(?=[A-Z])", "_", variant).lower()
        # Action uses snake_case tags and camelCase fields on the wire.
        fields = {re.sub(r"_([a-z])", lambda m: m[1].upper(), field)
                  for field in re.findall(r"^        (\w+):", body, re.M)}
        missing = fields - set(re.findall(r"\w+", rows.get(kind, "")))
        if kind not in rows or missing:
            raise SystemExit(f"Missing action or parameters: {kind} {sorted(missing)}")
    rust = section(text(ROOT / "crates/driver-api/src/lib.rs"), "pub trait DriverV1", "\n}")
    listed("Rust DriverV1 methods", re.findall(r"^    fn ([a-z_]+)", rust, re.M), ["common/rust"])
    xui = constant(ROOT / "crates/driver-dnf/src/lib.rs", "XUI_SNAPSHOT_V1")
    if driver == "s9a5":
        names = {name for path in S9.rglob("*.rs")
                 for name in re.findall(r'"(s9a5\.[a-z0-9_]+)"', text(path))}
        if not names:
            raise SystemExit("Missing driver extension declarations")
        listed("S9A5 extension names", names, ["s9a5/client"])
    if driver == "s5a3":
        s5 = ROOT / "crates/driver-s5a3/src/driver.rs"
        listed("S5A3 extensions", [constant(s5, n) for n in ("INVENTORY_STATE", "CHARACTER_ROSTER")],
               ["s5a3/client"])
    mock = re.findall(r'name: "(mock\.[a-z_]+)"', text(MOCK / "lib.rs"))
    mock += [xui, constant(MOCK / "lib.rs", "DUNGEON_MAP_READ"), constant(MOCK / "lib.rs", "ALT_STATE"),
             constant(MOCK / "enemies.rs", "READ"), constant(MOCK / "enemies.rs", "UPDATE")]
    listed("Mock extensions", mock, ["testing/mock"])
    signal = ROOT / "crates/driver-signal-garden/src/main.rs"
    listed("Signal Garden action", [constant(signal, "SET_LAMP")], ["testing/signal-garden"])


if __name__ == "__main__":
    main()
