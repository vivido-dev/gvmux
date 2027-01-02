# /// script
# requires-python = ">=3.11"
# dependencies = ["websockets>=15,<17"]
# ///
"""Exercise pairing and terminal control on an isolated loopback host."""

import concurrent.futures
import hashlib
import http.client
import json
import os
import pty
import select
import shlex
import socket
import ssl
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from websockets.sync.client import connect

ROOT = Path(__file__).resolve().parent.parent
SERVER = ROOT / "target/debug/gvmux-server"
VVMUX = ROOT.parent / "vvmux/target/debug/vvmux"


def exercise(home, env, address):
    cert = bytes(json.loads((home / ".gvmux-mobile/identity").read_bytes())[0])
    context = ssl.create_default_context(cadata=ssl.DER_cert_to_PEM_cert(cert))
    headers = {"Content-Type": "application/json"}

    def request(path, data=None, expected=200):
        conn = http.client.HTTPSConnection(address, timeout=10, context=context)
        try:
            conn.request(
                "GET" if data is None else "POST",
                "/v1/" + path,
                None if data is None else json.dumps(data),
                headers,
            )
            response = conn.getresponse()
            assert response.status == expected, (path, response.status)
            if expected == 200:
                return json.load(response)
        finally:
            conn.close()

    request("sessions", expected=401)
    master, slave = pty.openpty()
    pair = subprocess.Popen([SERVER, "pair"], env=env, stdin=slave, stdout=slave)
    os.close(slave)
    try:

        def read_until(marker):
            output = b""
            while marker not in output:
                assert select.select([master], [], [], 5)[0], "Pairing prompt timed out"
                output += os.read(master, 8192)
            return output

        raw = read_until(b"}\r\n")
        invite = json.loads(raw.splitlines()[-1])
        assert invite["pin"] == hashlib.sha256(cert).hexdigest()
        device = {"code": invite["code"], "id": "abcd0123456789ef"}
        with concurrent.futures.ThreadPoolExecutor() as pool:
            future = pool.submit(request, "pair", device)
            read_until(b"Type yes")
            os.write(master, b"yes\n")
            result = future.result()
            token = result["token"]
            assert 0 < len(result["name"]) <= 64
        pair.wait(timeout=5)
        request("pair", device, 403)
    finally:
        os.close(master)
        pair.terminate()
        pair.wait()

    headers["Authorization"] = "Bearer " + token
    for name in ["one", "two"]:
        request("actions", {"op": "create", "session": name})

    info = {"host": address, "pin": invite["pin"], "token": token}
    if "--android" in sys.argv:
        with tempfile.NamedTemporaryFile(mode="w", dir=home) as data:
            json.dump(info, data)
            data.flush()
            subprocess.run(
                [
                    "./gradlew",
                    ":app:testDebugUnitTest",
                    "--tests",
                    "dev.vivido.gvmux.LiveConnectionTest",
                    "--rerun",
                ],
                env=dict(os.environ, GVMUX_SMOKE_INPUT=data.name),
                cwd=ROOT / "android-native",
                check=True,
                timeout=180,
            )
    if "--swift" in sys.argv:
        subprocess.run(
            [ROOT / "target/native-smoke"],
            input=json.dumps(info).encode(),
            check=True,
            timeout=12,
        )

    def stream(endpoint):
        return connect(
            "wss://" + address + "/v1/" + endpoint,
            ssl=context,
            additional_headers=headers,
            proxy=None,
            close_timeout=1,
        )

    with stream("events") as events, stream("terminal") as terminal:
        events.send(json.dumps({"op": "sessions"}))
        sessions = json.loads(events.recv(timeout=10))["sessions"]
        assert len(sessions) == 2
        layout = sessions[0]["layout"]
        assert (
            request("sessions/" + sessions[0]["name"] + "/layout")["instance"]
            == layout["instance"]
        )
        assert request("agents")["agents"] == []
        target = {
            "session": sessions[0]["name"],
            "instance": layout["instance"],
            "pane": layout["tabs"][0]["panes"][0]["id"],
            "revision": layout["revision"],
        }
        terminal.send(json.dumps(dict(target, op="grid")))
        assert json.loads(terminal.recv(timeout=5))["full"]
        request(
            "actions",
            dict(target, op="typing", text="echo hello", session=sessions[1]["name"]),
            409,
        )
        request("actions", dict(target, op="typing", text="echo hello"))
        request("actions", dict(target, op="key", key="Enter"))
        for _ in range(10):
            if "hello" in terminal.recv(timeout=5):
                break
        else:
            raise AssertionError("Expected terminal echo")
        # Use the same fake agent and real vvmux provider as the desktop tests.
        provider = ROOT.parent / "vvmux/tests/fixtures/agent-providers/claude"

        def mux(*args):
            return subprocess.run(
                [VVMUX, *args], check=True, capture_output=True, env=env
            ).stdout

        mux("plugin", "install", provider, "--yes")
        agent = home / "claude"
        agent.write_bytes((ROOT / "tests/fake-claude.sh").read_bytes())
        agent.chmod(0o700)
        log = home / "mobile-log.jsonl"
        log.write_text(
            json.dumps(
                {
                    "type": "assistant",
                    "uuid": "hello",
                    "message": {"content": [{"type": "text", "text": "test agent"}]},
                }
            )
            + "\n"
        )
        name = target["session"]
        msg = ["msg", "-t", name]
        mux(
            *msg,
            "submit",
            "--pane-id",
            "1",
            "VVMUX_TEST_BIN="
            + shlex.quote(str(VVMUX))
            + " exec "
            + shlex.join([str(agent), str(log), name, "1"]),
        )
        for _ in range(50):
            if b"ready" in mux(*msg, "get-text", "--pane-id", "1"):
                break
            time.sleep(0.1)
        mux(
            *msg,
            "report-agent",
            "--pane-id",
            "1",
            "--agent",
            "claude",
            "--state",
            "idle",
            "--source",
            "fake",
            "--sequence",
            "1",
            "--agent-session-id",
            "mobile-log",
            "--agent-session-path",
            log,
        )
        agent_id = request("agents")["agents"][0]["id"]
        assert (
            request("agents/" + agent_id + "/conversation")["items"][0]["text"]
            == "test agent"
        )
        with stream("events") as chat:
            chat.send(json.dumps(dict(target, op="chat", limit=50)))
            opened = json.loads(chat.recv(timeout=5))
            assert opened["items"][0]["text"] == "test agent"
            request(
                "actions",
                dict(
                    target,
                    op="prompt",
                    identity=opened["identity"],
                    status=opened["status"],
                    text="mobile reply",
                ),
            )
            for _ in range(5):
                if "mobile reply" in chat.recv(timeout=5):
                    break
            else:
                raise AssertionError("Expected chat update")
        subprocess.run([SERVER, "revoke", device["id"]], check=True, env=env)
        request("sessions", expected=401)
        from websockets.exceptions import ConnectionClosed

        try:
            while True:
                terminal.recv(timeout=5)
        except ConnectionClosed:
            pass


