#!/usr/bin/env python3
"""Full-chain e2e: plays the testdata wavs through the speakers and checks the core's finals.

The core runs standalone (mic + system loopback, VAD -> STT -> textproc), the audio goes out the
speakers and back through the loopback device, so the app must NOT be running at the same time
(two cores would both transcribe). Exit 0 = all finals matched, 2 = mismatch, 1 = core trouble.
Run: python scripts/e2e_check.py [--exe PATH] [--config PATH]
"""

import argparse
import json
import re
import subprocess
import sys
import threading
import time
import winsound
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
# Expected fragments (normalized: lowercase, punctuation stripped), matched against any final
# that arrives after the wav starts playing.
EXPECTED = {
    "mid_k8s": "kubernetes",
    "short_why": "сменить работу",
    "ru_question": "сборщик мусора",
}


def norm(s: str) -> str:
    return " ".join(re.sub(r"[^\w\s]", " ", s.lower()).split())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", default=None)
    ap.add_argument("--config", default=str(ROOT / "config.json"))
    a = ap.parse_args()
    exe = Path(a.exe) if a.exe else ROOT / "core/target/release/suflyor-core.exe"
    if not exe.exists():
        exe = ROOT / "core/target/debug/suflyor-core.exe"

    p = subprocess.Popen([str(exe), "--config", a.config], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, cwd=str(ROOT))
    finals: "list[tuple[str, float]]" = []
    q: "list[bytes]" = []

    def reader():
        for line in p.stdout:
            q.append(line)
    threading.Thread(target=reader, daemon=True).start()

    deadline = time.time() + 120
    ready = False
    while time.time() < deadline:
        for line in q:
            try:
                e = json.loads(line)
            except Exception:
                continue
            if e.get("ev") == "status" and isinstance(e.get("stt"), dict) and e["stt"].get("state") == "ready":
                ready = True
        if ready:
            break
        time.sleep(0.5)
    if not ready:
        print("FAIL  STT never became ready")
        p.kill()
        sys.exit(1)
    print(f"STT ready in {120 - (deadline - time.time()):.0f} s")

    failed = []
    for name, want in EXPECTED.items():
        mark = len(q)
        since = time.time()
        winsound.PlaySound(str(ROOT / "core/testdata" / f"{name}.wav"), winsound.SND_FILENAME)
        time.sleep(3)
        text = []
        for line in q[mark:]:
            try:
                e = json.loads(line)
            except Exception:
                continue
            if e.get("ev") == "final" and e.get("text"):
                text.append(e["text"])
        hyp = norm(" ".join(text))
        ok = norm(want) in hyp
        print(f"{'PASS' if ok else 'FAIL'}  {name}: {hyp[:100]}")
        if not ok:
            failed.append(name)

    p.stdin.write(b'{"cmd":"shutdown"}\n')
    p.stdin.flush()
    try:
        p.wait(timeout=10)
    except Exception:
        p.kill()
    if failed:
        print(f"\n{len(failed)} final(s) missing: {', '.join(failed)}")
        sys.exit(2)
    print("\nall finals matched")


if __name__ == "__main__":
    main()
