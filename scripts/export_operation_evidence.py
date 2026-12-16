"""Export a private Knowledge runtime-log artifact from a Driver operation JSONL file."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess


ROOT = Path(__file__).resolve().parent.parent
METHODS = {"act", "action", "action.status", "extension"}
STAGES = {"received", "started", "receipt"}
STATUSES = {"accepted", "completed", "dispatched", "error", "observed", "rejected"}
ERRORS = {
    "ACTION_CANCELLED", "ACTION_CONFLICT", "ACTION_CONTEXT_CHANGED", "ACTION_EXPIRED",
    "ACTION_LIMIT", "ACTION_NOT_CANCELLABLE", "ACTION_NOT_PENDING", "INCOMPATIBLE_API",
    "INVALID_PARAMS", "SESSION_REQUIRED", "unsupported", "stale_context", "stale_node",
}
UUID = r"[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}"
IDENTIFIERS = {
    "instanceId": ("instance", re.compile(UUID)),
    "sessionId": ("session", re.compile(UUID)),
    "actionId": ("action", re.compile(rf"[0-9]{{1,20}}:{UUID}")),
}
MAX_LINE_BYTES = 65536
MAX_CONTENT_CHARS = 500_000  # Knowledge artifact creation limit.


def allowed(value, values):
    return isinstance(value, str) and value in values


def project_line(record, aliases):
    if not isinstance(record, dict):
        return None
    method = record.get("method")
    stage = record.get("stage")
    if not allowed(method, METHODS) or not allowed(stage, STAGES):
        return None
    projected = {"method": method, "stage": stage}
    for original, (label, pattern) in IDENTIFIERS.items():
        value = record.get(original)
        if isinstance(value, str) and pattern.fullmatch(value):
            positions = aliases[original]
            projected[label] = positions.setdefault(value.lower(), len(positions) + 1)
    if isinstance(record.get("replayed"), bool):
        projected["replayed"] = record["replayed"]
    if stage == "receipt":
        if allowed(record.get("status"), STATUSES):
            projected["status"] = record["status"]
        error = record.get("error")
        if isinstance(error, dict) and allowed(error.get("code"), ERRORS):
            projected["errorCode"] = error["code"]
    return projected


def artifact(source, commit, project_id):
    aliases = {name: {} for name in IDENTIFIERS}
    digest = hashlib.sha256()
    lines = []
    size = 0
    with source.open("rb") as stream:
        for line_number, raw in enumerate(iter(lambda: stream.readline(MAX_LINE_BYTES + 1), b""), 1):
            if len(raw) > MAX_LINE_BYTES:
                raise ValueError(f"operation log line {line_number} exceeds the supported size")
            digest.update(raw)
            if not raw.strip():
                continue
            try:
                record = json.loads(raw)
            except (UnicodeError, json.JSONDecodeError):
                raise ValueError(f"invalid operation JSON at line {line_number}") from None
            projected = project_line(record, aliases)
            if projected is None:
                continue
            line = json.dumps(projected, separators=(",", ":"))
            size += len(line) + 1
            if size > MAX_CONTENT_CHARS - 256:
                raise ValueError("projected operation log exceeds the Knowledge artifact size")
            lines.append(line)
    if not lines:
        raise ValueError("no supported Driver operation records")
    header = json.dumps({"format": "driver.operation_evidence/1", "sourceSha256": digest.hexdigest()})
    return {
        "artifact_type": "runtime_log",
        "project_id": project_id,
        "visibility": "private",
        "title": "Driver 操作回执",
        "content": "\n".join([header, *lines]),
        "repository": "game-client-driver",
        "commit": commit,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", dest="input_path", required=True, type=Path)
    parser.add_argument("--commit", required=True, help="source commit of the Driver that wrote the log")
    parser.add_argument("--project-id", required=True)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    commit = subprocess.run(
        ["git", "-C", str(ROOT), "rev-parse", "--verify", "--end-of-options", args.commit + "^{commit}"],
        capture_output=True, text=True,
    )
    if commit.returncode:
        parser.exit(1, "Driver source commit could not be resolved\n")
    try:
        content = artifact(args.input_path, commit.stdout.strip(), args.project_id)
        with args.output.open("x", encoding="utf-8", newline="\n") as output:
            json.dump(content, output, ensure_ascii=False, indent=2)
            output.write("\n")
    except FileExistsError:
        parser.exit(1, "Output already exists\n")
    except OSError:
        parser.exit(1, "Could not read the operation log or write the artifact\n")
    except ValueError as failure:
        parser.exit(1, f"{failure}\n")


if __name__ == "__main__":
    main()
