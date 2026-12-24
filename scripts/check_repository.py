"""Offline source hygiene checks. Never print a matched secret."""
import argparse
import json
import re
import sys
import tomllib
from pathlib import Path
from urllib.parse import unquote

from check_driver_interface_reference import CATALOGS, unique_object

ROOT = Path(__file__).resolve().parents[1]
BANNED = set(".exe .dll .pdb .zip .7z .log .jsonl .dmp .pvf .npk .pem .pfx .key .p12 .sqlite .sqlite3 .db .bak .pcap .bin .pyc .whl .tar .gz".split())
SECRET = re.compile(r"(?i)-----BEGIN (?:[A-Z0-9 ]+)?PRIVATE KEY-----|\b(?:gh[pousr]_|github_pat_|sk-)[\w-]{20,}|://[^\s/:]+:[^@\s/]+@")
PATH = re.compile(r"(?i)(?<![\w])[a-z]:[\\/]+[\w.]|/(?:home|Users)/[^/\s]+/|(?:chatgpt|codex)://threads/|chatgpt\.com/c/")
MAIL = re.compile(r"[\w.+-]{1,70}@[\w.-]+\.[a-zA-Z]{2,12}\b")
RETIRED = re.compile(r"(?i)s(?:4a(?:12|21)|5a9|8a7e)\b|v(?:24|45|50)|(?<![a-z0-9])v[1-9]\d+")
CLIENT_BUILD = re.compile(r"(?i)(?<!\d)\d+(?:\.\d+){3}(?:-x(?:86|64))?(?!\d)")
BUILD_FIELDS = {
    "crates/driver-s9a5/src/lib.rs": r'pub\(crate\) const CLIENT_BUILD: &str = "\d+(?:\.\d+){3}-x64";',
    "crates/driver-s5a3/src/driver.rs": r'build: "\d+(?:\.\d+){3}-x86"\.into\(\),',
}
SKIP = {".git", "target", ".venv", "__pycache__", "build", "dist", ".pytest_cache"}
DOC_INDEX = "docs/接口参考/接口索引.json"
ROOT_FILES = ("skills/game-client-driver/SKILL.md", "README.md", "AGENTS.md", "LICENSE", "CONTRIBUTING.md", "SECURITY.md", "THIRD_PARTY_NOTICES.md")
issues = []


def fail(name, why):
    issues.append(f"{name}: {why}")


