"""Export the Driver's authority docs and source evidence from one Git commit."""

import argparse
import hashlib
import json
from posixpath import dirname, join, normpath
from pathlib import Path
import re
import subprocess

from check_driver_interface_reference import read_catalogs, unique_object


ROOT = Path(__file__).resolve().parent.parent
DOC = "docs/接口参考/驱动协议.md"
API = "crates/driver-api/src/lib.rs"
RUNTIME = "crates/automation-runtime/src/lib.rs"
FIXTURE = "crates/automation-runtime/tests/generic_transport.rs"
CLI = "docs/使用指南/命令行工具.md"
ARCHITECTURE = "docs/架构设计/分层规范.md"
EVIDENCE = "scripts/export_operation_evidence.py"
GARDEN = "docs/使用指南/信号花园.md"
PROTOCOL_SCOPE = ">=1.2.0 <1.3.0"
CLI_SOURCE = "crates/game-driverctl/src"
REGISTRY = "crates/driver-dnf-core/src/registry.rs"
S9 = "crates/driver-s9a5/src"
S5 = "crates/driver-s5a3/src/driver.rs"
MOCK = "crates/driver-mock/src"
INTERFACE_INDEX = "docs/接口参考/接口索引.json"
INTERFACES = (
    ("common/session", "握手、恢复、身份及扩展的 JSON Lines 合同。", ["Driver 会话握手", "session.open", "session.resume", "info", "logging.get", "logging.set"], (API, RUNTIME)),
    ("common/reads", "状态、控件、面板的查询、分页、投影和等待。", ["Driver 读取接口", "state.read", "ui.read.batch", "panel.read", "panels.read"], (API, RUNTIME, CLI)),
    ("common/events", "事件筛选、游标回放、顺序等待和中断处理。", ["Driver 事件订阅", "events.subscribe", "events.recent", "watch", "CURSOR_EXPIRED"], (RUNTIME, f"{CLI_SOURCE}/session.rs")),
    ("common/actions", "动作方法、幂等、取消、替换与独立结果观察。", ["Driver 动作回执", "act", "action.status", "supersedesActionId", "stop_action"], (RUNTIME, f"{CLI_SOURCE}/session.rs")),
    ("common/cli", "Windows CLI 发现、命令透传、脚本、静默启动和正常退出。", ["game-driverctl", "Driver CLI 使用", "game-driverctl start", "wait.state"], (CLI, f"{CLI_SOURCE}/main.rs", f"{CLI_SOURCE}/scenario.rs", f"{CLI_SOURCE}/session.rs")),
    ("common/rust", "DriverV1 适配器及传输运行时公开函数。", ["DriverV1", "DriverRuntime", "serve_connection"], (API, RUNTIME)),
    ("dnf/actions", "DNF 业务契约的实例发现、参数校验、调用与结果核对。", ["DNF 业务契约", "dnf.contracts", "dnf.query", "biz capabilities"], (REGISTRY, f"{CLI_SOURCE}/biz/mod.rs")),
    ("s9a5/client", "雾神版本业务契约与旧意图迁移。以实例协商为准。", ["雾神版本 Driver 接口"], (f"{S9}/modules.rs", "crates/driver-s9a5/tests/coverage.json", "docs/版本适配/S9A5/读回约定.md")),
    ("s5a3/client", "轻装上阵版本的业务契约与原生保护。以实际装配为准。", ["轻装上阵版本 Driver 接口", "S5A3 Driver 接口"], (S5, "crates/driver-s5a3/src/modules.rs")),
    ("testing/mock", "Mock 和备用 Mock 的业务契约与模拟数据准备。", ["Mock Driver 接口", "fixture.select_character", "fixture.navigation", "fixture.update_room_enemy"], (f"{MOCK}/lib.rs", "crates/driver-mock/contracts/fixture.json")),
    ("testing/signal-garden", "本机 TCP 连接、独立状态与开关灯动作。", ["Signal Garden Driver", "signal_garden.set_lamp", "loopback-tcp"], ("crates/driver-signal-garden/src/main.rs", GARDEN)),
)
UNITS = (
    ("protocol", "driver.protocol.agent_api", 2, "protocol", "Driver Agent API", "会话协商、请求回执及公开载荷。", (API, RUNTIME)),
    ("actions", "driver.protocol.actions", 2, "protocol", "Driver 动作", "动作 ID、异步调度、取消及回执语义。", (RUNTIME,)),
    ("event_recovery", "driver.protocol.event_recovery", 2, "protocol", "Driver 事件与恢复", "订阅、游标重放及过期恢复。", (RUNTIME, FIXTURE)),
    ("lifecycle", "driver.protocol.lifecycle", 2, "protocol", "Driver 实例生命周期", "实例、版本身份、会话归属及传输接入。", (API, RUNTIME, FIXTURE)),
    ("usage", "driver.protocol.usage", 2, "protocol", "Driver CLI 使用", "发现、选择、构建及定向验收。", (CLI,)),
    ("architecture", "driver.architecture.overview", 1, "architecture", "Driver 分层与后端", "Core、版本适配、传输接入及独立使用。", (ARCHITECTURE, API, FIXTURE, GARDEN)),
    ("capabilities", "driver.api.capabilities", 1, "api", "Driver 能力与公开原语", "按实例发现可用的基础读写与高层操作。", (API, RUNTIME, CLI)),
    ("debugging", "driver.debugging.operation_evidence", 1, "debugging", "Driver 操作证据", "归档操作生命周期与去重回执的脱敏证据。", (EVIDENCE, RUNTIME)),
)


