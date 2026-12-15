import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import * as models from "./models.ts";
import { TAG, ZIP_SHA256, ZIP_URL, vulkan } from "./vulkan.ts";

/** The DLL loads into the core: the archive it comes from must be the pinned CI build, not a placeholder. */
test("the vulkan pack pins the CI-built archive", () => {
  assert.match(ZIP_SHA256, /^[0-9a-f]{64}$/);
  assert.notEqual(ZIP_SHA256, "0".repeat(64), "pin the hash from the CI build output before release");
  assert.match(ZIP_URL, new RegExp(`whisper-vulkan-${TAG}-x64\\.zip$`));
  const version = fs.readFileSync(new URL("../../../core/crates/stt/native/include/VERSION", import.meta.url), "utf8").trim();
  assert.equal(TAG, version, "the pack was built from another whisper.cpp tag: a mismatched ggml-vulkan.dll would not load into whisper.dll");
});

/** A swapped or truncated archive must not install DLLs the core will load. */
test("a corrupted vulkan archive fails the sha256 gate and is removed", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "vulkan-"));
  try {
    models.useFetch((async () => new Response("not a dll archive")) as unknown as typeof fetch);
    await vulkan.download(dir, () => {});
    const s = vulkan.status(dir);
    assert.match(s.error ?? "", /sha256/);
    assert.equal(s.state, "absent", "nothing got installed");
    assert.equal(fs.existsSync(path.join(dir, "whisper-vulkan.zip")), false, "the rejected archive is cleaned up");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
