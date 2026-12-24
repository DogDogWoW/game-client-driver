"""Check public Agent and Rust names, contract catalogs and migration references."""

import argparse
from collections import Counter
import json
from pathlib import Path, PurePosixPath
import re


ROOT = Path(__file__).resolve().parent.parent
INDEX = "docs/接口参考/接口索引.json"
CATALOGS = {
    name: f"contracts/{name}.json" for name in (
        "character", "ui", "input", "town", "inventory", "equipment", "warehouse",
        "npc", "quest", "skill", "dungeon", "settlement", "loot", "combat", "training",
    )
} | {"fixture": "crates/driver-mock/contracts/fixture.json"}
S5A3_KEYS = {
    ("query", "character.current", "1.0"), ("query", "character.roster", "1.1"),
    ("query", "inventory.window_state", "1.0"), ("query", "ui.panel_state", "1.0"),
    ("action", "character.select", "1.2"), ("action", "ui.set_panel_open", "1.0"),
    ("action", "ui.click", "1.0"), ("action", "ui.close_client", "1.0"),
}
VERSION = r"[0-9]+\.[0-9]+"
NAME = r"[a-z][a-z0-9_]*(?:\.[a-z0-9_]+)*"


def text(path):
    return (ROOT / path).read_text(encoding="utf-8")


def section(body, start, end):
    return body.split(start, 1)[1].split(end, 1)[0]


def listed(check, names, documents):
    body = "\n".join(text(path) for path in documents)
    missing = sorted(set(names) - set(re.findall(r"`([a-zA-Z0-9._/-]+)`", body)))
    if not names or missing:
        raise ValueError(f"{check}: empty source or missing reference: {', '.join(missing)}")
    print(f"{check}: {len(set(names))}")


def unique_object(pairs):
    obj = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError(f"duplicate JSON member {key}")
        obj[key] = value
    return obj


def read_catalogs(index, read, files):
    """Use the same declared paths and validation for worktree and Git exports."""
    if index["catalogs"] != CATALOGS or set(files) != set(CATALOGS.values()):
        raise ValueError("catalog paths must match the published DNF domains and separate Mock fixture")
    definitions = {}
    for module, path in sorted(CATALOGS.items()):
        catalog = json.loads(read(path), object_pairs_hook=unique_object)
        if type(catalog.get("schemaVersion")) is not int or catalog["schemaVersion"] != 1 or not catalog.get("contracts"):
            raise ValueError(f"{path}: empty or incompatible contract catalog")
        for row in catalog["contracts"]:
            key = (row["type"], row["id"], row["contractVersion"])
            if (row["module"] != module or key in definitions or key[0] not in {"action", "query", "event"}
                    or not re.fullmatch(NAME, key[1]) or not re.fullmatch(VERSION, key[2])
                    or (module == "fixture") != key[1].startswith("fixture.")):
                raise ValueError(f"{path}: invalid or duplicate key {key}")
            if {"implementation", "assembly", "binding", "scopes", "scopeConflicts", "diagnostic",
                    "scenes", "reason", "evidence", "recovery", "agentApi"} & row.keys():
                raise ValueError(f"{path}: instance fields in static contract {key}")
            if {"sourceIntervalMs", "scopePolicy", "deferred", "cancellable", "holdsInput"} & row.get("options", {}).keys():
                raise ValueError(f"{path}: instance options in static contract {key}")
            if not row.get("description") or not isinstance(row["params"], dict):
                raise ValueError(f"{path}: missing description or parameter schema for {key}")
            if module == "fixture" and (row["params"].get("additionalProperties") is not False or
                                        {"step", "op", "action", "operation"} & row["params"]["properties"].keys()):
                raise ValueError(f"{path}: open or mixed fixture parameters for {key}")
            definitions[key] = row
    for key, row in definitions.items():
        for dep in row.get("requires", []):
            if set(dep) != {"type", "id", "contractVersion"}:
                raise ValueError(f"{key}: invalid dependency key")
            required = (dep["type"], dep["id"], dep["contractVersion"])
            if required not in definitions or (row["module"] != "fixture" and definitions[required]["module"] == "fixture"):
                raise ValueError(f"{key}: missing or out-of-scope dependency {required}")
        if "effect" in row:
            effect = row["effect"]
            query = {"type": "query", "id": effect["query"], "contractVersion": effect["contractVersion"]}
            if key[0] != "action" or query not in row.get("requires", []):
                raise ValueError(f"{key}: undeclared effect query")
            for event in effect.get("events", []):
                observed = ("event", event["id"], event["contractVersion"])
                if observed not in definitions or (row["module"] != "fixture" and definitions[observed]["module"] == "fixture"):
                    raise ValueError(f"{key}: unknown or out-of-scope observation event {observed}")
    return definitions


