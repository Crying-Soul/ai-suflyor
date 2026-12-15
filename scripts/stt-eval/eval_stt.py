#!/usr/bin/env python3
"""STT eval on real internet speech: download, run through `suflyor-core transcribe`, score WER/CER.

Subcommands: prepare (download + convert to 16 kHz mono wav + manifest), run (the core over
the manifest), score (WER/CER + decode speed report), all (run + score). Data in eval-data/
(gitignored). Deps: huggingface_hub, soundfile, soxr, jiwer, whisper-normalizer, num2words.
"""

import argparse
import csv
import json
import random
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DATA = ROOT / "eval-data"
RAW = DATA / "raw"
WAV_DIR = DATA / "eval/wav"
MANIFEST = DATA / "eval/manifest.jsonl"
HYP = DATA / "eval/hyp.jsonl"
REPORT = DATA / "eval/report.json"

# (source name, hf dataset repo, tar in the repo, clips into the manifest)
SOURCES = [
    ("golos-crowd", "Sh1man/golos_opus", "crowd/test/test-00000.tar", 150),
    ("golos-farfield", "Sh1man/golos_opus", "farfield/test/test-00000.tar", 50),
    ("cv17-ru", "fsicoli/common_voice_17_0", None, 100),  # shards per n_shards.json, refs from transcript/ru/test.tsv
]
SEED = 42
MIN_DUR, MAX_DUR = 1.0, 16.0


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name, fn in [("prepare", cmd_prepare), ("run", cmd_run), ("score", cmd_score), ("all", cmd_all)]:
        p = sub.add_parser(name)
        if name in ("run", "all"):
            p.add_argument("--raw", action="store_true", help="skip text cleanup in the core")
            p.add_argument("--exe", help="suflyor-core.exe (default: release, else debug)")
            p.add_argument("--config", default=str(ROOT / "config.json"), help="config.json for the core (default: repo root)")
        p.set_defaults(fn=fn)
    args = ap.parse_args()
    args.fn(args)


def cmd_all(a):
    cmd_run(a)
    cmd_score(a)


def cmd_prepare(a):
    import soundfile as sf
    import soxr

    WAV_DIR.mkdir(parents=True, exist_ok=True)
    rng = random.Random(SEED)
    items = []
    for src, repo, tar_path, count in SOURCES:
        out = RAW / src
        if not (out / ".done").exists():
            out.mkdir(parents=True, exist_ok=True)
            if tar_path:  # Golos: one webdataset tar with .opus + .txt pairs
                with tarfile.open(hf_download(repo, tar_path)) as t:
                    t.extractall(out, filter="data")
            else:  # CV17: mp3 shards + transcript tsv
                tsv = Path(hf_download(repo, "transcript/ru/test.tsv"))
                for i in range(cv_shards(repo)):
                    with tarfile.open(hf_download(repo, f"audio/ru/test/ru_test_{i}.tar")) as t:
                        t.extractall(out, filter="data")
                shutil.copy(tsv, out / "test.tsv")
            (out / ".done").write_text("", encoding="utf-8")
        pairs = collect_pairs(src, out)
        rng.shuffle(pairs)
        print(f"{src}: {len(pairs)} clips available", flush=True)
        taken = 0
        for audio, ref in pairs:
            if taken >= count:
                break
            if not ref.strip():
                continue
            wav = WAV_DIR / src / f"{audio.stem}.wav"
            wav.parent.mkdir(parents=True, exist_ok=True)
            if not wav.exists():
                try:
                    dur = to_wav(audio, wav, sf, soxr)
                except Exception as e:
                    print(f"  skip {audio.name}: {e}", file=sys.stderr)
                    continue
            else:
                dur = len(sf.read(str(wav), dtype="float32")[0]) / 16_000
            if not (MIN_DUR <= dur <= MAX_DUR):
                continue
            items.append({"id": f"{src}:{audio.stem}", "source": src, "wav": wav.relative_to(ROOT).as_posix(), "ref": ref})
            taken += 1
        if taken < count:
            print(f"{src}: only {taken}/{count} clips fit", file=sys.stderr)
    MANIFEST.parent.mkdir(parents=True, exist_ok=True)
    with open(MANIFEST, "w", encoding="utf-8") as f:
        for it in items:
            f.write(json.dumps(it, ensure_ascii=False) + "\n")
    print(f"manifest: {len(items)} clips -> {MANIFEST.relative_to(ROOT)}")


