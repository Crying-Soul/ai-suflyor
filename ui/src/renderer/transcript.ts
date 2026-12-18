import type { CaptureStatus, CoreEvent, ReadyItem, Speaker, Status } from "../shared/protocol";
import { recentFolders } from "../shared/recent";
import { addTurn, emptyUsage, type Usage } from "../shared/usage";
import { $, api, bindActions, coreDownText, el, follow, humanError, icon, keyLabel, overlayUi, replayGuard, sttLabel } from "./common";

const list = $("transcript");
const statusEl = $("status");
const autoBtn = $<HTMLButtonElement>("btn-auto");
const translateBtn = $<HTMLButtonElement>("btn-translate");
const meters: Record<Speaker, HTMLElement> = { me: $("meter-me"), them: $("meter-them") };
const sources: Record<Speaker, HTMLElement> = { me: $("src-me"), them: $("src-them") };
const labels: Record<Speaker, HTMLElement> = { me: $("lbl-me"), them: $("lbl-them") };
const mutes: Record<Speaker, HTMLButtonElement> = { me: $<HTMLButtonElement>("mute-me"), them: $<HTMLButtonElement>("mute-them") };
const WHO: Record<Speaker, string> = { me: "Я", them: "Собеседник" };

let status: Status | null = null;
const scrolled = follow(list, $("jump"));

// ---------- blocks: a speaker's consecutive utterances as one paragraph ----------

/** Utterance key `speaker-t` -> its inline segment in a block. */
const segs = new Map<string, HTMLElement>();
/** Utterances the core dropped: late partials for them must not bring the segment back. */
const dropped = new Set<string>();
/** A same-speaker utterance starting this long after the block's last one opens a new block (utterances are capped at 20 s). */
const BLOCK_GAP_MS = 30_000;
/** Blocks kept on screen: a two-hour call must not grow the page without end. The saved transcript keeps everything. */
const MAX_BLOCKS = 400;
const clock = new Intl.DateTimeFormat("ru-RU", { hour: "2-digit", minute: "2-digit" });

/** Text of a block's question to ask about: its last unanswered question, else the whole block. */
function askBlock(b: HTMLElement): void {
  const all = [...b.querySelectorAll<HTMLElement>(".seg")];
  const open = all.filter((g) => g.classList.contains("q") && !g.dataset.asked);
  const pick = open.length ? open.slice(-1) : all;
  const q = pick.map((g) => g.textContent!.trim()).join(" ").trim();
  if (!q) return;
  pick.forEach(setAsked);
  hideOwed();
  api.send({ cmd: "ask", screenshot: false, question: q });
}

function setAsked(g: HTMLElement): void {
  if (g.dataset.asked) return;
  g.dataset.asked = "1";
  if (g.classList.contains("q")) g.append(icon("check"));
}

function newBlock(speaker: Speaker, t: number): HTMLElement {
  const b = el("div", `block ${speaker}`);
  const head = el("div", "bh");
  head.append(el("span", "who", WHO[speaker]), el("span", "time num", clock.format(t)));
  const ask = el("button", "ask btn-ghost small", speaker === "them" ? "Спросить" : "Ответить");
  ask.type = "button";
  ask.title = speaker === "them" ? "Спросить: подсказка на эту реплику" : "Ответить на свою реплику — подсказка на неё";
  ask.onclick = () => askBlock(b);
  head.append(ask);
  b.append(head, el("p", "text"));
  list.append(b);
  const blocks = list.querySelectorAll<HTMLElement>(".block");
  for (const old of [...blocks].slice(0, Math.max(0, blocks.length - MAX_BLOCKS))) {
    for (const g of old.querySelectorAll<HTMLElement>(".seg")) {
      for (const sp of ["me", "them"]) segs.delete(`${sp}-${g.dataset.t}`);
    }
    old.remove();
  }
  // Dropped keys only stop late partials of recent utterances; old ones go first (insertion order).
  for (const key of dropped) {
    if (dropped.size <= 1000) break;
    dropped.delete(key);
  }
  return b;
}

