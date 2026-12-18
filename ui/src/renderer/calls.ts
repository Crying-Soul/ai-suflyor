import type { CallInfo, CallMode, CallsTree, GlossaryPart, NodeData, NodeKind } from "../shared/protocol";
import { PRESETS } from "../shared/protocol";
import { $, api, askConfirm, el, guardPopups } from "./common";
import { render as md } from "./md";

const treeEl = $("tree");
const pane = $("pane");
const viewer = $<HTMLDialogElement>("viewer");

let tree!: CallsTree;
let current: NodeData | null = null;
/** The call the core has open now (its context is in use and its transcript is being saved). */
let live: CallInfo | null = null;
let dirty = false;
/** Calls whose summary is being written: no «Продолжить звонок» until it is in. */
const summarizing = new Set<string>();
/** Saves the form on show (set by renderPane). */
let saveForm: () => Promise<void> = async () => {};
/** The form's values as typed, for a re-render that must keep unsaved edits. */
let typed: (() => Pick<NodeData, "title" | "context" | "glossary" | "stage" | "mode" | "isolated">) | null = null;

/** The interview stages of a call (meta.json `stage`), as the select offers them. */
const STAGE_LABEL: [string, string][] = [
  ["", "Не указан"],
  ["hr", "HR-скрининг"],
  ["tech", "Техническое"],
  ["system_design", "System design"],
  ["final", "Финальное"],
];

/** Call modes (meta.json `mode`): exam answers from subject materials and is always isolated. */
const MODE_LABEL: [CallMode, string][] = [
  ["interview", "Интервью"],
  ["exam", "Экзамен / тест"],
];

const KIND_NOTE: Record<NodeKind, string> = {
  profile: "Общий для всех звонков: кто вы, опыт, стек, чем гордитесь. Сюда же резюме.",
  folder: "Компания или проект: продукт, вакансия, команда, что важно им. Звонки ниже видят этот контекст и итоги прошлых звонков.",
  call: "Этот звонок: с кем, о чём, план, вопросы, которые хотите задать.",
};

const fmtSize = (n: number) => (n < 1024 * 1024 ? `${Math.max(1, Math.round(n / 1024))} КБ` : `${(n / 1024 / 1024).toFixed(1).replace(".", ",")} МБ`);
const fmtTokens = (n: number) => `≈${n.toLocaleString("ru-RU")} ток.`;

function fail(e: unknown): void {
  const msg = e instanceof Error ? e.message.replace(/^Error invoking remote method '[^']+': (Error: )?/, "") : String(e);
  setState("error", msg);
}

function setState(kind: "" | "pending" | "done" | "warn" | "error", text: string): void {
  const s = document.getElementById("save-state");
  if (!s) return;
  s.className = kind;
  s.textContent = text;
}

// ---------- tree ----------

function treeButton(dir: string, label: string, sub = ""): HTMLButtonElement {
  const b = el("button");
  b.type = "button";
  b.dataset.dir = dir;
  b.append(el("span", "label", label));
  if (sub) b.append(el("span", "sub", sub));
  if (live?.dir === dir) b.append(el("span", "live", "идёт"));
  if (current?.dir === dir) b.setAttribute("aria-current", "true");
  b.onclick = () => select(dir);
  return b;
}

async function loadTree(): Promise<void> {
  tree = await api.calls.tree();
  $("data-dir").textContent = tree.dataDir;
  const items: HTMLElement[] = [el("li", "", ""), ...tree.folders.map(() => el("li", "folder"))];
  items[0]!.append(treeButton(tree.profile, "Обо мне"));
  tree.folders.forEach((f, i) => {
    const ul = el("ul", "calls");
    ul.replaceChildren(...f.calls.map((c) => {
      const li = el("li");
      li.append(treeButton(c.dir, c.title, callDate(c.dir, c.started)));
      return li;
    }));
    if (!f.calls.length) ul.append(el("li", "empty", "Звонков нет: «Новый звонок» в папке"));
    items[i + 1]!.append(treeButton(f.dir, f.title), ul);
  });
  if (!tree.folders.length) items.push(el("li", "empty", "Создайте папку компании, в ней звонок: так транскрипт и итог сохранятся"));
  treeEl.replaceChildren(...items);
}

/** When the call started (meta.json `started`, set when it is first opened), else its name's date: "05.11, 12:00". */
function callDate(dir: string, started?: string): string {
  if (started) {
    const d = new Date(started);
    const p = (n: number) => String(n).padStart(2, "0");
    return `${p(d.getDate())}.${p(d.getMonth() + 1)}, ${p(d.getHours())}:${p(d.getMinutes())}`;
  }
  const m = /(\d{4})-(\d{2})-(\d{2})-(\d{2})(\d{2})-[^\\/]*$/.exec(dir);
  return m ? `${m[3]}.${m[2]}, ${m[4]}:${m[5]}` : "";
}