def main():
    if "--swift" in sys.argv:
        subprocess.run(
            [
                "xcrun",
                "swiftc",
                "-swift-version",
                "6",
                "-parse-as-library",
                ROOT / "ios-native/Gvmux/Connection.swift",
                ROOT / "scripts/NativeSmoke.swift",
                "-o",
                ROOT / "target/native-smoke",
            ],
            check=True,
        )
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        home = Path(tmp).resolve()
        env = {
            "PATH": str(VVMUX.parent) + os.pathsep + os.environ["PATH"],
            "HOME": str(home),
            "SHELL": "/bin/sh",
            "AGENT_MESH_WATCH": "off",
        }
        for key in ["XDG_RUNTIME_DIR", "XDG_STATE_HOME", "XDG_CONFIG_HOME"]:
            folder = home / key
            folder.mkdir(mode=0o700)
            env[key] = str(folder)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            address = "127.0.0.1:" + str(sock.getsockname()[1])
        server = subprocess.Popen(
            [SERVER, "serve", address], env=env, stdout=subprocess.PIPE
        )
        try:
            assert (
                select.select([server.stdout], [], [], 10)[0]
                and server.stdout.readline()
            )
            exercise(home, env, address)
        finally:
            server.terminate()
            server.wait()
            for name in ["one", "two"]:
                subprocess.run(
                    [VVMUX, "kill-session", "-t", name],
                    env=env,
                    capture_output=True,
                    check=False,
                )
    print(
        "Loopback pairing, guarded input, agent chat, streaming and revocation passed."
    )


if __name__ == "__main__":
    main()