def git(*args):
    return subprocess.check_output(["git", "-C", str(ROOT), *args])


def encode_yaml(value):
    # JSON is a YAML 1.2 serialization and avoids external CLI dependencies.
    return (json.dumps(value, indent=2, ensure_ascii=False) + "\n").encode()


def excerpt(text, source):
    """Keep repository locations readable after moving excerpts to the package."""
    def describe(match):
        target = normpath(join(dirname(source), match[2]))
        return f"{match[1]} ({target})"

    return re.sub(r"\[([^\]\n]+)\]\(((?![a-zA-Z][a-zA-Z0-9+.-]*:|[/#])[^)\n]+)\)", describe, text).encode()


def export_interfaces(commit, revision, files, contents, driver, documents):
    digests = {}
    for module, summary, aliases, evidence in INTERFACES:
        group = module.split("/")[0]
        if group in {"s5a3", "s9a5"} and group != driver:
            continue
        doc = documents[module]
        body = git("cat-file", "blob", f"{commit}:{doc}")
        markdown = body.decode()
        title = markdown.splitlines()[0].removeprefix("# ")
        name_cells = re.findall(r"^\| (.*?) \|", markdown.split("\n## 原主线入口", 1)[0], re.M)
        names = re.findall(r"`([a-z][a-z0-9._/-]*)`", "\n".join(name_cells))
        content_path = f"content/interfaces/{module}.md"
        unit_path = f"units/interfaces/{module}.yaml"
        identifier = "driver.interfaces." + module.replace("/", ".").replace("-", "_")
        scope = {"domains": ["driver"], "protocol_versions": [PROTOCOL_SCOPE]}
        if group in {"dnf", "s5a3", "s9a5"}:
            scope["game_ids"] = ["dnf"]
        if group in {"s5a3", "s9a5"}:
            scope["game_versions"] = [group.upper()]
        refs = []
        for path in (doc, *evidence):
            if path not in digests:
                data = body if path == doc else git("cat-file", "blob", f"{commit}:{path}")
                digests[path] = hashlib.sha256(data).hexdigest()
            refs.append({"repository": "game-client-driver", "commit": commit, "path": path,
                         "content_hash": digests[path], "type": "documentation" if path.endswith(".md") else "source"})
        files[content_path] = excerpt(markdown, doc)
        files[unit_path] = encode_yaml({
            "schema_version": "1.0", "id": identifier, "revision": revision, "type": "api",
            "title": title, "summary": summary, "aliases": list(dict.fromkeys([*aliases, *names])), "scope": scope,
            "content": {"format": "markdown", "path": content_path},
            "activation": {"triggers": [], "default_projection": "operational",
                           "projections": ["summary", "operational", "detailed", "source"]},
            "governance": {"status": "candidate" if group == "s5a3" else "verified",
                           "confidence": "unknown" if group == "s5a3" else "supported", "source_refs": refs},
        })
        contents.append({"path": unit_path, "knowledge_ids": [identifier]})