// ---------- the node pane ----------

async function select(dir: string): Promise<void> {
  if (dirty && current?.dir !== dir && !(await askConfirm("Перейти без сохранения изменений?", "Перейти", "Отмена", true))) return;
  try {
    current = await api.calls.node(dir);
  } catch (e) {
    fail(e);
    return;
  }
  dirty = false;
  for (const b of treeEl.querySelectorAll<HTMLButtonElement>("button")) {
    if (b.dataset.dir === dir) b.setAttribute("aria-current", "true");
    else b.removeAttribute("aria-current");
  }
  renderPane(current);
}

function field(label: string, control: HTMLElement, hint = ""): HTMLElement {
  const id = `f-${label.replace(/\s+/g, "-")}`;
  control.id = id;
  const l = el("label", "", label);
  l.htmlFor = id;
  const body = el("div", "control");
  body.append(control);
  if (hint) body.append(el("p", "hint", hint));
  const f = el("div", "field");
  f.append(l, body);
  return f;
}

function button(text: string, cls: string, onclick: () => unknown): HTMLButtonElement {
  const b = el("button", cls, text);
  b.type = "button";
  b.onclick = () => {
    Promise.resolve(onclick()).catch(fail);
  };
  return b;
}

/** The mode select and its reader (`undefined` for non-call nodes). */
function modeSelect(n: NodeData): [HTMLSelectElement, () => CallMode | undefined] {
  const s = el("select", "select");
  const current = n.mode ?? "interview";
  s.append(...MODE_LABEL.map(([v, label]) => Object.assign(el("option", "", label), { value: v, selected: v === current })));
  return [s, () => (n.kind === "call" ? (s.value === "exam" ? "exam" : "interview") : undefined)];
}

/** The stage select and its reader (`undefined` for non-call nodes). */
function stageSelect(n: NodeData): [HTMLSelectElement, () => string | undefined] {
  const s = el("select", "select");
  s.append(...STAGE_LABEL.map(([v, label]) => Object.assign(el("option", "", label), { value: v, selected: v === (n.stage ?? "") })));
  return [s, () => (n.kind === "call" ? s.value : undefined)];
}

/** The isolated-call switch, its reader, setter and disabled state (`undefined` for non-call nodes). */
function isolatedSwitch(n: NodeData, changed: () => void) {
  const b = el("button", { type: "button", className: "switch", textContent: n.isolated ? "Вкл." : "Выкл." });
  b.setAttribute("role", "switch");
  b.setAttribute("aria-checked", String(n.isolated === true));
  b.onclick = () => {
    if (b.disabled) return;
    const on = b.getAttribute("aria-checked") !== "true";
    b.setAttribute("aria-checked", String(on));
    b.textContent = on ? "Вкл." : "Выкл.";
    changed();
  };
  const set = (on: boolean) => {
    b.setAttribute("aria-checked", String(on));
    b.textContent = on ? "Вкл." : "Выкл.";
  };
  const disable = (off: boolean) => {
    b.disabled = off;
  };
  return [b, () => (n.kind === "call" ? b.getAttribute("aria-checked") === "true" : undefined), set, disable] as const;
}

/** Start/stop/summary actions and the call tools of the pane head. */
function paneActions(n: NodeData, isLive: boolean): [HTMLDivElement, HTMLDivElement] {
  const actions = el("div", "pane-actions");
  const tools = el("div", "pane-tools");
  if (n.kind === "call") {
    if (isLive) {
      actions.append(
        button("Завершить звонок", "btn", () => {
          summarizing.add(n.dir);
          api.send({ cmd: "close_call" });
          setState("pending", "Звонок завершён. Пишу итог…");
        }),
        el("span", "live-note", "Идёт: транскрипт и ответы сохраняются сюда"),
      );
    } else if (summarizing.has(n.dir)) {
      actions.append(el("span", "live-note", "Пишу итог… Продолжить звонок можно, когда он будет готов."));
    } else {
      actions.append(button(n.transcript?.length ? "Продолжить звонок" : "Начать звонок", "btn", () => start(n)));
      if (n.transcript?.length) {
        actions.append(
          button(n.summary?.trim() ? "Повторить итог" : "Написать итог", "btn-ghost", () => {
            summarizing.add(n.dir);
            api.send({ cmd: "summarize", dir: n.dir });
            renderPane(dirty && typed ? { ...n, ...typed() } : n);
            setState("pending", "Пишу итог…");
          }),
        );
      }
    }
    tools.append(
      button("Предпросмотр контекста", "tool", () => preview(n)),
      button("Экспорт в Markdown", "tool", async () => {
        if (!(await nativeDialogOk())) return;
        api.calls.exportMd(n.dir).then((p) => p && setState("done", `Сохранено: ${p}`)).catch(fail);
      }),
    );
  } else if (n.kind === "folder") {
    actions.append(
      button("Новый звонок", "btn", async () => select(await api.calls.createCall(n.dir, "Новый звонок")).then(loadTree)),
    );
  } else {
    tools.append(button("Предпросмотр контекста", "tool", () => preview(n)));
  }
  return [actions, tools];
}

