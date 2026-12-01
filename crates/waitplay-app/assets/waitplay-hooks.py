#!/usr/bin/env python3
# Vibe Play remote hook client (the counterpart of Open Island's open-island-hooks.py).
#
# Claude Code on this machine runs it for every hook (`python3 ~/.local/bin/waitplay-hooks.py --source claude`). It sends the hook's JSON
# to the Vibe Play bridge on the machine you sit at, through the port that `ssh -R` forwards back to it, and prints what the bridge answers
# (the decision of a permission request), exiting with the same code. It needs only Python 3.6+.
#
#   waitplay-hooks.py --source claude   hook mode: the hook's JSON arrives on stdin
#   waitplay-hooks.py --ping            check the whole chain (forward, token, bridge); prints "ok <version>" and exits 0
#
# Configuration: ~/.config/waitplay/remote.json  {"port": 31350, "token": "..."}  (written by Vibe Play, readable by you only).
# A hook never fails the agent: when the forward is down, the bridge cannot be reached or the answer is not understood, this exits 0 silently.
import getpass
import http.client
import json
import os
import socket
import sys

CONFIG = os.path.join(os.path.expanduser("~"), ".config", "waitplay", "remote.json")


def load_config():
    try:
        with open(CONFIG, "r") as f:
            cfg = json.load(f)
        port = int(cfg["port"])
        token = str(cfg["token"])
        if not token or not 0 < port < 65536:
            return None
        return port, token
    except Exception:
        return None


def request(port, token, method, path, body=None, timeout=50):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        headers = {"x-remote-token": token}
        data = None
        if body is not None:
            data = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"
        conn.request(method, path, body=data, headers=headers)
        resp = conn.getresponse()
        return resp.status, resp.read().decode("utf-8", "replace")
    finally:
        conn.close()


def ping(cfg):
    if cfg is None:
        sys.stderr.write("no configuration at {}\n".format(CONFIG))
        return 1
    try:
        status, text = request(cfg[0], cfg[1], "GET", "/remote/ping", timeout=10)
    except Exception as e:
        sys.stderr.write("cannot reach Vibe Play through port {}: {}\n".format(cfg[0], e))
        return 1
    if status == 401 or status == 429:
        sys.stderr.write("Vibe Play refused the token (status {}); run Set up again in Vibe Play\n".format(status))
        return 1
    if status != 200:
        sys.stderr.write("unexpected answer {}: {}\n".format(status, text[:200]))
        return 1
    try:
        version = json.loads(text).get("version", "")
    except Exception:
        version = ""
    print("ok {}".format(version).strip())
    return 0


def hook(cfg):
    raw = sys.stdin.read()
    if cfg is None:
        return 0
    try:
        payload = json.loads(raw) if raw.strip() else {}
    except Exception:
        return 0
    if not isinstance(payload, dict):
        return 0
    name = payload.get("hook_event_name")
    if not isinstance(name, str) or not name:
        return 0
    body = {
        "source": "claude",
        "hook": name,
        "payload": payload,
        "env": {"host": socket.gethostname(), "user": getpass.getuser()},
        "remote": True,
    }
    # a permission request waits for you at the other end; everything else answers at once
    timeout = 330 if name == "PermissionRequest" else 50
    try:
        status, text = request(cfg[0], cfg[1], "POST", "/remote/hook", body, timeout)
        if status != 200:
            return 0
        out = json.loads(text)
    except Exception:
        return 0
    if out.get("stdout"):
        sys.stdout.write(out["stdout"])
        sys.stdout.flush()
    if out.get("stderr"):
        sys.stderr.write(out["stderr"])
        sys.stderr.flush()
    try:
        return int(out.get("exitCode", 0))
    except Exception:
        return 0


def main(argv):
    cfg = load_config()
    if "--ping" in argv:
        return ping(cfg)
    if "--source" in argv:
        i = argv.index("--source")
        if i + 1 < len(argv) and argv[i + 1] != "claude":
            return 0
    return hook(cfg)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