/** The utterance's segment, created on its first words: appended to the speaker's open block or a new one. */
function seg(speaker: Speaker, t: number): HTMLElement | null {
  const key = `${speaker}-${t}`;
  if (dropped.has(key)) return null;
  let g = segs.get(key);
  if (g) return g;
  g = el("span", "seg");
  g.dataset.t = String(t);
  g.append(el("span", "stable"), el("span", "tail"));
  // Appended in arrival order, never inserted above: overlapping speech must not shift what is being read.
  const last = list.lastElementChild as HTMLElement | null;
  const lastT = Number(last?.querySelector<HTMLElement>(".seg:last-child")?.dataset.t ?? -Infinity);
  const b = last?.classList.contains(speaker) && t - lastT <= BLOCK_GAP_MS ? last : newBlock(speaker, t);
  b.querySelector(".text")!.append(g);
  segs.set(key, g);
  return g;
}

function setText(g: HTMLElement, stable: string, tail: string): void {
  g.querySelector(".stable")!.textContent = stable;
  g.querySelector(".tail")!.textContent = tail && stable ? ` ${tail}` : tail;
}

function onFinal(speaker: Speaker, t: number, text: string, question: boolean): void {
  const key = `${speaker}-${t}`;
  live.done(speaker, t);
  if (!text) {
    const g = segs.get(key);
    const b = g?.closest(".block");
    g?.remove();
    if (b && !b.querySelector(".seg")) b.remove();
    segs.delete(key);
    dropped.add(key);
    return;
  }
  const g = seg(speaker, t)!;
  g.classList.remove("partial");
  g.classList.toggle("q", question);
  setText(g, text, "");
  if (g.dataset.asked && question && !g.querySelector(".icon")) g.append(icon("check"));
  scrolled();
  // The owed strip is the other side's caught question; the user's own question is only lit up.
  if (question && speaker === "them" && !g.dataset.asked) owe(g, text);
  else if (speaker === "me") hideOwed(); // the user answered it themselves
}

/** A translation goes under the block of its first utterance, one span per piece, in arrival order. */
function onTranslation(ts: number[], text: string): void {
  const b = ts.map((t) => segs.get(`them-${t}`)?.closest<HTMLElement>(".block")).find(Boolean);
  if (!b) return;
  let tr = b.querySelector<HTMLElement>(".tr");
  if (!tr) {
    tr = el("p", "tr");
    tr.lang = document.documentElement.lang;
    b.append(tr);
  }
  tr.append(el("span", "", text));
  scrolled();
}

/** Marks the "them" segments a question was taken from: the run that starts at `qt`, to its block's end. */
function markAsked(qt: number): void {
  let g = segs.get(`them-${qt}`) as HTMLElement | null | undefined;
  while (g) {
    setAsked(g);
    if (g === owedSeg) hideOwed();
    g = g.nextElementSibling as HTMLElement | null;
  }
}

// ---------- the live line: who is talking right now, in a fixed slot under the list ----------

const live = (() => {
  const line = $("live");
  const word = $("live-word");
  const speaking: Record<Speaker, boolean> = { me: false, them: false };
  /** Utterances whose speech ended and whose final text has not arrived yet. */
  const waiting = new Set<string>();
  const render = () => {
    const text = speaking.me && speaking.them ? "Оба говорят…" : speaking.them ? "Собеседник говорит…" : speaking.me ? "Вы говорите…" : waiting.size ? "Распознаю…" : "";
    if (text) word.textContent = text;
    line.classList.toggle("on", Boolean(text));
    line.dataset.who = speaking.them ? "them" : speaking.me ? "me" : "";
  };
  return {
    vad(speaker: Speaker, t: number, active: boolean) {
      speaking[speaker] = active;
      if (!active) waiting.add(`${speaker}-${t}`);
      render();
    },
    done(speaker: Speaker, t: number) {
      waiting.delete(`${speaker}-${t}`);
      render();
    },
    clear() {
      waiting.clear();
      render();
    },
  };
})();