function renderPane(n: NodeData): void {
  const head = el("header", "pane-head");
  const h = el("h2", "", n.title);
  const kindBase = n.kind === "profile" ? "Для всех звонков" : n.kind === "folder" ? "Папка" : n.started ? `Звонок от ${new Date(n.started).toLocaleString("ru-RU", { dateStyle: "long", timeStyle: "short" })}` : "Звонок";
  const presetLabel = n.preset ? PRESETS[n.preset]?.label : undefined;
  const kindText = (mode = n.mode ?? "interview", isolated = n.isolated === true) =>
    kindBase + (n.kind === "call" ? (mode === "exam" ? " · экзамен · изолированный" : isolated ? " · изолированный" : "") : "") + (presetLabel ? ` · пресет «${presetLabel}»` : "");
  const kindEl = el("p", "kind", kindText());
  const need = n.preset && n.files.length === 0 && !n.inheritedFiles ? PRESETS[n.preset]?.checklist.join(", ") : "";
  head.append(kindEl, h, el("p", "hint", KIND_NOTE[n.kind] + (need ? ` Что загрузить: ${need}.` : "")));

  const isLive = n.kind === "call" && live?.dir === n.dir;
  const [actions, tools] = paneActions(n, isLive);
  head.append(...[actions, tools].filter((x) => x.childElementCount));

  const form = Object.assign(el("form", "node-form"), { autocomplete: "off" });
  const title = Object.assign(el("input", "input"), { type: "text", value: n.title, required: true });
  const notes = Object.assign(el("textarea", "textarea notes"), { value: n.context, rows: 9 });
  const glossary = Object.assign(el("textarea", "textarea"), { value: n.glossary.join("\n"), rows: 4 });
  const [mode, modeValue] = modeSelect(n);
  const [stage, stageValue] = stageSelect(n);
  const [isolated, isolatedValue, setIsolated, disableIsolation] = isolatedSwitch(n, () => {
    dirty = true;
    setState("pending", "Есть несохранённые изменения");
  });
  const st = { wasExam: (n.mode ?? "interview") === "exam", interviewIsolation: !((n.mode ?? "interview") === "exam") && n.isolated === true };
  const syncMode = (initial = false) => {
    const exam = modeValue() === "exam";
    if (!initial) {
      if (exam === st.wasExam) return;
      if (exam) {
        st.interviewIsolation = isolatedValue() === true;
        setIsolated(true);
      } else setIsolated(st.interviewIsolation);
      st.wasExam = exam;
      markDirty();
    } else if (exam) setIsolated(true);
    disableIsolation(exam);
    stage.disabled = exam;
  };
  mode.onchange = () => syncMode();
  if (n.kind === "call") syncMode(true);
  typed = () => ({ title: title.value, context: notes.value, glossary: glossary.value.split("\n"), stage: stageValue(), mode: modeValue(), isolated: isolatedValue(), ...(n.kind === "folder" ? { preset: presetValue() } : {}) });
  const markDirty = () => {
    dirty = true;
    setState("pending", "Есть несохранённые изменения");
  };
  const [preset, presetValue] = presetSelect(n, notes, markDirty);
  if (n.kind !== "profile") form.append(field("Название", title));
  if (n.kind === "folder") form.append(field("Пресет", preset, "Шаблон заметок и режим, которые звонки папки наследуют при создании. Смена пресета переписывает шаблон заметок, пока заметки не менялись."));
  if (n.kind === "call") {
    form.append(
      field("Режим", mode, "Экзамен отвечает строго по материалам звонка и папки и всегда изолирован: «Обо мне» и прошлые звонки не подключаются."),
      field("Этап", stage, "Только для интервью. Подсказки делают акцент этапа: HR — мотивация и условия, техническое — точность и компромиссы."),
      field("Изолированный звонок", isolated, "Только этот звонок и папка проекта: «Обо мне», прошлые звонки и глобальный глоссарий не подключаются. В экзамене включён всегда."),
    );
  }
  form.append(
    field("Заметки", notes, "Markdown. Claude читает это перед каждым ответом."),
    field("Глоссарий", glossarySection(n, glossary, markDirty), "Свои термины — чипами («Списком» — по одному в строке). Папка, профиль и подобранные из файлов — только читаются."),
    filesField(n),
  );
  form.addEventListener("input", markDirty);
  saveForm = async () => {
    const nextMode = modeValue() ?? "interview";
    const iso = n.kind === "call" && (nextMode === "exam" || isolatedValue() === true);
    const prevMode = n.mode ?? "interview";
    const prevIso = n.kind === "call" && (prevMode === "exam" || n.isolated === true);
    const changed = n.kind === "call" && (nextMode !== prevMode || iso !== prevIso);
    await api.calls.save(n.dir, {
      title: title.value,
      context: notes.value,
      glossary: glossary.value.split("\n"),
      stage: stageValue(),
      mode: modeValue(),
      isolated: n.kind === "call" ? iso : undefined,
      preset: presetValue(),
    });
    dirty = false;
    n.title = n.kind === "profile" ? n.title : title.value.trim() || n.title;
    n.context = notes.value;
    n.mode = n.kind === "call" ? nextMode : undefined;
    n.isolated = n.kind === "call" ? iso : undefined;
    if (changed) n.brief = undefined;
    // The pane may have been re-rendered from a temporary copy on a live event: keep `current` in sync
    // so the next save or re-render does not revert the switch/notes.
    if (current?.dir === n.dir) {
      current.title = n.title;
      current.context = n.context;
      current.mode = n.mode;
      current.isolated = n.isolated;
      if (changed) current.brief = undefined;
    }
    h.textContent = n.title;
    kindEl.textContent = kindText(nextMode, iso);
    await loadTree();
    // Toggling isolation or mode invalidates the brief: show the call without the stale one.
    if (changed && current?.dir === n.dir) await select(n.dir);
    setState("done", live?.dir || n.kind === "profile" ? "Сохранено. Контекст обновлён." : "Сохранено.");
  };
  form.addEventListener("submit", (e) => {
    e.preventDefault();
    saveForm().catch(fail);
  });

  const footer = el("footer", "actions");
  const save = el("button", "btn", "Сохранить");
  save.type = "submit";
  form.id = "node-form";
  save.setAttribute("form", "node-form");
  const state = el("span");
  state.id = "save-state";
  state.setAttribute("role", "status");
  footer.append(state);
  if (n.kind === "call") footer.append(button("Перенести", "btn-ghost", () => moveCall(n, isLive)));
  if (n.kind !== "profile") footer.append(button(n.kind === "folder" ? "Удалить папку" : "Удалить звонок", "btn-ghost", () => remove(n)));
  footer.append(save);

  const body = el("div", "pane-body");
  body.append(head);
  if (n.kind === "call") {
    // A finished call is mostly read for its summary: that goes first.
    const [summary, log] = callRecord(n);
    if (n.summary?.trim()) body.append(summary, form, log);
    else body.append(rehearsal(n), form, summary, log);
  } else body.append(form);
  pane.replaceChildren(body, footer);
}