def export_catalogs(commit, revision, files, contents, index):
    def read(path):
        if path not in files:
            files[path] = git("cat-file", "blob", f"{commit}:{path}")
        return files[path]

    paths = git("ls-tree", "-r", "--name-only", "-z", commit, "--",
                "contracts", "crates/driver-mock/contracts").decode().split("\0")
    definitions = read_catalogs(index, read, [path for path in paths if path.endswith(".json")])
    for module, source in sorted(index["catalogs"].items()):
        if module == "fixture":
            continue  # Fixture has a separate, Mock-only interface unit.
        rows = [row for key, row in sorted(definitions.items()) if row["module"] == module]
        title = f"DNF 业务契约 · {module}"
        summary = "静态契约目录。能力、版本、范围和证据以目标实例协商为准。"
        lines = [f"# {title}", "", summary, "", f"权威定义位于 {source}。先读取 `dnf.contracts`。",
                 "", "| 类型 | 标识 | 版本 | 参数 | 用途 |", "| --- | --- | --- | --- | --- |"]
        for row in rows:
            params = row["params"]
            required = set(params.get("required", []))
            fields = "、".join(f"`{name}`" + ("" if name in required else "?")
                              for name in sorted(params.get("properties", {}))) or "`{}`"
            description = " ".join(row["description"].split()).replace("|", "\\|")
            lines.append(f"| {row['type']} | `{row['id']}` | {row['contractVersion']} | {fields} | {description} |")
        identifier = f"driver.interfaces.dnf.{module}"
        unit_path = f"units/interfaces/dnf/{module}.yaml"
        content_path = f"content/interfaces/dnf/{module}.md"
        files[content_path] = ("\n".join(lines) + "\n").encode()
        files[unit_path] = encode_yaml({
            "schema_version": "1.0", "id": identifier, "revision": revision, "type": "api",
            "title": title, "summary": summary, "aliases": sorted({row["id"] for row in rows}),
            "scope": {"domains": ["driver"], "game_ids": ["dnf"], "protocol_versions": [PROTOCOL_SCOPE]},
            "content": {"format": "markdown", "path": content_path},
            "activation": {"triggers": [], "default_projection": "operational",
                           "projections": ["summary", "operational", "detailed", "source"]},
            "governance": {"status": "verified", "confidence": "supported", "source_refs": [
                {"repository": "game-client-driver", "commit": commit, "path": source,
                 "content_hash": hashlib.sha256(read(source)).hexdigest(), "type": "source"}
            ]},
        })
        contents.append({"path": unit_path, "knowledge_ids": [identifier]})


def export(commit, version, output, driver="s9a5"):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?", version):
        raise ValueError("expected a semantic package version")
    commit = git("rev-parse", "--verify", "--end-of-options", commit + "^{commit}").decode().strip()
    index = json.loads(git("cat-file", "blob", f"{commit}:{INTERFACE_INDEX}"), object_pairs_hook=unique_object)
    interface_revision = index["revision"]
    snapshots = {
        path: git("cat-file", "blob", f"{commit}:{path}")
        for path in sorted({DOC, *(path for unit in UNITS for path in unit[-1])})
    }
    sections = dict(
        re.findall(r"^## (\w+)\n(.*?)(?=^## |\Z)", snapshots[DOC].decode(), re.M | re.S)
    )
    files = dict(snapshots)
    contents = []
    for section, unit_id, revision, kind, title, summary, evidence in UNITS:
        suffix = unit_id.rsplit(".", 1)[-1]
        unit_path = f"units/{suffix}.yaml"
        body = f"content/{suffix}.md"
        files[body] = excerpt(f"# {title}\n\n" + sections[section].strip() + "\n", DOC)
        files[unit_path] = encode_yaml({
            "schema_version": "1.0",
            "id": unit_id,
            "revision": revision + interface_revision,
            "type": kind,
            "title": title,
            "scope": {"domains": ["driver"], "protocol_versions": [PROTOCOL_SCOPE]},
            "summary": summary,
            "content": {"format": "markdown", "path": body},
            "relations": {key: [] for key in ("depends_on", "related_to", "conflicts_with", "supersedes")},
            "activation": {"triggers": [], "default_projection": "operational",
                           "projections": ["summary", "operational", "detailed", "source"]},
            "governance": {"status": "verified", "confidence": "verified", "source_refs": [
                {"repository": "game-client-driver", "commit": commit, "path": path,
                 "content_hash": hashlib.sha256(snapshots[path]).hexdigest()}
                for path in (DOC, *evidence)
            ]},
        })
        contents.append({"path": unit_path, "knowledge_ids": [unit_id]})
    export_interfaces(commit, interface_revision, files, contents, driver, index["documents"])
    export_catalogs(commit, interface_revision, files, contents, index)
    files["manifest.yaml"] = encode_yaml({
        "schema_version": "1.0",
        "package": {"id": "driver.core", "name": "Game Client Driver", "kind": "driver", "version": version},
        "source": {"repository": "game-client-driver", "commit": commit},
        "compatibility": {"protocol_versions": [PROTOCOL_SCOPE]},
        "publishing": {"format_version": "1"},
        "contents": contents,
        "dependencies": {"packages": []},
    })
    output.mkdir(parents=True, exist_ok=True)
    if any(output.iterdir()):
        raise ValueError(f"expected an empty output directory: {output}")
    for name, data in files.items():
        target = output / name
        target.parent.mkdir(parents=True, exist_ok=True)
        with target.open("xb") as stream:
            stream.write(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--driver", choices=("s9a5", "s5a3", "common"), default="s9a5")
    args = parser.parse_args()
    try:
        export(args.commit, args.version, args.output, args.driver)
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
