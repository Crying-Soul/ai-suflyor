#!/usr/bin/env python3
"""Protocol edge suite: malformed and out-of-order NDJSON into suflyor-core's stdin,
plus LLM error injection through a mock OpenAI-compatible server.

Asserts: the core never exits with the panic code 101, stays alive through garbage,
EOF exits cleanly, and every answer failure surfaces a non-null ErrorKind.
Run: python scripts/protocol-edge.py [--exe PATH]
"""

import argparse
import json
import os
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PANIC_EXIT = 101
FAILS = []


def check(name, ok, detail=""):
    print(f"{'PASS' if ok else 'FAIL'}  {name}{': ' + detail if detail else ''}")
    if not ok:
        FAILS.append(name)


def spawn(argv):
    p = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, cwd=ROOT)
    q: "queue.Queue[bytes]" = __import__("queue").Queue()

    def reader():
        for line in p.stdout:
            q.put(line)
    threading.Thread(target=reader, daemon=True).start()
    return p, q


def events(q):
    """Parsed JSON events seen so far."""
    out = []
    while True:
        try:
            line = q.get_nowait()
        except Exception:
            break
        try:
            out.append(json.loads(line))
        except Exception:
            pass
    return out


def wait_event(q, ev, seconds=90):
    end = time.time() + seconds
    seen = []
    while time.time() < end:
        for e in events(q):
            seen.append(e)
            if e.get("ev") == ev:
                return e, seen
        time.sleep(0.2)
    return None, seen


def stage_malformed(argv, name):
    p, q = spawn(argv)
    lines = [
        b"this is not json\n",
        b"{}\n",
        b"[]\n",
        b'{"cmd":"no_such_cmd"}\n',
        b'{"cmd":"set","auto":"yes"}\n',
        b'{"cmd":"open_call","dir":""}\n',
        b'{"cmd":"open_call","dir":"Z:/no/such/dir"}\n',
        b'{"cmd":"open_call","dir":"C:\\\\dev"}\n',
        b'{"cmd":"close_call"}\n' * 2,
        b'{"cmd":"clear"}\n',
        b'{"cmd":"toggle_model"}\n',
        b"\x00\x01\x02\n",
        b'{"cmd":"reload_llm","anthropic_api_key":"' + b"k" * 100_000 + b'"}\n',
        b'{"cmd":"reload_llm"}\n' * 10,
        b'{"cmd":"set","auto":true}\n',
        b'a' * 1_000_000 + b"\n",
    ]
    for line in lines:
        try:
            p.stdin.write(line)
            p.stdin.flush()
        except OSError as e:
            check(f"{name}: write", False, f"stdin closed after {line[:30]!r}: {e}")
            break
    time.sleep(3)
    check(f"{name}: alive after garbage", p.poll() is None, f"exit={p.poll()}")
    p.stdin.close()
    code = p.wait(timeout=30)
    check(f"{name}: EOF exits 0", code == 0, f"exit={code}")


def stage_config_errors(exe):
    bad = ROOT / "eval-data" / "bad-config.json"
    bad.parent.mkdir(parents=True, exist_ok=True)
    bad.write_text("{ not json", encoding="utf-8")
    code = subprocess.run([str(exe), "--config", str(bad), "print-config"], capture_output=True, cwd=ROOT).returncode
    check("broken config: clean failure", code not in (0, PANIC_EXIT), f"exit={code}")
    missing = ROOT / "eval-data" / "no-model-config.json"
    cfg = json.loads((ROOT / "scripts" / "stt-eval" / "eval-config.json").read_text(encoding="utf-8"))
    cfg["stt"] = {"dll": "whisper/no-such.dll", "model": "whisper/no-such.bin"}
    missing.write_text(json.dumps(cfg), encoding="utf-8")
    p, _ = spawn([str(exe), "--config", str(missing)])
    time.sleep(5)
    check("missing whisper dll: core stays up", p.poll() is None, f"exit={p.poll()}")
    p.stdin.close()
    p.wait(timeout=30)


class Mock(BaseHTTPRequestHandler):
    status = 401
    body = '{"error":{"type":"authentication_error","message":"bad key"}}'

    def do_POST(self):
        self.send_response(self.status)
        self.send_header("content-type", "application/json")
        self.end_headers()
        self.wfile.write(self.body.encode())

    def log_message(self, *a):
        pass


def stage_error_kinds(exe, port_status_kind):
    for port_status, kind, name in port_status_kind:
        srv = ThreadingHTTPServer(("127.0.0.1", 0), Mock)
        srv.RequestHandlerClass.status = port_status
        srv.RequestHandlerClass.body = json.dumps({
            "error": {"type": {401: "authentication_error", 429: "rate_limit_error", 500: "api_error"}[port_status], "message": "mock"}
        })
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        cfg_path = ROOT / "eval-data" / "inject-config.json"
        cfg = {"llm": {"backend": "openai", "provider": "custom", "baseUrl": f"http://127.0.0.1:{srv.server_address[1]}/v1"}}
        cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
        p, q = spawn([str(exe), "--config", str(cfg_path)])
        time.sleep(2)
        p.stdin.write(b'{"cmd":"ask"}\n')
        p.stdin.flush()
        e, _ = wait_event(q, "answer_end", 90)
        got = e.get("kind") if e else None
        check(f"{name}: kind={kind}", got == kind, f"got kind={got!r}")
        p.stdin.close()
        p.wait(timeout=30)
        srv.shutdown()

    # Connection refused: no server at all.
    cfg_path = ROOT / "eval-data" / "inject-config.json"
    cfg = {"llm": {"backend": "openai", "provider": "custom", "baseUrl": "http://127.0.0.1:9/v1"}}
    cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
    p, q = spawn([str(exe), "--config", str(cfg_path)])
    time.sleep(2)
    p.stdin.write(b'{"cmd":"ask"}\n')
    p.stdin.flush()
    e, _ = wait_event(q, "answer_end", 90)
    got = e.get("kind") if e else None
    check("refused: kind=network", got in ("network", "timeout", "refused"), f"got kind={got!r}")
    p.stdin.close()
    p.wait(timeout=30)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", default=None)
    a = ap.parse_args()
    # The core reads provider keys only from the environment: a dummy so the mock is actually reached.
    os.environ.setdefault("SUFLYOR_LLM_API_KEY", "test-key")
    exe = Path(a.exe) if a.exe else (ROOT / "core/target/release/suflyor-core.exe")
    if not exe.exists():
        exe = ROOT / "core/target/debug/suflyor-core.exe"
    eval_cfg = str(ROOT / "scripts" / "stt-eval" / "eval-config.json")

    stage_malformed([str(exe), "--config", eval_cfg], "protocol")
    stage_config_errors(exe)
    stage_error_kinds(exe, [(401, "auth", "HTTP 401"), (429, "rate_limit", "HTTP 429"), (500, "overloaded", "HTTP 500")])

    print(f"\n{len(FAILS)} failed" + (": " + ", ".join(FAILS) if FAILS else ""))
    sys.exit(1 if FAILS else 0)


if __name__ == "__main__":
    main()