/** The folder's role preset; switching swaps the notes template while the notes hold the old one verbatim. */
function presetSelect(n: NodeData, notes: HTMLTextAreaElement, onChange: () => void): [HTMLSelectElement, () => string | undefined] {
  const s = el("select", "select");
  const cur = n.preset ?? "";
  const options: [string, string][] = [["", "Без пресета"], ...Object.entries(PRESETS).map(([id, p]) => [id, p.label] as [string, string])];
  if (cur && !PRESETS[cur]) options.push([cur, cur]); // an id from a newer build: visible, so a save never resets it
  s.append(...options.map(([v, label]) => Object.assign(el("option"), { value: v, textContent: label, selected: (n.preset ?? "") === v })));
  s.onchange = () => {
    onChange();
    const p = PRESETS[s.value];
    // Re-template only untouched notes: verbatim one of the preset templates (the saved
    // n.context may be the user's own text after a save — it must never be overwritten).
    if (p && Object.values(PRESETS).some((x) => x.folderNotes === notes.value)) notes.value = p.folderNotes;
  };
  return [s, () => (n.kind === "folder" ? s.value : undefined)];
}

/** Own terms as chips (the textarea stays the save-form source); other layers are read-only rows.
 *  A pinned auto term moves into own terms: on the next save the core counts it as declared. */
