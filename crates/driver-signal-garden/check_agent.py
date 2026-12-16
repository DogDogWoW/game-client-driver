"""Verify the Agent API of a built Signal Garden process over loopback TCP."""

from contextlib import contextmanager
import json
import os
import socket
import subprocess
import sys
import time
import uuid


@contextmanager
def session(endpoint, minor=2, resume=None):
    with socket.create_connection(endpoint, timeout=5) as sock, sock.makefile("rb") as stream:
        def call(method, **params):
            request_id = str(uuid.uuid4())
            request = {"requestId": request_id, "method": method, "params": params}
            sock.sendall(json.dumps(request).encode("utf-8") + b"\n")
            reply = json.loads(stream.readline())
            assert reply["requestId"] == request_id, reply
            return reply

        if resume is None:
            hello = result(call("session.open", apiVersions=[{"major": 1, "minor": minor}]))
        else:
            params = {key: resume[key] for key in ("instanceId", "sessionId", "resumeToken", "cursor")}
            hello = result(call("session.resume", **params))
        yield call, hello


def result(reply):
    assert reply["ok"], reply
    return reply["result"]


def action_id():
    return f"{time.time_ns() // 1_000_000}:{uuid.uuid4()}"


def verify(endpoint, expected_version=None):
    kind = "signal_garden.set_lamp"
    lamps = dict.fromkeys(("amber", "blue", "green"), False)
    paths = ["/scene", "/details/lamps", "/details/complete"]
    with session(endpoint) as (write, hello), session(endpoint) as (read, observer):
        assert hello["apiVersion"] == {"major": 1, "minor": 2}, hello
        assert hello["sessionId"] != observer["sessionId"], observer
        assert hello["instanceId"] == observer["instanceId"], observer
        info = result(write("info"))
        assert info["driver"] == "signal_garden", info
        version = info["build"]
        assert version and (expected_version is None or expected_version == version), info
        identity = {
            "gameId": "signal_garden", "gameVersion": version, "driverId": "signal_garden",
            "driverVersion": version, "backendId": "loopback-tcp", "backendVersion": version,
        }
        assert hello["identity"] == observer["identity"] == info["identity"] == identity
        with session(endpoint, minor=1) as (legacy, legacy_hello):
            assert legacy_hello["apiVersion"] == {"major": 1, "minor": 1}, legacy_hello
            assert "identity" not in legacy_hello and "identity" not in result(legacy("info"))
        for discovery in (hello, info):
            assert "state.read" in discovery["capabilities"], discovery
            assert "state.read.sample_age" in discovery["capabilities"], discovery
            assert f"act.{kind}" not in discovery["capabilities"], discovery
            assert all(not value.startswith("ui.") for value in discovery["capabilities"]), discovery
            assert discovery["uiReadCapabilities"] == [], discovery
            assert not discovery["extensions"], discovery
            action_capability = {
                "kind": kind, "evidence": "observed", "transport": "direct", "scenes": ["garden"]
            }
            assert action_capability in discovery["actionCapabilities"], discovery

        def expect_lamps(complete):
            sample = result(read("state.read", paths=paths, includeSampleAge=True, requireFreshSample=True))
            assert sample["values"] == dict(zip(paths, ["garden", lamps, complete])), sample
            assert sample["sampledDuringRead"] == paths, sample
            assert set(sample["captureAgeUpperBoundMs"]) == set(paths), sample
            return sample

        assert result(read("state"))["snapshot"] == {
            "scene": "garden", "details": {"lamps": lamps, "complete": False}
        }
        expect_lamps(False)
        for lamp, lit in (("purple", True), ("amber", "yes")):
            action = {"kind": kind, "lamp": lamp, "lit": lit}
            invalid = write("act", actionId=action_id(), action=action)
            assert not invalid["ok"] and invalid["error"]["code"] == "INVALID_PARAMS", invalid
        expect_lamps(False)

        receipts = []
        for lamp, lit in (("amber", True), ("blue", True), ("green", True), ("green", False)):
            identifier = action_id()
            action = {"kind": kind, "lamp": lamp, "lit": lit}
            receipt = result(write("act", actionId=identifier, action=action))
            lamps[lamp] = lit
            complete = all(lamps.values())
            assert receipt["status"] == "observed", receipt
            assert receipt["detail"] == {
                "lamp": lamp, "lit": lit, "complete": complete, "transport": "direct"
            }, receipt
            assert result(write("act", actionId=identifier, action=action)) == receipt
            receipts.append({"receipt": receipt, "independent_read": expect_lamps(complete)})

    with session(endpoint, resume=hello) as (again, restored):
        assert restored["sessionId"] == hello["sessionId"], restored
        assert restored["instanceId"] == hello["instanceId"], restored
        assert restored["identity"] == identity, restored
        assert result(again("state.read", paths=["/details/lamps"]))["values"] == {"/details/lamps": lamps}
    return {
        "endpoint": ":".join(map(str, endpoint)), "driver": info["driver"],
        "build": info["build"], "api": hello["apiVersion"], "identity": identity, "resumed": True,
        "receipts": receipts,
    }


if __name__ == "__main__":
    with subprocess.Popen(
        [sys.argv[1]], stdout=subprocess.PIPE, text=True,
        env={**os.environ, "GAME_DRIVER_LOG": "0"},
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    ) as game:
        try:
            host, port = game.stdout.readline().strip().split(":")
            assert host == "127.0.0.1"
            print(json.dumps(verify((host, int(port)), sys.argv[2] if len(sys.argv) > 2 else None), indent=2))
        finally:
            game.terminate()
