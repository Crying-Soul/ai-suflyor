import assert from "node:assert/strict";
import path from "node:path";
import { test } from "node:test";
import { resolveDataDir } from "./data-dir.ts";

const cfg = path.join("C:", "app", "config.json");
const docs = path.join("C:", "Users", "me", "Documents");
const res = path.join("C:", "app", "resources");
const no = () => false;

test("default and absolute dataDir", () => {
  assert.equal(resolveDataDir({}, cfg, docs, res), path.join(docs, "Suflyor"));
  assert.equal(resolveDataDir({ dataDir: "  " }, cfg, docs, res), path.join(docs, "Suflyor"));
  const abs = path.resolve(path.sep, "absolute-data");
  assert.equal(resolveDataDir({ dataDir: abs }, cfg, docs, res), abs);
});

test("relative dataDir resolves against the config folder, then the resources", () => {
  const beside = path.resolve(path.dirname(cfg), "data");
  assert.equal(resolveDataDir({ dataDir: "data" }, cfg, docs, res, no), beside);
  assert.equal(resolveDataDir({ dataDir: "data" }, cfg, docs, res, (p) => p === beside), beside);
  const bundled = path.resolve(res, "data");
  assert.equal(resolveDataDir({ dataDir: "data" }, cfg, docs, res, (p) => p === bundled), bundled);
});
