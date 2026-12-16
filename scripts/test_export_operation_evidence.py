import hashlib
import json
from pathlib import Path
import tempfile
import unittest

from export_operation_evidence import artifact


class OperationEvidenceTests(unittest.TestCase):
    def test_projects_only_known_fields_and_preserves_local_correlation(self):
        action = "1:00000000-0000-4000-8000-000000000001"
        instance = "00000000-0000-4000-8000-000000000002"
        secret = "private-example/fake-player.txt"
        log = [
            {"instanceId": instance, "method": "act", "stage": "received", "actionId": action,
             "requestId": secret, "target": {"profile": secret}, "kind": secret},
            {"instanceId": instance, "method": "act", "stage": "started", "actionId": action},
            {"instanceId": instance, "method": "action.status", "stage": "receipt", "actionId": action,
             "status": "observed", "replayed": True, "sessionId": secret},
            {"method": "act", "stage": "receipt", "status": "error",
             "error": {"code": "ACTION_CONFLICT", "message": secret}},
            {"method": "extension", "stage": "receipt", "status": secret, "error": {"code": secret}},
            {"method": secret, "stage": "receipt"},
        ]
        raw = "\n".join(json.dumps(line, ensure_ascii=False) for line in log).encode()
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder, "operation.jsonl")
            path.write_bytes(raw)
            output = artifact(path, "a" * 40, "phase-v1")
        self.assertEqual(output["artifact_type"], "runtime_log")
        self.assertEqual(output["visibility"], "private")
        inventory = [json.loads(line) for line in output["content"].splitlines()]
        self.assertEqual(inventory[0]["sourceSha256"], hashlib.sha256(raw).hexdigest())
        self.assertEqual([line["action"] for line in inventory[1:4]], [1, 1, 1])
        self.assertEqual([line["instance"] for line in inventory[1:4]], [1, 1, 1])
        self.assertEqual(inventory[3]["status"], "observed")
        self.assertTrue(inventory[3]["replayed"])
        self.assertEqual(inventory[4]["errorCode"], "ACTION_CONFLICT")
        self.assertEqual(inventory[5], {"method": "extension", "stage": "receipt"})
        self.assertEqual(len(inventory), 6)
        for sensitive in (secret, action, instance, "requestId", "sessionId", "target"):
            self.assertNotIn(sensitive, output["content"])

    def test_rejects_invalid_json_without_displaying_raw_input(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder, "operation.jsonl")
            path.write_text("not-json-private-input", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "^invalid operation JSON at line 1$"):
                artifact(path, "a" * 40, "project")


if __name__ == "__main__":
    unittest.main()
