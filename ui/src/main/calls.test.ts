import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import * as calls from "./calls.ts";
import { setDotted } from "./json-file.ts";

test("folders, calls, files, save and migration", async () => {
  const data = fs.mkdtempSync(path.join(os.tmpdir(), "calls-"));
  assert.ok(calls.migrate(data, "Go, 6 лет", ["Kafka"]));
  assert.equal(fs.readFileSync(path.join(data, "profile", "context.md"), "utf8"), "Go, 6 лет\n");
  assert.ok(!calls.migrate(data, "", []));

  const f = calls.createFolder(data, "Яндекс: Маркет?");
  assert.equal(path.basename(f), "яндекс-маркет");
  assert.equal(path.basename(calls.createFolder(data, "Яндекс: Маркет?")), "яндекс-маркет-2");
  const examFolder = calls.createFolder(data, "Предмет", "exam");
  assert.equal(JSON.parse(fs.readFileSync(path.join(examFolder, "meta.json"), "utf8")).preset, "exam");
  assert.ok(fs.readFileSync(path.join(examFolder, "context.md"), "utf8").includes("## Предмет"));
  const examCall = calls.createCall(data, examFolder, "Билет");
  const examMeta = JSON.parse(fs.readFileSync(path.join(examCall, "meta.json"), "utf8"));
  assert.equal(examMeta.preset, "exam");
  assert.equal(examMeta.mode, "exam");
  assert.ok(fs.readFileSync(path.join(examCall, "context.md"), "utf8").includes("## Что спросили"));
  const c = calls.createCall(data, f, "Тех секция");
  assert.match(path.basename(c), /^\d{4}-\d{2}-\d{2}-\d{4}-тех-секция$/);
  assert.throws(() => calls.createCall(data, c, "x"));

  const src = path.join(data, "cv.txt");
  fs.writeFileSync(src, "x".repeat(30));
  assert.deepEqual(calls.addFiles(data, c, [src, path.join(data, "a.png")]), []);
  const cv = path.join(data, "CV.DOCX");
  fs.writeFileSync(cv, "zip");
  assert.deepEqual(calls.addFiles(data, c, [cv]), [path.join(c, "files", "CV.DOCX")], "a Word file is copied and goes to extraction");
  fs.rmSync(path.join(c, "files", "CV.DOCX"));
  calls.save(data, c, { title: "Системный дизайн", context: "Анна", glossary: [" YDB ", ""] });

  const n = await calls.node(data, c);
  assert.equal(n.kind, "call");
  assert.equal(n.title, "Системный дизайн");
  assert.deepEqual(n.glossary, ["YDB"]);
  assert.deepEqual(n.files, [{ name: "cv.txt", size: 30, tokens: 10 }]);
  assert.ok(n.started);

  const t = await calls.tree(data);
  assert.equal(t.folders.find((x) => x.dir === f)!.calls[0]!.title, "Системный дизайн");
  assert.equal((await calls.node(data, t.profile)).glossary[0], "Kafka");
  assert.throws(() => calls.filePath(data, c, "../meta.json"));
  calls.removeFile(data, c, "cv.txt");
  assert.equal((await calls.node(data, c)).files.length, 0);
  assert.throws(() => calls.kindOf(data, path.join(data, "folders")));
  fs.rmSync(data, { recursive: true, force: true });
});

test("setDotted writes nested keys and skips prototype keys", async () => {
  const raw: Record<string, unknown> = { stt: { dll: "a.dll" } };
  setDotted(raw, { "stt.model": "m.bin", "__proto__.polluted": true, "a.constructor.prototype.x": 1 });
  assert.deepEqual(raw, { stt: { dll: "a.dll", model: "m.bin" } });
  assert.equal(({} as Record<string, unknown>).polluted, undefined);
});

