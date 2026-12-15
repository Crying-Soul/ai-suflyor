import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { createLogSink, prune } from "./log.ts";

test("prune drops logs older than a week, keeps the rest", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "logs-"));
  for (const n of ["old.log", "new.log", "old.txt"]) fs.writeFileSync(path.join(dir, n), "x");
  const old = new Date(Date.now() - 8 * 86_400_000);
  fs.utimesSync(path.join(dir, "old.log"), old, old);
  fs.utimesSync(path.join(dir, "old.txt"), old, old);
  assert.deepEqual(prune(dir), ["old.log"]);
  assert.deepEqual(fs.readdirSync(dir).sort(), ["new.log", "old.txt"]);
  assert.deepEqual(prune(path.join(dir, "missing")), []);
});

test("log lines batch into one append and flush keeps the tail", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "logs-"));
  const now = new Date(2026, 11, 15, 12, 0, 0);
  const file = path.join(dir, "2026-12-15.log");
  const sink = createLogSink(dir, 60_000);
  try {
    sink.log(now, "a\n");
    sink.log(now, "b\n");
    assert.equal(fs.existsSync(file), false, "nothing is written per line");
    sink.flush();
    assert.equal(fs.readFileSync(file, "utf8"), "a\nb\n");
    sink.log(now, "c\n");
    sink.flush();
    assert.equal(fs.readFileSync(file, "utf8"), "a\nb\nc\n");
  } finally {
    sink.flush();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