def contract_table(path, sections, definitions, expected):
    body = text(path)
    entries = []
    for kind, title in sections:
        table = section(body, f"\n## {title}\n", "\n## ")
        entries.extend((kind, name, version) for name, version in
                       re.findall(rf"^\| `({NAME})` \| ({VERSION}) \|", table, re.M))
    if (len(entries) != len(set(entries)) or set(entries) != expected
            or not expected <= definitions.keys()):
        raise ValueError(f"{path}: duplicate or mismatched contract rows {sorted(set(entries) ^ expected)}")
    print(f"{path}: {len(entries)}")


def s9a5_keys(definitions):
    inventory = json.loads(text("crates/driver-s9a5/tests/coverage.json"), object_pairs_hook=unique_object)
    if len(inventory["actions"]) != 11 or len(inventory["extensions"]) != 42 or set(inventory["panels"]) != {
        "inventory", "equipment", "avatar"
    }:
        raise ValueError("S9A5 migration inventory is incomplete")
    if [key for key, value in inventory["extensions"].items() if value == "retired"] != ["town_travel"]:
        raise ValueError("S9A5 fixed route must remain retired")
    keys = set()
    for token in " ".join([*inventory["actions"].values(), *inventory["extensions"].values(),
                           inventory["additional"]]).split():
        if token in {"action.status", "stop_action", "retired"}:
            continue
        name, _, version = token.lstrip("?").partition("@")
        key = ("query" if token.startswith("?") else "action", name, version or "1.0")
        if key not in definitions or definitions[key]["module"] == "fixture":
            raise ValueError(f"undeclared S9A5 contract {key}")
        keys.add(key)
    return keys


def check_public_names(documents):
    runtime = text("crates/automation-runtime/src/lib.rs")
    methods = " ".join([
        section(runtime, "    fn request(", '            _ => Err(error("UNKNOWN_METHOD"'),
        section(runtime, "let reply = match request.method.as_str()", "let session_id = match"),
    ])
    arms = re.findall(r'("[a-z._]+"(?:\s*\|\s*"[a-z._]+")*)(?:\s+if [^\r\n]*?)?\s*=>', methods)
    listed("Agent methods and aliases", [name for head in arms for name in re.findall(r'"([^"]+)"', head)],
           [documents[f"common/{name}"] for name in ("session", "reads", "events", "actions")])
    listed("CLI entry points", ["version", "doctor", "sessions", "start", "run", "watch", "close", "wait.state", "biz"],
           [documents["common/cli"]])
    rust = section(text("crates/driver-api/src/lib.rs"), "pub trait DriverV1", "\n}")
    listed("Rust DriverV1 methods", re.findall(r"^    fn ([a-z_]+)", rust, re.M), [documents["common/rust"]])
    for path, pattern, indexes in (
        ("crates/driver-dnf-core/src/registry.rs", r'\bconst (?:DESCRIBE|QUERY): &str = "([^"]+)"', ("dnf/actions",)),
        ("crates/driver-signal-garden/src/main.rs", r'\bconst SET_LAMP: &str = "([^"]+)"', ("testing/signal-garden",)),
    ):
        listed(path, re.findall(pattern, text(path)), [documents[index] for index in indexes])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", choices=("s9a5", "s5a3", "common"), default="s9a5")
    driver = parser.parse_args().driver
    index = json.loads(text(INDEX), object_pairs_hook=unique_object)
    docs = index["documents"]
    sources = [p.relative_to(ROOT).as_posix() for folder in ("contracts", "crates/driver-mock/contracts")
               for p in (ROOT / folder).rglob("*.json")]
    try:
        definitions = read_catalogs(index, text, sources)
        totals = Counter(key[0] for key in definitions if definitions[key]["module"] != "fixture")
        print(f"Business catalog: {dict(sorted(totals.items()))}")
        listed("Public domain files", [PurePosixPath(path).name for module, path in CATALOGS.items() if module != "fixture"],
               [docs["dnf/actions"]])
        check_public_names(docs)
        fixture = {key for key, row in definitions.items() if row["module"] == "fixture"}
        contract_table(docs["testing/mock"], [("query", "测试查询"), ("action", "测试动作")], definitions, fixture)
        if driver == "s9a5":
            contract_table(docs["s9a5/client"], [("query", "查询"), ("action", "常规动作"),
                           ("action", "隔离调试动作")], definitions, s9a5_keys(definitions))
        if driver == "s5a3":
            contract_table(docs["s5a3/client"], [("query", "查询"), ("action", "动作")], definitions, S5A3_KEYS)
    except (KeyError, OSError, TypeError, ValueError) as exc:
        parser.exit(1, f"{exc}\n")


if __name__ == "__main__":
    main()