function glossarySection(n: NodeData, glossary: HTMLTextAreaElement, onChange: () => void): HTMLDivElement {
  const wrap = el("div", "glossary");
  const chipsEl = el("div", "chips");
  const rows = el("div", "glossary-rows");
  let listMode = false;
  glossary.hidden = true;
  const own = (): string[] => glossary.value.split("\n").map((t) => t.trim()).filter(Boolean);
  const setOwn = (terms: string[]): void => {
    glossary.value = terms.join("\n");
    render();
    onChange();
  };
  const addBox = Object.assign(el("input", "chip-add"), { type: "text", placeholder: "+ термин", "aria-label": "Добавить термин глоссария" });
  const chipEl = (term: string, removable = false): HTMLElement => {
    const c = el("span", "chip", term);
    if (!removable) return c;
    const x = el("button", "chip-x", "×");
    x.type = "button";
    x.setAttribute("aria-label", `Убрать термин «${term}»`);
    x.onclick = () => setOwn(own().filter((v) => v !== term));
    c.append(x);
    return c;
  };
  addBox.addEventListener("keydown", (e) => {
    if (e.key !== "Enter") return;
    e.preventDefault();
    const t = addBox.value.trim();
    if (t && !own().some((x) => x.toLowerCase() === t.toLowerCase())) setOwn([...own(), t]);
    addBox.value = "";
  });
  const listBtn = button("Списком", "tool", () => {
    listMode = !listMode;
    glossary.hidden = !listMode;
    listBtn.textContent = listMode ? "Чипами" : "Списком";
  });
  const ownLayer: GlossaryPart["layer"] = n.kind === "call" ? "call" : n.kind === "folder" ? "folder" : "profile";
  const CAPTIONS: Partial<Record<GlossaryPart["layer"], string>> = { auto: "Из файлов ≈", config: "Общие", folder: "Папка", profile: "Профиль" };
  const caption = (layer: GlossaryPart["layer"]): string => (layer === ownLayer ? "" : CAPTIONS[layer] ?? "");
  const render = (): void => {
    rows.replaceChildren();
    chipsEl.replaceChildren(...own().map((t) => chipEl(t, true)));
    chipsEl.append(addBox);
    for (const p of parts) {
      const cap = caption(p.layer);
      if (!cap) continue;
      rows.append(el("p", "gloss-row", el("span", "gloss-cap", cap), ...p.terms.map((t) => chipEl(t))));
    }
  };
  let parts: GlossaryPart[] = [];
  void api.calls.glossary(n.dir).then((p) => {
    parts = p;
    render();
  }).catch(fail);
  render();
  wrap.append(chipsEl, rows, glossary, listBtn);
  return wrap;
}

/** An in-page dialog with a folder select; resolves to the chosen folder or null. */
function askMoveFolder(folders: CallsTree["folders"]): Promise<string | null> {
  const d = el("dialog", "confirm");
  const pick = el("select", "select");
  pick.setAttribute("aria-label", "Папка, куда перенести звонок");
  pick.append(...folders.map((f) => Object.assign(el("option", "", f.title), { value: f.dir })));
  const row = el("div", "confirm-actions");
  const cancel = el("button", "btn-ghost", "Отмена");
  cancel.type = "button";
  const ok = el("button", "btn", "Перенести");
  ok.type = "button";
  row.append(cancel, ok);
  d.append(el("p", "", "Куда перенести звонок?"), pick, row);
  document.body.append(d);
  d.showModal();
  pick.focus();
  let closed = false;
  return new Promise((resolve) => {
    const done = (v: string | null) => {
      if (closed) return;
      closed = true;
      resolve(v);
      d.classList.add("closing");
      setTimeout(() => {
        d.close();
        d.remove();
      }, 120);
    };
    cancel.onclick = () => done(null);
    ok.onclick = () => done(pick.value);
    d.addEventListener("cancel", (e) => {
      e.preventDefault();
      done(null);
    });
  });
}

/** Moves a call to another folder via a dialog; not the live call (the core writes into it). */
async function moveCall(n: NodeData, isLive: boolean): Promise<void> {
  if (isLive) {
    await askConfirm("Перенести можно после «Завершить звонок».", "Понятно", null);
    return;
  }
  const here = tree.folders.find((f) => f.calls.some((c) => c.dir === n.dir));
  const others = tree.folders.filter((f) => f !== here);
  if (!others.length) {
    await askConfirm("Перенести некуда: другой папки нет.", "Понятно", null);
    return;
  }
  const to = await askMoveFolder(others);
  if (!to) return;
  if (dirty && !(await askConfirm("Перенести без сохранения изменений?", "Перенести", "Отмена", true))) return;
  const title = others.find((f) => f.dir === to)?.title ?? "";
  try {
    const moved = await api.calls.move(n.dir, to);
    dirty = false;
    current = null;
    await loadTree();
    await select(moved);
    setState("done", `Перенесено в «${title}».`);
  } catch (err) {
    fail(err);
  }
}

