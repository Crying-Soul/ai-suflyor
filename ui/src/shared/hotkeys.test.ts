import assert from "node:assert/strict";
import test from "node:test";
import { accelerator, duplicates } from "./hotkeys.ts";

const press = (code: string, m: { ctrl?: boolean; alt?: boolean; shift?: boolean; meta?: boolean } = {}) =>
  ({ code, ctrlKey: !!m.ctrl, altKey: !!m.alt, shiftKey: !!m.shift, metaKey: !!m.meta });

test("key presses become accelerators", () => {
  assert.equal(accelerator(press("KeyQ", { ctrl: true, alt: true })), "CommandOrControl+Alt+Q");
  assert.equal(accelerator(press("Space", { ctrl: true, shift: true })), "CommandOrControl+Shift+Space");
  assert.equal(accelerator(press("Equal", { ctrl: true, alt: true })), "CommandOrControl+Alt+=");
  assert.equal(accelerator(press("F9")), "F9", "a function key alone is fine");
  assert.equal(accelerator(press("KeyQ")), null, "a bare letter would fire in every app");
  assert.equal(accelerator(press("ControlLeft", { ctrl: true })), null, "modifiers alone: still waiting");
});

test("two actions on one key are reported both ways", () => {
  const d = duplicates({ ask: "CommandOrControl+Alt+Q", translate: "CmdOrCtrl+alt+q", zoomIn: "CommandOrControl+Alt+=" });
  assert.deepEqual(d.get("ask"), ["translate"]);
  assert.deepEqual(d.get("translate"), ["ask"]);
  assert.ok(!d.has("zoomIn"));
});

test("macOS preserves physical Control and Command as distinct keys", () => {
  assert.equal(accelerator(press("KeyQ", { ctrl: true, alt: true }), true), "Control+Alt+Q");
  assert.equal(accelerator(press("KeyQ", { meta: true, alt: true }), true), "Alt+Command+Q");
  const keys = { ask: "CommandOrControl+Alt+Q", translate: "Alt+Command+Q", copyAnswer: "Control+Alt+Q" };
  const collisions = duplicates(keys, true);
  assert.deepEqual(collisions.get("ask"), ["translate"]);
  assert.equal(collisions.has("copyAnswer"), false);
});