def cmd_run(a):
    rows = read_jsonl(MANIFEST)
    exe = find_exe(a.exe)
    print(f"{len(rows)} clips through {exe.name}{' (raw)' if a.raw else ''}", flush=True)
    argv = [str(exe), "--config", str(Path(a.config).resolve()), "transcribe"]
    if a.raw:
        argv.append("--raw")
    proc = subprocess.run(argv + [r["wav"] for r in rows], cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    if proc.returncode != 0:
        sys.exit(f"core exited {proc.returncode}\n{proc.stderr[-2000:]}")
    hyps = {}
    for line in proc.stdout.splitlines():
        if line.strip():
            h = json.loads(line)
            hyps[h["file"]] = h
    HYP.parent.mkdir(parents=True, exist_ok=True)
    with open(HYP, "w", encoding="utf-8") as f:
        for r in rows:
            h = hyps.get(r["wav"], {})
            f.write(json.dumps({"id": r["id"], "source": r["source"], "ref": r["ref"], "text": h.get("text"),
                                "lang": h.get("lang"), "ms": h.get("ms"), "error": h.get("error")},
                               ensure_ascii=False) + "\n")
    print(f"hypotheses: {len(hyps)}/{len(rows)} -> {HYP.relative_to(ROOT)}")


def cmd_score(a):
    import jiwer
    from num2words import num2words
    from whisper_normalizer.basic import BasicTextNormalizer

    basic = BasicTextNormalizer()

    def norm(s: str) -> str:
        s = s.replace("ё", "е").replace("Ё", "Е")
        s = basic(s)
        words = []
        for w in s.split():
            if w.isdigit() and len(w) <= 4:
                try:
                    w = num2words(int(w), lang="ru")
                except Exception:
                    pass
            words.append(w)
        return " ".join(words)

    # Same normalization both sides: lowercase, punctuation, hyphens, ё→е, digits -> ru words.
    assert norm("Ёлка, дом 20!") == "елка дом двадцать", norm("Ёлка, дом 20!")
    rows = read_jsonl(HYP)
    if not rows:
        sys.exit(f"no hypotheses in {HYP.relative_to(ROOT)}; run first")
    per = {}
    for r in rows:
        d = per.setdefault(r["source"], {"refs": [], "hyps": [], "ms": [], "bad": 0})
        if r.get("error"):
            d["bad"] += 1
            continue
        ref, hyp = norm(r["ref"]), norm(r["text"] or "")
        if not ref:
            continue  # nothing to score against
        d["refs"].append(ref)
        d["hyps"].append(hyp)
        if r.get("ms"):
            d["ms"].append(r["ms"])

    def pct(xs):
        s = sorted(xs)
        return (s[len(s) // 2] if s else 0.0, s[int(len(s) * 0.9)] if s else 0.0)

    report = {"sources": {}, "overall": {}}
    all_refs, all_hyps, all_ms = [], [], []
    for src, d in per.items():
        entry = {"n": len(d["refs"]), "bad": d["bad"]}
        if d["refs"]:
            w = jiwer.process_words(d["refs"], d["hyps"])
            c = jiwer.process_characters(d["refs"], d["hyps"])
            entry |= {"wer": w.wer, "cer": c.cer, "ms_p50": pct(d["ms"])[0], "ms_p90": pct(d["ms"])[1]}
            all_refs += d["refs"]
            all_hyps += d["hyps"]
            all_ms += d["ms"]
        report["sources"][src] = entry
        line = f"{src:<16} n={entry['n']:<4} bad={entry['bad']:<2}"
        if "wer" in entry:
            line += f"  WER {entry['wer'] * 100:.1f}%  CER {entry['cer'] * 100:.1f}%  decode ms p50/p90 {entry['ms_p50']:.0f}/{entry['ms_p90']:.0f}"
        print(line)
    if all_refs:
        w = jiwer.process_words(all_refs, all_hyps)
        c = jiwer.process_characters(all_refs, all_hyps)
        report["overall"] = {"n": len(all_refs), "wer": w.wer, "cer": c.cer, "ms_p50": pct(all_ms)[0], "ms_p90": pct(all_ms)[1]}
        print(f"{'OVERALL':<16} n={len(all_refs):<4}       WER {w.wer * 100:.1f}%  CER {c.cer * 100:.1f}%  decode ms p50/p90 {report['overall']['ms_p50']:.0f}/{report['overall']['ms_p90']:.0f}")
    REPORT.parent.mkdir(parents=True, exist_ok=True)
    REPORT.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"report: {REPORT.relative_to(ROOT)}")


def collect_pairs(src: str, out: Path):
    """(audio file, ref text) pairs of an extracted source dir."""
    if src.startswith("golos"):
        # The webdataset tar keeps refs as sibling .json files: {"id": ..., "text": ...}.
        txts = {p.stem: (json.loads(p.read_text(encoding="utf-8")).get("text") or "").strip() for p in out.rglob("*.json")}
        return [(p, txts.get(p.stem, "")) for p in sorted(out.rglob("*.opus"))]
    refs = {}
    with open(out / "test.tsv", encoding="utf-8", newline="") as f:
        for row in csv.DictReader(f, delimiter="\t"):
            refs[row["path"]] = row["sentence"]
    return [(p, refs.get(p.name, "")) for p in sorted(out.rglob("*.mp3"))]


def to_wav(src: Path, dst: Path, sf, soxr) -> float:
    """Decode any audio to 16 kHz mono PCM16 wav; returns duration s."""
    x, sr = sf.read(str(src), dtype="float32", always_2d=True)
    x = x.mean(axis=1)
    if sr != 16_000:
        x = soxr.resample(x, sr, 16_000)
    sf.write(str(dst), x, 16_000, subtype="PCM_16")
    return len(x) / 16_000


def hf_download(repo: str, fn: str) -> Path:
    import time
    from huggingface_hub import hf_hub_download
    # The VPN connection drops connections now and then: retry before giving up.
    for attempt in range(5):
        try:
            return Path(hf_hub_download(repo, fn, repo_type="dataset"))
        except Exception as e:
            if attempt == 4:
                raise
            print(f"  retry {attempt + 1}/5 for {fn}: {e}", file=sys.stderr, flush=True)
            time.sleep(5 * (attempt + 1))


def cv_shards(repo: str) -> int:
    v = json.load(open(hf_download(repo, "n_shards.json"), encoding="utf-8"))["ru"]
    return v["test"] if isinstance(v, dict) else int(v)


def read_jsonl(p: Path):
    return [json.loads(l) for l in p.read_text(encoding="utf-8").splitlines() if l.strip()]


def find_exe(explicit=None) -> Path:
    if explicit:
        return Path(explicit)
    for p in (ROOT / "core/target/release/suflyor-core.exe", ROOT / "core/target/debug/suflyor-core.exe"):
        if p.exists():
            return p
    sys.exit("suflyor-core.exe not built; cargo build first")


if __name__ == "__main__":
    main()
