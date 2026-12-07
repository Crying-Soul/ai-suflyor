import assert from "node:assert/strict";
import { test } from "node:test";
import { stateFromJSON } from "./brand-state.ts";

test("a full state parses as written", () => {
  const s = stateFromJSON(JSON.stringify({ name: "Microsoft Edge", icon: true, built: "Microsoft Edge|ab|1|2", old: ["Блокнот"], error: undefined }));
  assert.equal(s.name, "Microsoft Edge");
  assert.equal(s.icon, true);
  assert.equal(s.built, "Microsoft Edge|ab|1|2");
  assert.deepEqual(s.old, ["Блокнот"]);
  assert.equal(s.error, undefined);
});

test("an empty state means the original name and icon", () => {
  assert.deepEqual(stateFromJSON("{}"), { name: null, icon: false, built: undefined, old: [], error: undefined });
});

test("broken JSON falls back to defaults, never throws", () => {
  for (const text of ["", "not json", "{", "null", "[1,2]", '{"name":}']) assert.deepEqual(stateFromJSON(text), { name: null, icon: false, built: undefined, old: [], error: undefined });
});

test("wrong field types are rejected, not trusted", () => {
  assert.equal(stateFromJSON('{"name":5}').name, null);
  assert.equal(stateFromJSON('{"name":["Edge"]}').name, null);
  assert.equal(stateFromJSON('{"icon":1}').icon, false);
  assert.equal(stateFromJSON('{"icon":"yes"}').icon, false);
  assert.equal(stateFromJSON('{"icon":true}').icon, true);
  assert.deepEqual(stateFromJSON('{"old":"Блокнот"}').old, []);
  assert.deepEqual(stateFromJSON('{"old":{}}').old, []);
  assert.deepEqual(stateFromJSON('{"old":[]}').old, []);
});

test("built and error pass through for handOver and Settings", () => {
  assert.equal(stateFromJSON('{"built":"x|y"}').built, "x|y");
  assert.equal(stateFromJSON('{"error":"нет прав"}').error, "нет прав");
});