/** The one «Добавить файлы» button asks files or folder where the OS cannot mix them. */
function askAddKind(): Promise<"files" | "folder" | null> {
  const d = el("dialog", "confirm");
  const row = el("div", "confirm-actions");
  const cancel = el("button", "btn-ghost", "Отмена");
  cancel.type = "button";
  const folder = el("button", "btn-ghost", "Папку…");
  folder.type = "button";
  const files = el("button", "btn", "Файлы…");
  files.type = "button";
  row.append(cancel, folder, files);
  d.append(el("p", "", "Что добавить? Папка добавится со всеми вложенными файлами."), row);
  document.body.append(d);
  d.showModal();
  files.focus();
  let closed = false;
  return new Promise((resolve) => {
    const done = (v: "files" | "folder" | null) => {
      if (closed) return;
      closed = true;
      resolve(v);
      d.classList.add("closing");
      setTimeout(() => {
        d.close();
        d.remove();
      }, 120);
    };
    cancel.onclick = () => done(null);
    folder.onclick = () => done("folder");
    files.onclick = () => done("files");
    d.addEventListener("cancel", (e) => {
      e.preventDefault();
      done(null);
    });
  });
}

function filesField(n: NodeData): HTMLElement {
  const box = el("div", "files");
  const list = el("ul", "file-list");
  for (const f of n.files) {
    const li = el("li");
    li.append(
      el("span", "name", f.name),
      el("span", "meta num", `${fmtSize(f.size)}, ${f.tokens === null ? "текст не извлечён" : fmtTokens(f.tokens)}`),
      button("Текст", "btn-ghost small", () => showFile(n, f.name)),
      button("Удалить", "btn-ghost small", async () => {
        if (!(await askConfirm(`Удалить ${f.name} из контекста?`, "Удалить", "Отмена", true))) return;
        await api.calls.removeFile(n.dir, f.name);
        await refreshFiles(n);
      }),
    );
    list.append(li);
  }
  const add = button("Добавить файлы", "btn-ghost", async () => {
    if (!(await nativeDialogOk(" Файлы и папки можно перетащить в поле без него."))) return;
    const kind = api.isMac ? "files" : await askAddKind();
    if (kind) await addFiles(n, undefined, kind === "folder");
  });
  box.append(list, add, el("p", "hint", "MD, TXT, PDF или DOCX. Папки добавляются со всеми вложенными файлами; можно перетащить сюда. Текст PDF и DOCX лежит рядом с файлом в .text и правится руками."));
  // Drop anywhere on the field.
  box.addEventListener("dragover", (e) => {
    e.preventDefault();
    box.classList.add("drop");
  });
  box.addEventListener("dragleave", () => box.classList.remove("drop"));
  box.addEventListener("drop", (e) => {
    e.preventDefault();
    box.classList.remove("drop");
    const paths = [...(e.dataTransfer?.files ?? [])].map((f) => api.pathForFile(f)).filter(Boolean);
    if (paths.length) addFiles(n, paths).catch(fail);
  });
  const f = field("Файлы", box);
  f.classList.add("files-field");
  f.querySelector("label")!.removeAttribute("for");
  return f;
}

/** Redraws only the file list: unsaved notes in the form stay. */
async function refreshFiles(n: NodeData): Promise<void> {
  n.files = (await api.calls.node(n.dir)).files;
  pane.querySelector(".files-field")?.replaceWith(filesField(n));
}

/**
 * The Windows file dialog is a separate window that capture protection does not reach (checked), so during a
 * call (likely shared) it asks first. Dropping files on the field needs no dialog.
 */
async function nativeDialogOk(hint = ""): Promise<boolean> {
  if (!(await api.calls.current())?.dir) return true;
  return askConfirm(`Идёт звонок. Окно выбора файла Windows видно в демонстрации экрана.${hint}`, "Открыть всё равно", "Отмена");
}