// ---------- the owed question: a caught question nobody asked about yet ----------

const owedEl = $("owed");
let owedSeg: HTMLElement | null = null;
let owedTimer: number | undefined;
/** With auto-answer on, the answer usually starts within half a second; the strip waits longer than that. */
const OWED_AFTER_MS = 1500;

function owe(g: HTMLElement, text: string): void {
  hideOwed();
  owedSeg = g;
  owedTimer = window.setTimeout(() => {
    if (owedSeg !== g || g.dataset.asked) return;
    $("owed-text").textContent = `«${text}»`;
    owedEl.hidden = false;
  }, OWED_AFTER_MS);
}

function hideOwed(): void {
  clearTimeout(owedTimer);
  owedSeg = null;
  owedEl.hidden = true;
}

$("btn-owed").onclick = () => {
  const g = owedSeg;
  if (!g) return;
  setAsked(g);
  hideOwed();
  api.send({ cmd: "ask", screenshot: false, question: g.textContent!.trim() });
};

// ---------- the selection chip: answer just the picked part of the other side's replica ----------

const chip = $<HTMLButtonElement>("pick-chip");
let chipRange: Range | null = null;

/** The block the selection spans, when it is one "them" block: a fragment of our own speech needs
    no hint, and two blocks are two questions — the block button handles those. */
function pickedBlock(r: Range): HTMLElement | null {
  const at = (n: Node): Element | null => (n instanceof Element ? n : n.parentElement)?.closest(".block") ?? null;
  const a = at(r.startContainer);
  const b = at(r.endContainer);
  return a && a === b && a.classList.contains("them") ? (a as HTMLElement) : null;
}

function hideChip(): void {
  chip.hidden = true;
  chipRange = null;
}

