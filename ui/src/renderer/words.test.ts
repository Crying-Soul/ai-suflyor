import assert from "node:assert/strict";
import { test } from "node:test";
import type { ErrorKind, Status } from "../shared/protocol";
import { coreDownText, humanError, keyLabel, modelLabel, sttLabel } from "./words.ts";

test("every error kind has its own words, an unknown one a neutral line", () => {
  const kinds: ErrorKind[] = ["timeout", "auth", "rate_limit", "quota", "network", "region", "refused"];
  const texts = kinds.map(humanError);
  assert.equal(new Set(texts).size, kinds.length);
  assert.ok(texts.every((t) => !/Claude/.test(t)), "the model may be any provider's");
  assert.equal(humanError(undefined), "Модель недоступна");
  assert.equal(humanError("overloaded"), humanError("rate_limit"));
});

test("core_down: restarting, or given up", () => {
  assert.equal(coreDownText("core exited with code 101; restarting"), "Ядро перезапускается…");
  assert.match(coreDownText("core exited with code 101; gave up"), /остановилось/);
});

test("labels of keys, STT and model", () => {
  assert.equal(keyLabel("CommandOrControl+Alt+PageUp"), "Ctrl+Alt+PageUp");
  assert.equal(keyLabel("CommandOrControl+Alt+Q", true), "⌘+⌥+Q");
  assert.equal(keyLabel("Control+Alt+Q", true), "⌃+⌥+Q");
  assert.equal(sttLabel({ state: "ready", gpu: true }), "готово, GPU");
  assert.equal(sttLabel({ state: "ready", gpu: false }), "готово, CPU");
  assert.equal(modelLabel({ model: "claude-sonnet-5-5" } as Status), "sonnet 5.5");
});