async function addFiles(n: NodeData, paths?: string[], folder = false): Promise<void> {
  setState("pending", folder ? "Добавляю папку…" : "Добавляю файлы…");
  let err: unknown = null;
  let added = false;
  try {
    added = folder ? await api.calls.addFolder(n.dir) : await api.calls.addFiles(n.dir, paths);
  } catch (e) {
    err = e;
  }
  // Copied files show up even when a PDF failed to extract.
  await refreshFiles(n);
  if (err) fail(err);
  else if (added) setState("done", folder ? "Папка добавлена." : "Добавлено.");
  else setState("", "");
}

/** Starts (or continues) a call: unsaved notes are saved first, another open call ends with its summary. */
async function start(n: NodeData): Promise<void> {
  if (live?.dir && live.dir !== n.dir) {
    const ok = await askConfirm(`Идёт звонок «${live.title}». Завершить его (итог запишется) и начать этот?`, "Завершить и начать");
    if (!ok) return;
    summarizing.add(live.dir);
  }
  if (dirty) await saveForm();
  api.send({ cmd: "open_call", dir: n.dir });
}

/** Summary, transcript and answers of a call, read only. */
function callRecord(n: NodeData): [HTMLElement, HTMLElement] {
  const summary = el("section", "record");
  summary.append(el("h3", "", "Итог"));
  if (n.summary?.trim()) {
    const body = el("div", "md");
    body.append(md(n.summary));
    summary.append(body);
    if (n.suggestions?.length) summary.append(profileSuggestions(n));
  } else {
    summary.append(el("p", "hint", n.transcript?.length && live?.dir !== n.dir ? "Итога нет: «Написать итог» выше. Следующие звонки этой папки получат его в контексте." : "Появится после «Завершить звонок». Следующие звонки этой папки получат его в контексте."));
  }

  const log = el("section", "record");
  const lines = n.transcript ?? [];
  log.append(el("h3", "", "Транскрипт"), el("p", "hint", lines.length ? `${lines.length} реплик, ответов: ${n.answers ?? 0}` : "Пока пусто: начните звонок."));
  if (lines.length) {
    const details = el("details");
    details.append(el("summary", "", "Показать"));
    const ol = el("ol", "lines");
    for (const l of lines) {
      const li = el("li", l.speaker);
      li.append(el("span", "who", l.speaker === "me" ? "Я" : "Собеседник"), el("span", "", l.text));
      ol.append(li);
    }
    details.append(ol);
    log.append(details);
  }
  return [summary, log];
}

/** «Добавить в профиль» of the summary: each fact goes into «Обо мне» with one click. */
function profileSuggestions(n: NodeData): HTMLElement {
  const box = el("div", "suggestions");
  box.append(el("h4", "", "Добавить в «Обо мне»"), el("p", "hint", "Факты о вас из этого звонка, которых нет в «Обо мне». Добавленный факт попадёт в раздел «Из звонков»."));
  const ul = el("ul", "suggestion-list");
  for (const fact of n.suggestions ?? []) {
    const li = el("li");
    li.append(
      el("span", "", fact),
      button("Добавить", "btn-ghost small", async () => {
        await api.calls.addToProfile(n.dir, fact);
        n.suggestions = (n.suggestions ?? []).filter((f) => f !== fact);
        li.remove();
        if (!n.suggestions.length) box.remove();
        setState("done", "Добавлено в «Обо мне».");
      }),
    );
    ul.append(li);
  }
  box.append(ul);
  return box;
}

/** «Репетиция»: the brief of a call before it starts (likely questions, gaps against the vacancy). */
function rehearsal(n: NodeData): HTMLElement {
  const box = el("section", "record rehearsal");
  box.append(el("h3", "", "Репетиция"));
  const body = el("div", "md");
  const note = el("p", "hint");
  const show = () => {
    if (n.brief) {
      body.replaceChildren(md(n.brief));
      note.textContent = "Досье по материалам: вероятные вопросы с ответами и пробелы против вакансии. Подсказки в звонке опираются на эти ответы. Файл brief.md можно править.";
    } else {
      body.replaceChildren();
      note.textContent = "Claude прочитает материалы и выпишет вероятные вопросы с ответами и пробелы против вакансии. Занимает до пары минут.";
    }
  };
  const go = button(n.brief ? "Обновить" : "Подготовить", "btn-ghost", async () => {
    if (dirty && !(await askConfirm("Готовить без сохранения изменений? Досье соберётся по сохранённым материалам.", "Готовить"))) return;
    go.disabled = true;
    setState("pending", "Готовлю досье…");
    try {
      n.brief = await api.calls.prepare(n.dir);
      show();
      go.textContent = "Обновить";
      setState("done", "Досье готово.");
    } finally {
      go.disabled = false;
    }
  });
  show();
  box.append(note, go, body);
  return box;
}