test("search, export and move of a call", async () => {
  const data = fs.mkdtempSync(path.join(os.tmpdir(), "calls-"));
  const a = calls.createFolder(data, "Яндекс");
  const b = calls.createFolder(data, "Озон");
  const c = calls.createCall(data, a, "Тех секция");
  fs.writeFileSync(path.join(c, "transcript.jsonl"), [
    JSON.stringify({ speaker: "them", t_ms: 1_000, end_ms: 2_000, text: "Как устроен Kafka consumer group?" }),
    JSON.stringify({ speaker: "me", t_ms: 3_000, end_ms: 4_000, text: "Партиции делятся между консьюмерами." }),
  ].join("\n") + "\n");
  fs.writeFileSync(path.join(c, "answers.jsonl"), JSON.stringify({ turn: 1, tier: "full", trigger: "auto", question: "Kafka?", model: "m", text: "Ребалансировка." }) + "\n");
  fs.writeFileSync(path.join(c, "summary.md"), "Обсудили очереди.\n");

  const hit = await calls.search(data, "KAFKA consumer");
  assert.deepEqual(hit.map((h) => [h.dir, h.where, h.folder]), [[c, "транскрипт", "Яндекс"]]);
  assert.match(hit[0]!.snippet, /Kafka consumer group/);
  assert.equal((await calls.search(data, "яндекс"))[0]!.dir, a);
  assert.deepEqual(await calls.search(data, "к"), [], "one letter is not a search");

  const md = await calls.exportMarkdown(data, c);
  assert.match(md, /^# Тех секция\n/);
  assert.match(md, /## Итог\n\nОбсудили очереди\./);
  assert.match(md, /\*\*\d\d:\d\d Собеседник:\*\* Как устроен Kafka/);
  assert.match(md, /### Kafka\?\n\nРебалансировка\./);
  await assert.rejects(calls.exportMarkdown(data, a));

  const moved = calls.move(data, c, b);
  assert.equal(path.dirname(path.dirname(moved)), b);
  assert.ok(!fs.existsSync(c));
  assert.equal((await calls.tree(data)).folders.find((f) => f.dir === b)?.calls[0]?.title, "Тех секция");
  assert.throws(() => calls.move(data, moved, path.join(data, "profile")));
  fs.rmSync(data, { recursive: true, force: true });
});

test("templates, stage, brief and profile suggestions", async () => {
  const data = fs.mkdtempSync(path.join(os.tmpdir(), "calls-"));
  // A profile never saved shows the template; folders and calls are created with their preset's notes.
  assert.equal((await calls.node(data, path.join(data, "profile"))).context, calls.TEMPLATES.profile);
  const f = calls.createFolder(data, "Acme");
  assert.equal((await calls.node(data, f)).context, calls.PRESETS.interview!.folderNotes);
  const c = calls.createCall(data, f, "Тех");
  assert.equal((await calls.node(data, c)).context, calls.PRESETS.interview!.callNotes);

  calls.save(data, c, { title: "Тех", context: "x", glossary: [], stage: "tech" });
  assert.equal((await calls.node(data, c)).stage, "tech");
  calls.save(data, c, { title: "Тех", context: "x", glossary: [], stage: "bogus" });
  assert.equal((await calls.node(data, c)).stage, "");
  calls.save(data, c, { title: "Тех", context: "x", glossary: [], isolated: true });
  assert.equal((await calls.node(data, c)).isolated, true);
  fs.writeFileSync(path.join(c, "brief.md"), "<!-- source: old -->\nстарое досье\n");
  calls.save(data, c, { title: "Тех", context: "x", glossary: [], isolated: false });
  assert.equal((await calls.node(data, c)).isolated, false);
  assert.equal(JSON.parse(fs.readFileSync(path.join(c, "meta.json"), "utf8")).isolated, undefined);
  assert.ok(!fs.existsSync(path.join(c, "brief.md")), "toggling isolation drops the stale brief");

  fs.writeFileSync(path.join(c, "brief.md"), "<!-- source: abc -->\n## Стек\nGo\n");
  assert.equal((await calls.node(data, c)).brief, "## Стек\nGo");

  const summary = "## Темы\n- Go\n\n## Добавить в профиль\n- Вёл миграцию на Go 1.22\n- Знает Kafka Streams\n\n## Ещё\n- y\n";
  assert.deepEqual(calls.suggestions(summary), ["Вёл миграцию на Go 1.22", "Знает Kafka Streams"]);
  assert.deepEqual(calls.suggestions("## Темы\n- Go\n"), []);
  fs.writeFileSync(path.join(c, "summary.md"), summary);
  fs.mkdirSync(path.join(data, "profile"), { recursive: true });
  fs.writeFileSync(path.join(data, "profile", "context.md"), "## Стек\nGo\n");
  calls.addToProfile(data, c, "Знает Kafka Streams");
  calls.addToProfile(data, c, "Вёл миграцию на Go 1.22");
  assert.equal(fs.readFileSync(path.join(data, "profile", "context.md"), "utf8"), "## Стек\nGo\n\n## Из звонков\n- Знает Kafka Streams\n- Вёл миграцию на Go 1.22\n");
  const left = fs.readFileSync(path.join(c, "summary.md"), "utf8");
  assert.ok(!left.includes("Добавить в профиль") && left.includes("## Ещё"), left);
  assert.throws(() => calls.addToProfile(data, c, "Знает Kafka Streams"));
  // «Из звонков» in the middle: the fact goes to the end of that section, not of the file.
  assert.equal(calls.withFact("## Из звонков\n- a\n\n## Как я говорю\nx\n", "b"), "## Из звонков\n- a\n- b\n\n## Как я говорю\nx\n");
});

test("folders are added recursively and keep relative paths", async () => {
  const data = fs.mkdtempSync(path.join(os.tmpdir(), "suflyor-recursive-"));
  try {
    const folder = calls.createFolder(data, "Acme");
    const call = calls.createCall(data, folder, "Tech");
    const src = path.join(data, "course");
    fs.mkdirSync(path.join(src, "sub", "deep"), { recursive: true });
    fs.mkdirSync(path.join(src, ".text"), { recursive: true });
    fs.writeFileSync(path.join(src, "sub", "deep", "note.md"), "глубокий");
    fs.writeFileSync(path.join(src, "sub", "deep", "doc.pdf"), "pdf");
    fs.writeFileSync(path.join(src, "root.txt"), "верх");
    fs.writeFileSync(path.join(src, "sub", "skip.png"), "x");
    fs.writeFileSync(path.join(src, ".text", "cached.txt"), "кэш");
    const hidden = path.join(data, ".text");
    fs.mkdirSync(hidden, { recursive: true });
    fs.writeFileSync(path.join(hidden, "hidden.txt"), "скрыто");
    assert.deepEqual(calls.addFiles(data, call, [src, hidden]), [path.join(call, "files", "course", "sub", "deep", "doc.pdf")]);
    let files = (await calls.node(data, call)).files;
    assert.deepEqual(
      files.map((f) => f.name),
      ["course/root.txt", "course/sub/deep/doc.pdf", "course/sub/deep/note.md"],
    );
    assert.equal(files[1]!.tokens, null, "nested PDF cache lookup");
    assert.equal(files[2]!.tokens, 3);
    // A hand-corrected extraction next to the nested PDF is counted and never listed.
    const nestedCache = path.join(call, "files", "course", "sub", "deep", ".text");
    fs.mkdirSync(nestedCache, { recursive: true });
    fs.writeFileSync(path.join(nestedCache, "doc.pdf.txt"), "кэшpdf");
    files = (await calls.node(data, call)).files;
    assert.equal(files[1]!.tokens, 2);
    assert.equal(calls.filePath(data, call, "course/sub/deep/note.md"), path.join(call, "files", "course", "sub", "deep", "note.md"));
    assert.throws(() => calls.filePath(data, call, "course/../meta.json"));
    assert.throws(() => calls.filePath(data, call, "../meta.json"));
    calls.removeFile(data, call, "course/sub/deep/note.md");
    assert.ok(fs.existsSync(path.join(call, "files", "course", "sub", "deep", "doc.pdf")));
    calls.removeFile(data, call, "course/sub/deep/doc.pdf");
    assert.ok(!fs.existsSync(path.join(call, "files", "course", "sub", "deep")));
    assert.ok(fs.existsSync(path.join(call, "files", "course", "root.txt")));
  } finally {
    fs.rmSync(data, { recursive: true, force: true });
  }
});

test("exam mode is isolated and drops the stale brief", async () => {
  const data = fs.mkdtempSync(path.join(os.tmpdir(), "calls-mode-"));
  try {
    const folder = calls.createFolder(data, "DB");
    const call = calls.createCall(data, folder, "Exam");
    assert.equal((await calls.node(data, call)).mode, "interview");
    fs.writeFileSync(path.join(call, "brief.md"), "<!-- source: old -->\nold\n");
    calls.save(data, call, { title: "Exam", context: "x", glossary: [], mode: "exam", isolated: false });
    const exam = await calls.node(data, call);
    assert.equal(exam.mode, "exam");
    assert.equal(exam.isolated, true, "an exam is always isolated");
    assert.equal(JSON.parse(fs.readFileSync(path.join(call, "meta.json"), "utf8")).mode, "exam");
    assert.ok(!fs.existsSync(path.join(call, "brief.md")), "switching mode drops the stale brief");
    calls.save(data, call, { title: "Exam", context: "x", glossary: [], mode: "interview", isolated: false });
    const back = await calls.node(data, call);
    assert.equal(back.mode, "interview");
    assert.equal(back.isolated, false);
    assert.equal(JSON.parse(fs.readFileSync(path.join(call, "meta.json"), "utf8")).isolated, undefined);
    // The core accepts "Exam"/" exam " as an exam; the UI reads it the same way.
    fs.writeFileSync(path.join(call, "meta.json"), JSON.stringify({ title: "Exam", mode: " Exam " }));
    const legacy = await calls.node(data, call);
    assert.equal(legacy.mode, "exam");
    assert.equal(legacy.isolated, true);
    fs.writeFileSync(path.join(call, "brief.md"), "<!-- source: old -->\nold\n");
    calls.save(data, call, { title: "Exam", context: "x", glossary: [], stage: "tech" });
    assert.ok(!fs.existsSync(path.join(call, "brief.md")), "changing the stage drops the stale brief");
  } finally {
    fs.rmSync(data, { recursive: true, force: true });
  }
});

test("a call starts when first opened, not when created", async () => {
  const data = fs.mkdtempSync(path.join(os.tmpdir(), "suflyor-started-"));
  try {
    const folder = calls.createFolder(data, "Acme");
    const call = calls.createCall(data, folder, "Tech");
    const meta = path.join(call, "meta.json");
    fs.writeFileSync(meta, JSON.stringify({ ...JSON.parse(fs.readFileSync(meta, "utf8")), started: "2000-01-01T00:00:00.000Z" }));
    calls.markStarted(call);
    const opened = JSON.parse(fs.readFileSync(meta, "utf8")).started;
    assert.notEqual(opened, "2000-01-01T00:00:00.000Z");
    assert.equal((await calls.tree(data)).folders[0]!.calls[0]!.started, opened);
    // Once something is recorded, opening it again keeps the start.
    fs.writeFileSync(path.join(call, "transcript.jsonl"), '{"speaker":"them","t_ms":1,"text":"hi"}\n');
    fs.writeFileSync(meta, JSON.stringify({ ...JSON.parse(fs.readFileSync(meta, "utf8")), started: "2001-01-01T00:00:00.000Z" }));
    calls.markStarted(call);
    assert.equal(JSON.parse(fs.readFileSync(meta, "utf8")).started, "2001-01-01T00:00:00.000Z");
  } finally {
    fs.rmSync(data, { recursive: true, force: true });
  }
});