def examine(name, text):
    path = Path(name)
    parts = {part.lower() for part in path.parts}
    if (path.suffix.lower() in BANNED or path.name.lower().startswith(".env")
            or path.name.lower() in {"machine.json", "session.json", "runtime.toml", "principals.json"}
            or name.endswith(".local.toml") or parts & {"logs", "credentials", "captures", ".ssh"}):
        fail(name, "本机文件或未登记材料")
    if "\0" in text:
        fail(name, "二进制数据")
    if name.startswith("docs/") and not re.search(r"[\u4e00-\u9fff]", path.stem):
        fail(name, "文档文件名须使用中文")
    if path.suffix.lower() == ".md" and not name.startswith("docs/") and name not in ROOT_FILES:
        fail(name, "使用和设计文档统一放在 docs 下")
    if name != "LICENSE":
        for rule, why in [(PATH, "本机路径或会话链接"), (SECRET, "疑似凭据"), (RETIRED, "已移除版本")]:
            if rule.search(name + "\n" + text):
                fail(name, why)
        if any(not re.search(r"(?i)@(example\.(?:com|org|net)|[^@]+\.invalid)$", m[0]) for m in MAIL.finditer(text)):
            fail(name, "请复核邮箱")
    # Only the compatibility fields may advertise a concrete build.
    source = text
    if name in BUILD_FIELDS:
        source = re.sub(r"(?m)^[ \t]*" + BUILD_FIELDS[name] + "$", "", text, count=1)
    if any(m[0] != "127.0.0.1" for m in CLIENT_BUILD.finditer(name + "\n" + source)):
        fail(name, "四段构建号或网络地址，请核对兼容性字段并在示例中使用占位符")
    if name.endswith((".json", ".toml", ".lock")) and not name.endswith("requirements.lock"):
        try:
            if name.endswith(".json"):
                doc = json.loads(text, object_pairs_hook=unique_object)
                if name == DOC_INDEX:
                    documents = doc.get("documents") if isinstance(doc, dict) else None
                    if not isinstance(documents, dict) or not documents or type(doc.get("revision")) is not int or doc["revision"] < 1:
                        fail(name, "缺少有效的接口路径映射或修订号")
                    else:
                        for key, target in documents.items():
                            if not (isinstance(target, str) and target.startswith("docs/") and target.endswith(".md")
                                    and (ROOT / target).resolve().is_relative_to(ROOT / "docs") and (ROOT / target).is_file()):
                                fail(name, "无效的接口路径 " + key)
                    if not isinstance(doc, dict) or doc.get("catalogs") != CATALOGS:
                        fail(name, "缺少有效的业务契约路径映射")
                    for target in CATALOGS.values():
                        if not (ROOT / target).is_file():
                            fail(name, "缺少业务契约 " + target)
                if "/examples/" in name and isinstance(doc, dict):
                    for step in doc.get("steps", []):
                        if isinstance(step, dict) and "include" in step and not (ROOT / path.parent / step["include"]).is_file():
                            fail(name, "场景引用不存在")
            else:
                tomllib.loads(text)
        except ValueError as exc:
            fail(name, "无法解析配置 " + str(getattr(exc, "lineno", "")))
    if name.endswith(".md"):
        body = re.sub(r"```.*?```|`[^`\n]*`", "", text, flags=re.S)
        for target in re.findall(r"\[[^\]\n]*\]\(([^)\n]+)\)", body):
            if target.startswith(("http://", "https://")):
                continue
            url, _, fragment = unquote(target).partition("#")
            dest = (ROOT / path.parent / url).resolve() if url else ROOT / path
            if not dest.is_relative_to(ROOT) or not dest.exists():
                fail(name, "失效或越界的文档链接 " + url)
            elif fragment and dest.suffix == ".md":
                headers = re.findall(r"^#+\s+(.+)$", dest.read_text(encoding="utf-8"), re.M)
                if fragment.lower() not in {re.sub(r"[^\w -]", "", h.lower()).replace(" ", "-") for h in headers}:
                    fail(name, "失效的标题锚点 " + fragment)


def sources():
    import os
    import subprocess
    if (ROOT / ".git").exists():
        # Also inspect tracked files that now match ignore rules.
        git = ["git", "-C", str(ROOT), "ls-files", "-z"]
        data = subprocess.check_output([*git, "--cached", "--others", "--exclude-standard"])
        deleted = set(subprocess.check_output([*git, "--deleted"]).decode().split("\0"))
        yield from (ROOT / p for p in dict.fromkeys(data.decode().split("\0")) if p and p not in deleted)
        return
    for base, folders, files in os.walk(ROOT):
        folders[:] = [n for n in folders if n not in SKIP]
        for f in folders + files:
            p = Path(base) / f
            if p.is_file() or p.is_symlink():
                yield p