list.addEventListener("mouseup", () => {
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed || !sel.rangeCount) return hideChip();
  const r = sel.getRangeAt(0);
  const b = pickedBlock(r);
  if (!b) return hideChip();
  // Only segments carry the question; the header and the translation line do not.
  if (!b.querySelector(".seg")?.textContent?.trim()) return hideChip();
  chipRange = r.cloneRange();
  const rect = r.getBoundingClientRect();
  chip.hidden = false;
  // Fixed to the viewport: straight from the range's rect, no offset-parent math.
  chip.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - chip.offsetWidth - 8))}px`;
  chip.style.top = `${rect.bottom + 6 + chip.offsetHeight > window.innerHeight ? rect.top - chip.offsetHeight - 6 : rect.bottom + 6}px`;
});

chip.onclick = () => {
  const b = chipRange && pickedBlock(chipRange);
  if (!b) return hideChip();
  // Only the segments the selection actually covers: a fragment question must not
  // check-mark or silence a later question in the same block.
  const picked = [...b.querySelectorAll<HTMLElement>(".seg")].filter((g) => chipRange!.intersectsNode(g));
  // Built from the segments, not the raw selection: a triple-click grabs the header too.
  const text = picked.map((g) => g.textContent!.trim()).join(" ").trim();
  if (!text) return hideChip();
  picked.forEach(setAsked);
  hideOwed();
  hideChip();
  window.getSelection()?.removeAllRanges();
  api.send({ cmd: "ask", screenshot: false, question: text });
};

list.addEventListener("scroll", hideChip);
// A click anywhere else (toolbar, header) must not leave a stale chip behind.
document.addEventListener("mousedown", (e) => {
  if (!chip.contains(e.target as Node)) hideChip();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") hideChip();
});

function clearRows(): void {
  for (const b of list.querySelectorAll(".block")) b.remove();
  segs.clear();
  dropped.clear();
  live.clear();
  hideOwed();
}

// ---------- status ----------

/** The row shows the level only; which device it is lives in the tooltip. */
/** When each side last had any signal at all (above -80 dBFS: a live mic never goes that low). */
const heard: Record<Speaker, number> = { me: Date.now(), them: Date.now() };
const SILENT_AFTER_MS = 30_000;

/** "тишина 45 с" once a running source gave nothing for half a minute: a dead device, not a quiet room. */
function silenceNote(speaker: Speaker): string {
  const c = status?.[speaker];
  const muted = speaker === "me" ? status?.mute_me : status?.mute_them;
  // A muted side is silent on purpose: the count starts when it is unmuted.
  if (muted) heard[speaker] = Date.now();
  const ms = Date.now() - heard[speaker];
  if (!c || c.state === "error" || ms < SILENT_AFTER_MS) return "";
  const s = Math.floor(ms / 1000);
  return s < 120 ? `тишина ${s} с` : `тишина ${Math.floor(s / 60)} мин`;
}

setInterval(() => {
  for (const sp of ["me", "them"] as const) if (status) renderCapture(sp, status[sp]);
}, 1000);

function renderCapture(speaker: Speaker, c: CaptureStatus): void {
  const e = sources[speaker];
  e.textContent = c.state === "error" ? (speaker === "me" ? "микрофон недоступен" : "звук недоступен") : silenceNote(speaker);
  e.classList.toggle("error", c.state === "error");
  e.parentElement!.title = c.error ?? c.source;
}

function renderStatus(s: Status): void {
  status = s;
  autoBtn.setAttribute("aria-checked", String(s.auto));
  translateBtn.setAttribute("aria-checked", String(s.translate));
  renderCapture("me", s.me);
  renderCapture("them", s.them);
  for (const sp of ["me", "them"] as const) {
    const muted = sp === "me" ? s.mute_me : s.mute_them;
    mutes[sp].setAttribute("aria-checked", String(!muted));
    mutes[sp].parentElement!.classList.toggle("muted", muted);
  }
  statusEl.textContent = s.recording_dir ? `${sttLabel(s.stt)}, пишу WAV` : sttLabel(s.stt);
  statusEl.classList.toggle("error", s.stt.state === "error");
  statusEl.title = s.stt.state === "error" ? s.stt.message : metricsTip;
}

function setMeter(speaker: Speaker, peak: number): void {
  if (peak > 1e-4) heard[speaker] = Date.now();
  // -60 dBFS .. 0 dBFS -> 0..1
  const db = 20 * Math.log10(Math.max(peak, 1e-6));
  meters[speaker].style.transform = `scaleX(${Math.max(0, Math.min(1, (db + 60) / 60))})`;
}

const metrics: Record<string, number> = {};
/** Timings of the last final: the status line's tooltip. */
let metricsTip = "";
function renderMetrics(): void {
  const { speech_end_to_final: e2f, stt_decode: dec } = metrics;
  // Both arrive with every final; until the pair is in, show nothing rather than half a sentence.
  if (e2f === undefined || dec === undefined) return;
  metricsTip = `Текст пришёл через ${e2f.toFixed(0)}\u00a0мс после конца фразы, распознавание заняло ${dec.toFixed(0)}\u00a0мс`;
  if (!statusEl.classList.contains("error")) statusEl.title = metricsTip;
}

/** Claude's tokens since the call (or the app) opened, and their price on the API. */
let usage: Usage = emptyUsage();
const usageEl = $("usage");
function renderUsage(): void {
  const total = usage.input + usage.cacheRead + usage.cacheWrite + usage.output;
  usageEl.hidden = total === 0;
  const k = (n: number) => (n >= 10_000 ? `${Math.round(n / 1000)}k` : n.toLocaleString("ru-RU"));
  const usd = usage.usd > 0 ? ` · $${usage.usd < 0.01 ? usage.usd.toFixed(3) : usage.usd.toFixed(2)}` : "";
  usageEl.textContent = `${k(total)} ток.${usd}`;
  usageEl.title = [
    "Расход модели в этом звонке:",
    `вход ${usage.input.toLocaleString("ru-RU")}, из кэша ${usage.cacheRead.toLocaleString("ru-RU")}, в кэш ${usage.cacheWrite.toLocaleString("ru-RU")}, ответ ${usage.output.toLocaleString("ru-RU")}`,
    usage.usd > 0 ? `≈$${usage.usd.toFixed(4)} по ценам API (запись в кэш по верхней цене)` : "",
    usage.unpriced ? "Цена части ответов неизвестна: модели нет в таблице цен. Смотрите счёт у провайдера." : "",
    usage.subscription ? "Часть ответов без оплаты за токены: подписка Claude Code или локальная модель." : "",
  ].filter(Boolean).join("\n");
}

// ---------- events ----------

const replaying = replayGuard();

api.onEvent((e: CoreEvent) => {
  if (e.ev === "final" && document.body.classList.contains("replay")) replaying();
  switch (e.ev) {
    case "ready":
      statusEl.textContent = "ядро запущено";
      statusEl.classList.remove("error");
      break;
    case "status":
      renderStatus(e);
      break;
    case "level":
      setMeter(e.speaker, e.peak);
      break;
    case "vad":
      labels[e.speaker].classList.toggle("speaking", e.active);
      // The live line shows speech at once: the user sees that nothing was missed, and the list stays still.
      live.vad(e.speaker, e.t, e.active);
      break;
    case "partial": {
      const g = seg(e.speaker, e.t);
      if (!g) break;
      g.classList.add("partial");
      setText(g, e.stable, e.tail);
      scrolled();
      break;
    }
    case "final":
      onFinal(e.speaker, e.t, e.text, e.question);
      break;
    case "translation":
      onTranslation(e.ts, e.text);
      break;
    case "answer_start":
      if (e.q_t !== undefined) markAsked(e.q_t);
      break;
    case "usage":
      usage = addTurn(usage, e);
      renderUsage();
      break;
    case "metrics":
      metrics[e.name] = e.ms;
      if (e.name === "speech_end_to_final" || e.name === "stt_decode") renderMetrics();
      break;
    case "cleared":
      replaying();
      clearRows();
      // Sent before a call opens: the count starts over with it.
      usage = emptyUsage();
      renderUsage();
      break;
    case "call": {
      liveCall = e.dir ? e.title : null;
      const chip = $("btn-call");
      // Without a call nothing is saved: the chip says so in words, not only by its colour.
      chip.textContent = e.dir ? e.title : "Без звонка · не сохраняю";
      chip.classList.toggle("live", Boolean(e.dir));
      chip.classList.toggle("unsaved", !e.dir);
      chip.classList.toggle("warn", e.warnings.length > 0);
      const where = e.dir
        ? `${e.folder ? `${e.folder}: ` : ""}${e.title}\n`
        : "Звонок не открыт: транскрипт, подсказки и итог не сохраняются.\n";
      chip.title = [`${where}Контекст ≈${e.tokens.toLocaleString("ru-RU")} токенов. Щелчок: начать, завершить, «Звонки»`, ...e.warnings].join("\n");
      break;
    }
    case "error":
      // A Claude failure is worded by its kind; the core's other messages are meant for the user as they are.
      statusEl.textContent = e.kind ? humanError(e.kind) : e.message;
      statusEl.title = e.message;
      statusEl.classList.add("error");
      break;
    case "core_down":
      statusEl.textContent = coreDownText(e.message);
      statusEl.title = e.message;
      statusEl.classList.add("error");
      break;
  }
});

const SETUP: Record<ReadyItem["id"], string> = {
  core: "ядро не запустилось",
  whisper: "нет модели распознавания",
  claude: "Claude не подключён",
  audio: "нет звука",
  cuda: "нет CUDA",
  vulkan: "нет Vulkan",
  microphone: "нужен доступ к микрофону",
};

// While something required is missing: one line naming it, and the way to the fix.
function renderSetup(items: ReadyItem[]): void {
  const missing = items.filter((i) => i.level === "required" && !i.ok);
  $("setup").hidden = !missing.length;
  $("setup-text").textContent = missing.length ? `Не всё готово: ${missing.map((i) => SETUP[i.id]).join(", ")}.` : "";
}
$("btn-setup").onclick = () => api.ready.open();
api.ready.onChange(renderSetup);
void api.ready.list().then(renderSetup);

mutes.me.onclick = () => api.send({ cmd: "set", mute_me: !(status?.mute_me ?? false) });
mutes.them.onclick = () => api.send({ cmd: "set", mute_them: !(status?.mute_them ?? false) });
$("btn-help").onclick = () => api.openSettings("guide");
$("btn-settings").onclick = () => api.openSettings();
// ---------- the call chip's menu: start or end a call without opening «Звонки» ----------

/** Title of the open call, from the core's last `call` event; null: nothing is saved. */
let liveCall: string | null = null;
const chipBtn = $<HTMLButtonElement>("btn-call");
const menu = $("call-menu");

function closeMenu(): void {
  menu.hidden = true;
  chipBtn.setAttribute("aria-expanded", "false");
}

function item(text: string, run: () => unknown, cls = ""): HTMLButtonElement {
  const b = el("button", cls, text);
  b.type = "button";
  b.setAttribute("role", "menuitem");
  b.onclick = (e) => {
    e.stopPropagation();
    closeMenu();
    Promise.resolve(run()).catch((err) => {
      statusEl.textContent = `Не вышло: ${err instanceof Error ? err.message : err}`;
      statusEl.classList.add("error");
    });
  };
  return b;
}

async function openMenu(): Promise<void> {
  const items: HTMLElement[] = [];
  if (liveCall) {
    items.push(
      el("p", "menu-note", `Идёт «${liveCall}»: транскрипт и ответы сохраняются`),
      item("Завершить звонок и написать итог", () => {
        api.send({ cmd: "close_call" });
        statusEl.textContent = "Звонок завершён. Пишу итог…";
      }),
    );
  } else {
    const folders = recentFolders(await api.calls.tree(), 3);
    items.push(el("p", "menu-note", folders.length ? "Начать звонок. Уже сказанное тоже сохранится" : "Папок пока нет: создайте её в «Звонках»"));
    for (const f of folders) {
      items.push(
        item(`Новый звонок в «${f.title}»`, async () => {
          const title = `Звонок ${new Date().toLocaleString("ru-RU", { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" })}`;
          api.send({ cmd: "open_call", dir: await api.calls.createCall(f.dir, title) });
        }),
      );
    }
  }
  items.push(
    item("Открыть «Звонки»", () => api.openCalls()),
    el("div", "menu-sep"),
    item("Очистить окна", () => {
      api.send({ cmd: "clear" });
      statusEl.textContent = "окна очищены";
    }, "danger"),
  );
  items.at(-1)!.title = "Запись звонка и итог не меняются";
  menu.replaceChildren(...items);
  menu.hidden = false;
  chipBtn.setAttribute("aria-expanded", "true");
}

chipBtn.onclick = (e) => {
  e.stopPropagation();
  if (!menu.hidden) return closeMenu();
  openMenu().catch(() => api.openCalls());
};
document.addEventListener("click", (e) => {
  if (!menu.hidden && !menu.contains(e.target as Node)) closeMenu();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeMenu();
});
// Footer buttons run through main, like their hotkeys; tooltips show the keys in effect.
const refreshKeys = bindActions();
const renderThroughNote = () =>
  void api.hotkeys().then((k) => ($("through-note").textContent = `Клики проходят сквозь окна. Выключить: ${keyLabel(k.clickThrough)}`));
renderThroughNote();
overlayUi((m) => {
  if (m.kind === "hotkeys") {
    refreshKeys();
    renderThroughNote();
  }
});
