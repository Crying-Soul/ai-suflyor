import assert from "node:assert/strict";
import { test } from "node:test";
import { icoProblem, icoSizes, iconKind, nameProblem, pngProblem, PRESETS, PRESET_ICON, presetById } from "./branding.ts";
import { ico } from "./png.ts";

const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3]);
const ICON_MAX = 1 << 20;

test("names: empty, long, forbidden characters and reserved names are refused", () => {
  assert.equal(nameProblem("Блокнот"), null);
  assert.equal(nameProblem("  My App 2  "), null);
  assert.ok(nameProblem("   "));
  assert.ok(nameProblem("x".repeat(65)));
  assert.equal(nameProblem("x".repeat(64)), null);
  for (const bad of ["a/b", "a:b", 'a"b', "a?", "a*", "a|b", "a<b", "a>b", "a\\b", "tab\there", "dot.", "dots..", "dot " + String.fromCharCode(0x0001)]) assert.ok(nameProblem(bad), bad);
  for (const bad of ["CON", "con", "nul", "aux", "prn", "Com1", "com9", "lpt9.txt", "nul.txt", "aux.aux"]) assert.ok(nameProblem(bad), bad);
  for (const good of ["Com0", "com10", "lpt0", "node", ".x", "x.y.z", "Радуга 2.0", "blank - копия (2)"]) assert.equal(nameProblem(good), null, good);
});

test("icons: format by content, .ico entries inside the file, a big enough image", () => {
  assert.equal(iconKind(png), "png");
  assert.equal(iconKind(png.subarray(0, 7)), null, "png magic cut short");
  assert.equal(iconKind(Buffer.from("GIF89a")), null);
  assert.equal(iconKind(Buffer.alloc(0)), null);
  const good = ico([{ size: 32, png }, { size: 256, png }]);
  assert.equal(iconKind(good), "ico");
  assert.equal(iconKind(good.subarray(0, 5)), null, "ico header cut short");
  assert.equal(icoProblem(good), null);
  assert.match(icoProblem(ico([{ size: 16, png }]))!, /не меньше 32/);
  assert.match(icoProblem(good.subarray(0, good.length - 1))!, /повреждён/);
  assert.match(icoProblem(Buffer.from([0, 0, 1, 0, 0, 0]))!, /повреждён/);
  assert.match(icoProblem(Buffer.concat([good, Buffer.alloc(1 << 20)]))!, /1 МБ/);
  assert.match(icoProblem(png)!, /не файл .ico/);
});

/** A raw .ico directory with the given entries and `extra` image bytes at the end. */
const icoWith = (entries: { w: number; size?: number; offset?: number }[], extra = 4): Buffer => {
  const b = Buffer.alloc(6 + 16 * entries.length + extra);
  b.writeUInt16LE(1, 2);
  b.writeUInt16LE(entries.length, 4);
  entries.forEach((e, i) => {
    const at = 6 + 16 * i;
    b.writeUInt8(e.w, at);
    b.writeUInt32LE(e.size ?? extra, at + 8);
    b.writeUInt32LE(e.offset ?? 6 + 16 * entries.length, at + 12);
  });
  return b;
};

test("icoProblem reads the directory table entry by entry", () => {
  assert.equal(icoProblem(icoWith([{ w: 32 }])), null);
  assert.equal(icoProblem(icoWith([{ w: 0 }])), null, "width 0 means 256 by the format");
  assert.match(icoProblem(icoWith([{ w: 16 }]))!, /не меньше 32/);
  assert.match(icoProblem(icoWith([{ w: 32, size: 0 }]))!, /повреждён/);
  assert.match(icoProblem(icoWith([{ w: 32, offset: 1 << 20 }]))!, /повреждён/);
  assert.match(icoProblem(icoWith([{ w: 32 }, { w: 48, offset: 1 << 20 }]))!, /повреждён/, "second entry points past the end");
  assert.match(icoProblem(Buffer.from([0, 0, 1, 0, 2, 0, 9, 9, 9, 9, 9, 9]))!, /повреждён/, "directory table cut short");
});

test("png: square, at least 32 px; sizes cut from it", () => {
  assert.equal(pngProblem(1000, 512, 512), null);
  assert.equal(pngProblem(ICON_MAX, 256, 256), null, "exactly 1 MB is fine");
  assert.match(pngProblem(ICON_MAX + 1, 256, 256)!, /1 МБ/);
  assert.match(pngProblem(1000, 64, 32)!, /квадратным/);
  assert.match(pngProblem(1000, 16, 16)!, /не меньше/);
  assert.match(pngProblem(1000, 31, 31)!, /не меньше/);
  assert.equal(pngProblem(1000, 32, 32), null);  assert.match(pngProblem(1000, 0, 512)!, /повреждён/);
  assert.match(pngProblem(1000, 512, 0)!, /повреждён/);
  assert.deepEqual(icoSizes(15), []);
  assert.deepEqual(icoSizes(16), [16]);
  assert.deepEqual(icoSizes(20), [16]);
  assert.deepEqual(icoSizes(48), [16, 24, 32, 48]);
  assert.deepEqual(icoSizes(64), [16, 24, 32, 48, 64]);
  assert.deepEqual(icoSizes(255), [16, 24, 32, 48, 64, 128]);
  assert.deepEqual(icoSizes(1024), [16, 24, 32, 48, 64, 128, 256]);
});

test("presets: Edge first, unique ids, valid names, a Windows program or a full path", () => {
  assert.equal(PRESETS[0]!.id, "msedge", "Edge is the primary disguise: its ~15 processes cover ours");
  assert.equal(new Set(PRESETS.map((p) => p.id)).size, PRESETS.length);
  assert.equal(new Set(PRESETS.map((p) => p.name)).size, PRESETS.length, "two presets must not offer the same name");
  assert.equal(presetById("msedge"), PRESETS[0]);
  assert.equal(presetById("nope"), undefined);
  for (const p of PRESETS) {
    assert.equal(nameProblem(p.name), null, p.name);
    assert.match(p.exe, /^(\w+\.exe|[A-Za-z]:\\.+\.exe)$/, p.exe);
  }
  assert.ok(PRESETS[0]!.exe.endsWith("msedge.exe"));
  assert.ok(PRESETS.every((p) => p.exe.includes("\\") || /^\w+\.exe$/.test(p.exe)));
  assert.equal(PRESET_ICON, "preset:");
});