def architecture():
    crates = {p.parent.name: tomllib.loads(p.read_text(encoding="utf-8")) for p in (ROOT/"crates").glob("*/Cargo.toml")}
    allowed = {
        "automation-core": set(),
        "driver-api": {"automation-core"},
        "automation-runtime": {"driver-api"},
        "driver-contract": set(),
        "driver-dnf-core": {"driver-api", "driver-contract"},
        "game-driverctl": {"quiet-launch", "automation-core", "driver-api", "driver-contract"},
        "client-log-watch": {"driver-api"},
        "dnf-actor-sample": set(),
        "dnf-input": set(),
        "dnf-native": {"driver-api", "client-log-watch"},
        "dnf-skill": {"driver-api", "driver-dnf-core"},
        "dnf-views": set(),
        "quiet-launch": set(),
        "quiet-audio": set(),
        "driver-mock": {"driver-api", "driver-dnf-core", "automation-runtime", "dnf-native"},
        "driver-signal-garden": {"driver-api", "automation-runtime"},
        "driver-s5a3": {"driver-api", "driver-dnf-core", "automation-runtime", "dnf-views",
                        "quiet-launch", "quiet-audio"},
        "driver-s9a5": {"driver-api", "driver-dnf-core", "automation-runtime", "dnf-views",
                        "dnf-actor-sample", "dnf-input", "dnf-native", "dnf-skill",
                        "quiet-launch", "quiet-audio"},
    }
    if crates.keys() != allowed.keys():
        fail("crates", "组件清单不符 " + ", ".join(sorted(crates.keys() ^ allowed.keys())))
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    if (ROOT / "crates/driver-dnf").exists() or any(path.endswith("/driver-dnf") for path in workspace["members"]) or any(
        package["name"] == "driver-dnf" for package in lock
    ):
        fail("crates", "旧领域聚合包仍在工作区或锁文件中")
    platform_deps = {
        "driver-s5a3": ('cfg(all(windows, target_arch = "x86"))',
                        {"automation-runtime", "quiet-audio", "quiet-launch"}),
        "driver-s9a5": ('cfg(all(windows, target_arch = "x86_64"))', allowed["driver-s9a5"]),
        "dnf-native": ("cfg(windows)", {"client-log-watch"}),
    }
    for name, cfg in crates.items():
        sections = {None: cfg, **cfg.get("target", {})}
        deps = set()
        for target, block in sections.items():
            for table in ("dependencies", "build-dependencies", "dev-dependencies"):
                for dep, spec in block.get(table, {}).items():
                    if isinstance(spec, dict) and spec.get("workspace"):
                        spec = workspace["dependencies"][dep]
                    if isinstance(spec, dict):
                        dep = spec.get("package") or Path(spec.get("path", dep)).name
                    deps.add(dep)
                    if name in platform_deps:
                        expected_target, expected_deps = platform_deps[name]
                        if dep in expected_deps and (target != expected_target or table != "dependencies"):
                            fail(name, f"{dep} 必须使用 {expected_target} 运行依赖")
        if name in allowed and (deps & (crates.keys() | {"driver-dnf"})) != allowed[name]:
            fail(name, "仓内依赖不符 " + ", ".join(sorted(((deps & crates.keys()) ^ allowed[name]) | (deps & {"driver-dnf"}))))
        if name not in {"driver-s9a5", "driver-s5a3", "driver-mock", "driver-signal-garden"}:
            for p in (ROOT/"crates"/name/"src").rglob("*.rs"):
                # Cargo omits these standalone test functions from production builds.
                production = re.sub(r"^#\[test\]\s*fn\s.*?^\}", "", p.read_text(encoding="utf-8"), flags=re.M | re.S)
                if re.search(r"(?i)\bs\d+a\d+[a-z]?\b|driver_s\d+a\d+|\b(?:driver_dnf|DnfAdapter|DnfDriver)\b",
                             production):
                    fail(p.relative_to(ROOT).as_posix(), "公共层含具体版本或旧领域聚合包")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--architecture", action="store_true")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        cases = [
            ("README.md", "example" + "@" + "mail.test"),
            ("README.md", "Z" + ":/sample/config"),
            ("x.py", "sk-" + "x" * 24),
            ("README.md", ".".join(("99", "1", "2", "3"))),
            ("machine.json", "{}"),
        ]
        for name, text in cases:
            examine(name, text)
            if not issues:
                sys.exit("未拦截反例 " + name)
            issues.clear()
        print(f"{len(cases)} 项模拟违规均已拦截")
        return
    if args.architecture:
        architecture()
    else:
        for name in (*ROOT_FILES, DOC_INDEX, "docs/文档导航.md"):
            if not (ROOT / name).is_file():
                fail(name, "缺少交付文件")
        count = 0
        for p in sources():
            name = p.relative_to(ROOT).as_posix()
            count += 1
            if not p.is_file() or p.is_symlink() or p.resolve() != p or getattr(p.lstat(), "st_file_attributes", 0) & 1024:
                fail(name, "链接或非常规文件")
                continue
            try:
                examine(name, p.read_text(encoding="utf-8-sig"))
            except UnicodeError:
                fail(name, "非 UTF-8")
        print(f"检查 {count} 个文件")
    if issues:
        sys.exit("\n".join(issues))
    print("检查通过")


if __name__ == "__main__":
    main()