async function remove(n: NodeData): Promise<void> {
  const what = n.kind === "folder" ? `папку «${n.title}» со всеми звонками` : `звонок «${n.title}»`;
  if (!(await askConfirm(`Переместить ${what} в корзину?`, "В корзину", "Отмена", true))) return;
  await api.calls.remove(n.dir);
  current = null;
  dirty = false;
  await loadTree();
  await select(tree.profile);
}

// ---------- viewer: file text and the context preview ----------

function view(title: string, note: string, text: string): void {
  $("viewer-title").textContent = title;
  $("viewer-note").textContent = note;
  $("viewer-text").textContent = text;
  viewer.showModal();
}

async function showFile(n: NodeData, name: string): Promise<void> {
  const text = await api.calls.fileText(n.dir, name);
  const doc = /\.(pdf|docx)$/i.exec(name)?.[1]?.toUpperCase();
  view(name, doc ? `Текст, извлечённый из ${doc}. Если он кривой, поправьте файл рядом в .text.` : "", text);
}

async function preview(n: NodeData | null): Promise<void> {
  if (n && dirty) await saveForm();
  setState("pending", "Собираю контекст…");
  const out = await api.calls.preview(n && n.kind !== "profile" ? n.dir : null);
  setState("", "");
  const [stats, ...rest] = out.split("\n\n");
  view("Что получит Claude", stats!, rest.join("\n\n"));
}

$("viewer-close").onclick = () => viewer.close();
viewer.addEventListener("click", (e) => e.target === viewer && viewer.close());

// ---------- live call state ----------

api.onEvent((e) => {
  if (e.ev === "call") {
    // A call ended elsewhere (the transcript chip, another call opened) is being summarized too.
    if (live?.dir && live.dir !== e.dir) summarizing.add(live.dir);
    live = e.dir ? e : null;
    loadTree().catch(fail);
    // The live state changes the buttons; unsaved notes must survive that re-render.
    if (current) renderPane(dirty && typed ? { ...current, ...typed() } : current);
    if (e.warnings.length) {
      const more = e.warnings.length > 1 ? ` (+${e.warnings.length - 1})` : "";
      setState("warn", `${e.warnings[0]}${more}`);
    }
  } else if (e.ev === "summary") {
    summarizing.delete(e.dir);
    loadTree().catch(fail);
    if (current?.dir === e.dir) {
      // Unsaved notes survive: a dirty form is not re-rendered from disk.
      const after = () => setState(e.ok ? "done" : "error", e.ok ? "Итог записан." : `Итог не записан: ${e.error}`);
      if (dirty && typed) after();
      else select(e.dir).then(after);
    }
  } else if (e.ev === "core_down") {
    // The core died before writing the summary: stop showing «Пишу итог…».
    summarizing.clear();
    loadTree().catch(fail);
  }
});

// ---------- search ----------

const searchEl = $<HTMLInputElement>("search");
const hitsEl = $("hits");
let searchSeq = 0;
let searchTimer: ReturnType<typeof setTimeout> | undefined;
// Debounced: one keystroke must not re-read every call's files.
searchEl.addEventListener("input", () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(runSearch, 300);
});

async function runSearch(): Promise<void> {
  const q = searchEl.value.trim();
  const seq = ++searchSeq;
  const on = q.length >= 2;
  hitsEl.hidden = !on;
  treeEl.hidden = on;
  if (!on) return;
  const hits = await api.calls.search(q).catch(() => []);
  if (seq !== searchSeq) return;
  hitsEl.replaceChildren(
    ...(hits.length
      ? hits.map((h) => {
          const li = el("li");
          li.append(treeButton(h.dir, h.title, `${h.folder ? `${h.folder} · ` : ""}${h.where}: ${h.snippet}`));
          return li;
        })
      : [el("li", "empty", "Ничего не нашлось")]),
  );
}
searchEl.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && searchEl.value) {
    e.stopPropagation();
    searchEl.value = "";
    searchEl.dispatchEvent(new Event("input"));
  }
});

$("btn-new-folder").onclick = () =>
  api.calls
    .createFolder("Новая папка")
    .then(async (dir) => {
      await loadTree();
      await select(dir);
      document.querySelector<HTMLInputElement>("#f-Название")?.select();
    })
    .catch(fail);
guardPopups();

(async () => {
  const c = await api.calls.current();
  live = c?.dir ? c : null;
  await loadTree();
  $("data-dir").onclick = () => api.calls.reveal(tree.dataDir);
  await select(live?.dir ?? tree.profile);
})().catch(fail);
