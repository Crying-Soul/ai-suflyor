import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { CoreProcess, resolveCoreExe } from "./core.ts";

// A stand-in core: says "ready", exits on {"cmd":"shutdown"} or stdin EOF.
const FAKE = `
process.stdout.write(JSON.stringify({ ev: "ready", version: String(process.pid) }) + "\\n");
require("readline").createInterface({ input: process.stdin })
  .on("line", (l) => { if (JSON.parse(l).cmd === "shutdown") process.exit(0); })
  .on("close", () => process.exit(0));
`;

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

test("development finds the native binary built by npm run core", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "suflyor-core-path-"));
  const name = process.platform === "win32" ? "suflyor-core.exe" : "suflyor-core";
  const profile = path.join(root, "core", "target", "dist");
  try {
    fs.mkdirSync(profile, { recursive: true });
    fs.writeFileSync(path.join(profile, name), "test");
    assert.equal(resolveCoreExe(path.join(root, "ui"), false), path.join(profile, name));
    const release = path.join(root, "core", "target", "release");
    fs.mkdirSync(release);
    fs.writeFileSync(path.join(release, name), "test");
    assert.equal(resolveCoreExe(path.join(root, "ui"), false), path.join(profile, name), "npm run core must win over a stale release build");
    fs.rmSync(path.join(profile, name));
    assert.equal(resolveCoreExe(path.join(root, "ui"), false), path.join(release, name));
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("restart called twice runs one core, not two", async () => {
  const ready: string[] = [];
  const core = new CoreProcess(process.execPath, () => ["-e", FAKE], process.cwd(), (e) => {
    if (e.ev === "ready") ready.push(e.version);
  });
  core.start();
  await wait(500);
  core.restart();
  core.restart();
  core.start();
  await wait(1500);
  assert.equal(ready.length, 2, `the first core and one restart: ${ready}`);
  await core.stopped();
});

test("stop cancels a pending restart", async () => {
  const ready: string[] = [];
  const core = new CoreProcess(process.execPath, () => ["-e", FAKE], process.cwd(), (e) => {
    if (e.ev === "ready") ready.push(e.version);
  });
  core.start();
  await wait(500);
  core.restart();
  await core.stopped();
  await wait(800);
  assert.equal(ready.length, 1, `no core after stop: ${ready}`);
});
