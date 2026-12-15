import type { BrandInfo, ConfigSnapshot, ModelInfo, PackId, SaveResult, ThemeId, UpdateState } from "../shared/protocol";
import { dotted } from "../shared/dotted";
import { appliesWithoutRestart, THEMES } from "../shared/protocol";
import type { HotkeyAction } from "../shared/protocol";
import { accelerator, DEFAULT_HOTKEYS, duplicates } from "../shared/hotkeys";
import { ICON_MAX_BYTES, NAME_MAX, nameProblem, PRESET_ICON } from "../shared/branding";
import { CLAUDE_MODELS, connectionType, defaultModels, modelChoices, PROVIDERS, provider } from "../shared/providers";
import { $, api, askConfirm, el, guardPopups, humanError, keyLabel } from "./common";
import { packOps, renderModels, small, WHISPER } from "./model-row";

type Kind = "hotkey" | "model" | "text" | "secret" | "textarea" | "list" | "number" | "bool" | "select" | "llmtype" | "mic" | "source" | "models" | "pack" | "privacy" | "logs" | "theme" | "brand" | "llmcheck";

interface Field {
  /** Dotted config.json key. */
  key: string;
  label: string;
  kind: Kind;
  hint?: string;
  options?: [value: string, label: string][];
  min?: number;
  max?: number;
  step?: number;
  /** kind "pack": which download the row manages. */
  pack?: PackId;
  /** The row is shown only while the select `key` holds one of `is`. */
  show?: { key: string; is: string[] };
}

interface Section {
  id: string;
  title: string;
  /** Shown above the fields, e.g. when the core does not read them yet. */
  note?: string;
  fields: Field[];
}

const BACKEND = "llm.backend";
const PROVIDER = "llm.provider";
const MODEL_KEYS = ["model", "altModel", "quickModel"];
const onlyOpenai = { key: BACKEND, is: ["openai"] };

const THEME_TEXT: Record<ThemeId, [name: string, note: string]> = {
  graphite: ["Графит", "Нейтральный тёмный. Спокойный фон для долгого звонка."],
  night: ["Ночь", "Чистый чёрный: окно пропадает на тёмном экране."],
  day: ["День", "Тёплая бумага для светлой комнаты."],
  contrast: ["Контраст", "Белое на чёрном, толстые линии. Для яркого солнца."],
};

// Adding a setting is one line here; main.ts writes any dotted key into config.json.
const SECTIONS: Section[] = [
  {
    id: "answers",
    title: "Ответы",
    fields: [
      {
        key: "llmType",
        label: "Тип подключения",
        kind: "llmtype",
        options: [["key", "Ключ API"], ["subscription", "Подписка Claude"], ["local", "Локально"]],
        hint: "Ключ API: оплата за запрос у провайдера. Подписка других провайдеров — тоже «Ключ API»: у GLM есть отдельный пресет «GLM Coding Plan». Подписка Claude: вход Claude Code использует лимиты claude.ai — один раз выполните claude login. Локально: модель на этом компьютере, без ключа и оплаты.",
      },
      {
        key: "llm.backend",
        label: "Подключение",
        kind: "select",
        options: [["api", "Claude: API-ключ Anthropic"], ["claude-code", "Claude: вход Claude Code"], ["openai", "Другой провайдер: GPT, DeepSeek, Qwen, GigaChat, YandexGPT, Ollama…"]],
      },
      { key: "anthropicApiKey", label: "Ключ API", kind: "secret", show: { key: BACKEND, is: ["api"] } },
      { key: PROVIDER, label: "Провайдер", kind: "select", options: PROVIDERS.map((p): [string, string] => [p.id, p.label]), hint: " ", show: { key: BACKEND, is: ["api", "openai"] } },
      { key: "llm.apiKey", label: "Ключ API провайдера", kind: "secret", show: onlyOpenai },
      { key: "llm.baseUrl", label: "Адрес API", kind: "text", hint: "Пусто: адрес пресета. Свой сервер, прокси или регион: адрес до /v1, без /chat/completions. При смене провайдера поле сбрасывается.", show: onlyOpenai },
      { key: "llmCheck", label: "Проверка", kind: "llmcheck", show: onlyOpenai },
      {
        key: "userLanguage",
        label: "Ваш язык",
        kind: "select",
        options: [["ru", "Русский"], ["en", "Английский"]],
        hint: "Пункты подсказок, пояснения и перевод на этом языке. Первая строка подсказки всегда на языке собеседника.",
      },
      { key: "translate", label: "Перевод с начала", kind: "bool", hint: "Переводить речь собеседника сразу после запуска. В звонке: кнопка «Перевод» или Ctrl+Alt+T." },
      {
        key: "claudeCode.command",
        label: "Команда Claude Code",
        kind: "list",
        hint: "Один аргумент на строку. По умолчанию: claude. Из WSL: wsl.exe, -e, затем путь к claude.",
        show: { key: BACKEND, is: ["claude-code"] },
      },
      { key: "model", label: "Модель", kind: "model", hint: "Выберите из списка или впишите название модели у провайдера." },
      { key: "altModel", label: "Вторая модель", kind: "model", hint: "Кнопка модели в окне подсказок переключает на неё." },
      { key: "quickModel", label: "Модель быстрой подсказки", kind: "model", hint: "Самая быстрая модель: от неё зависит, как скоро придёт первая строка." },
      { key: "twoTier", label: "Сначала быстрая подсказка", kind: "bool", hint: "Сначала приходит одна строка, затем полный ответ." },
      { key: "effort", label: "Усилие", kind: "select", options: [["low", "Низкое"], ["medium", "Среднее"], ["high", "Высокое"]], hint: "Глубина рассуждений у моделей, которые это умеют. Выше значит дольше." },
      { key: "autoDetect", label: "Отвечать автоматически", kind: "bool", hint: "Отвечать, когда собеседник задаёт вопрос." },
      {
        key: "answerMode",
        label: "Когда отвечать",
        kind: "select",
        options: [["confirmed", "Когда вопрос закончен"], ["speculative", "Начинать раньше, отменять, если собеседник продолжит"]],
      },
    ],
  },
  {
    id: "audio",
    title: "Звук",
    fields: [
      { key: "audio.micDevice", label: "Микрофон", kind: "mic" },
      { key: "audio.themSource", label: "Собеседник", kind: "source", hint: api.isMac ? "Системный звук захватывается через Core Audio. Разрешите запись системного аудио в настройках macOS." : "Захват одного приложения требует Windows 10 2004 или новее." },
    ],
  },
  {
    id: "speech",
    title: "Детектор речи",
    fields: [
      { key: "vad.minSilenceMs", label: "Пауза конца фразы, мс", kind: "number", min: 200, max: 2000, step: 50, hint: "Меньше значит быстрее, но фразы режутся на запятых." },
      { key: "vad.earlySilenceMs", label: "Раннее распознавание через, мс", kind: "number", min: 0, max: 1000, step: 50, hint: "Начинает распознавание до подтверждения паузы. 0 выключает." },
      { key: "vad.threshold", label: "Порог речи", kind: "number", min: 0.05, max: 0.95, step: 0.05 },
      { key: "vad.negThreshold", label: "Порог тишины", kind: "number", min: 0.05, max: 0.95, step: 0.05, hint: "Ниже порога речи." },
      { key: "vad.minSpeechMs", label: "Самая короткая фраза, мс", kind: "number", min: 50, max: 2000, step: 50 },
      { key: "vad.preRollMs", label: "Звук до начала речи, мс", kind: "number", min: 0, max: 1000, step: 50 },
      { key: "vad.maxUtteranceMs", label: "Самая длинная фраза, мс", kind: "number", min: 5000, max: 30000, step: 1000 },
    ],
  },
  {
    id: "stt",
    title: "Распознавание",
    note: "Контекст о вас и глоссарий теперь в окне «Звонки»: кнопка с названием звонка в окне транскрипта.",
    fields: [
      { key: "stt.model", label: "Модель Whisper", kind: "models", hint: "Выбор сразу перезапускает ядро, модель грузится несколько секунд. Загрузку можно прервать и продолжить." },
      { key: "language", label: "Язык речи", kind: "select", options: [["auto", "Определять"], ["ru", "Русский"], ["en", "Английский"]] },
      { key: "stt.cudaDir", label: "Видеокарта (NVIDIA)", kind: "pack", pack: "cuda" },
      { key: "stt.vulkanDir", label: "Видеокарта (AMD/Intel)", kind: "pack", pack: "vulkan" },
      { key: "stt.useGpu", label: "Использовать GPU", kind: "bool" },
      { key: "stt.partialMs", label: "Живой текст каждые, мс", kind: "number", min: 0, max: 3000, step: 100, hint: "Показывает текст прямо во время речи. 0 выключает и освобождает GPU для финальных фраз." },
      { key: "stt.flashAttn", label: "Flash attention", kind: "bool" },
      { key: "stt.gpuDevice", label: "Номер GPU", kind: "number", min: 0, max: 7, step: 1 },
      { key: "stt.beamSize", label: "Beam size", kind: "number", min: 1, max: 8, step: 1, hint: "1: жадный поиск, быстрее всего." },
      { key: "stt.threads", label: "Потоки CPU", kind: "number", min: 1, max: 32, step: 1 },
      { key: "stt.noSpeechThold", label: "Порог «нет речи»", kind: "number", min: 0, max: 1, step: 0.05 },
      { key: "stt.temperatureInc", label: "Шаг температуры при повторе", kind: "number", min: 0, max: 1, step: 0.1, hint: "0: не перераспознавать при низкой уверенности." },
      { key: "stt.audioCtx", label: "Аудиоконтекст", kind: "number", min: 0, max: 1500, step: 1, hint: "0: полный контекст и лучшее качество." },
      { key: "stt.dll", label: api.isMac ? "libwhisper.dylib" : "whisper.dll", kind: "text" },
    ],
  },
  {
    id: "hotkeys",
    title: "Горячие клавиши",
    note: api.isMac ? "Щёлкните поле и нажмите сочетание. По умолчанию используются Command+Option. Смена клавиш применяется сразу." : "Щёлкните поле и нажмите сочетание. Сочетания Ctrl+Shift заняты во многих программах звонков (Teams: Ctrl+Shift+S и Ctrl+Shift+A), поэтому по умолчанию Ctrl+Alt. Смена клавиш не перезапускает ядро.",
    fields: [
      { key: "hotkeys.ask", label: "Спросить: подсказка на последний вопрос", kind: "hotkey" },
      { key: "hotkeys.screenshotAsk", label: "Снимок экрана и вопрос", kind: "hotkey" },
      { key: "hotkeys.myQuestions", label: "Вопросы: что спросить у собеседника", kind: "hotkey" },
      { key: "hotkeys.continueTalk", label: "Что сказать: как продолжить ваш ответ", kind: "hotkey" },
      { key: "hotkeys.moreAnswer", label: "Продолжить ответ: ещё 2–3 предложения к подсказке", kind: "hotkey" },
      { key: "hotkeys.translate", label: "Перевод вкл./выкл.", kind: "hotkey" },
      { key: "hotkeys.toggleWindow", label: api.isMac ? "Показать или скрыть подсказку" : "Показать или скрыть окна", kind: "hotkey" },
      ...(api.isMac ? [{ key: "hotkeys.openSettings", label: "Открыть настройки", kind: "hotkey" as const }] : []),
      { key: "hotkeys.toggleAuto", label: "Автоответы вкл./выкл.", kind: "hotkey" },
      { key: "hotkeys.cameraMode", label: "«У камеры»: полоска подсказок у камеры", kind: "hotkey" },
      { key: "hotkeys.clickThrough", label: "Клики сквозь окна", kind: "hotkey" },
      { key: "hotkeys.prevAnswer", label: "Предыдущий ответ", kind: "hotkey" },
      { key: "hotkeys.nextAnswer", label: "Следующий ответ", kind: "hotkey" },
      { key: "hotkeys.copyAnswer", label: "Копировать ответ", kind: "hotkey" },
      { key: "hotkeys.rateUp", label: "Ответ полезен", kind: "hotkey" },
      { key: "hotkeys.rateDown", label: "Ответ мимо", kind: "hotkey" },
      { key: "hotkeys.zoomIn", label: "Крупнее текст", kind: "hotkey" },
      { key: "hotkeys.zoomOut", label: "Мельче текст", kind: "hotkey" },
    ],
  },
  {
    id: "look",
    title: "Оформление",
    fields: [{ key: "theme", label: "Тема", kind: "theme", hint: "Меняется сразу во всех окнах, сохранять не нужно." }],
  },
  {
    id: "privacy",
    title: "Приватность",
    note: api.isMac ? "macOS применяет защиту окон в некоторых способах захвата. Перед звонком проверьте изображение у второго участника в выбранном приложении. После обновления macOS или программы звонков повторите проверку." : "Все окна ассистента скрыты от демонстрации экрана, записи и скриншотов (Windows 10 2004 и новее). Не скрывает: камеру телефона, направленную на экран, карты видеозахвата и системное окно выбора файлов.",
    fields: [{ key: "privacy", label: "Проверка", kind: "privacy", hint: api.isMac ? "Показывает снимок экрана через Electron. Результат демонстрации дополнительно проверьте у второго участника звонка." : "Снимает экран с окнами ассистента так, как его видят Zoom, Teams и OBS. Окон на снимке быть не должно." }],
  },
  {
    id: "brand",
    title: "Кастомизация",
    note: "Имя и значок программы в диспетчере задач (столбец «Имя»). Применяются после автоматического перезапуска; открытый звонок закроется.",
    fields: [{ key: "brand", label: "Имя и значок", kind: "brand" }],
  },
  {
    id: "data",
    title: "Данные",
    fields: [
      { key: "dataDir", label: "Папка звонков", kind: "text", hint: "«Обо мне», папки, транскрипты и итоги. Пусто: Документы\\Suflyor." },
    ],
  },
  {
    id: "debug",
    title: "Отладка",
    fields: [
      {
        key: "debug.captureVisible",
        label: "Не скрывать окна с трансляции",
        kind: "bool",
        hint: "Режим отладки: окна попадут в демонстрацию экрана, записи и снимок «Экран + вопрос». По умолчанию окна скрыты от захвата.",
      },
      { key: "debug.recordWav", label: "Записывать WAV обеих сторон", kind: "bool" },
      { key: "debug.recordDir", label: "Папка записей", kind: "text" },
      { key: "stt.verbose", label: "Подробный лог whisper", kind: "bool" },
      { key: "logs", label: "Логи", kind: "logs", hint: "Логи за 7 дней. Приложите файл за нужный день к сообщению об ошибке." },
    ],
  },
];

const nav = $("sections");
const form = $<HTMLFormElement>("form");
const saveState = $("save-state");
const saveBtn = $<HTMLButtonElement>("btn-save");

let snapshot: ConfigSnapshot;
/** Value of each field as loaded, to send only what changed. */
const initial = new Map<string, unknown>();
const readers = new Map<string, () => unknown>();
/** Each field's row, to show or hide it with `show`. */
const rows = new Map<string, { field: Field; row: HTMLElement }>();
/** Model ids offered under the model fields for the current connection. */
const modelList = el("datalist", { id: "model-choices" });

/** A form control for one field and the reader of its value. */
type Control = (f: Field, value: unknown, id: string, mics: string[]) => [HTMLElement, () => unknown];

const switchControl: Control = (_f, value, id) => {
  const b = el("button", { type: "button", className: "switch", id, textContent: value ? "Вкл." : "Выкл." });
  b.setAttribute("role", "switch");
  b.setAttribute("aria-checked", String(Boolean(value)));
  b.onclick = () => {
    const on = b.getAttribute("aria-checked") !== "true";
    b.setAttribute("aria-checked", String(on));
    b.textContent = on ? "Вкл." : "Выкл.";
    markDirty();
  };
  return [b, () => b.getAttribute("aria-checked") === "true"];
};

const numberControl: Control = (f, value, id) => {
  const i = el("input", { type: "number", className: "input num", id, name: f.key, value: String(value ?? "") });
  if (f.min !== undefined) i.min = String(f.min);
  if (f.max !== undefined) i.max = String(f.max);
  if (f.step !== undefined) i.step = String(f.step);
  i.required = true;
  return [i, () => i.valueAsNumber];
};

const textareaControl: Control = (f, value, id) => {
  const list = f.kind === "list";
  const text = list ? ((value as string[] | undefined) ?? []).join("\n") : String(value ?? "");
  const t = el("textarea", { className: "textarea", id, name: f.key, value: text, rows: list ? 6 : 4 });
  return [t, () => (list ? t.value.split("\n").map((s) => s.trim()).filter(Boolean) : t.value)];
};

const modelControl: Control = (f, value, id) => {
  const i = el("input", { type: "text", className: "input", id, name: f.key, value: String(value ?? "") });
  i.setAttribute("list", modelList.id);
  i.autocomplete = "off";
  i.spellcheck = false;
  i.required = true;
  return [i, () => i.value.trim()];
};

const selectControl: Control = (f, value, id, mics) => {
  const opts: [string, string][] = f.kind === "mic" ? [["", "Системный по умолчанию"], ...mics.map((m): [string, string] => [m, m])] : f.options!;
  const v = String(value ?? "");
  // A stored value the list does not have (a renamed mic, a newer model) stays selectable.
  if (!opts.some(([o]) => o === v)) opts.push([v, v]);
  const s = el("select", { className: "select", id, name: f.key }, ...opts.map(([o, l]) => el("option", { value: o, textContent: l })));
  s.value = v;
  return [s, () => s.value];
};

const sourceControl: Control = (f, value, id) => {
  const v = String(value ?? "system");
  if (api.isMac) {
    return selectControl({ ...f, kind: "select", options: [["system", "Весь звук системы"]] }, value, id, []);
  }
  const isProc = v.startsWith("process:");
  const s = el("select", { className: "select", id, name: f.key },
    el("option", { value: "system", textContent: "Весь звук системы" }),
    el("option", { value: "process", textContent: "Одно приложение" }),
  );
  s.value = isProc ? "process" : "system";
  const exe = el("input", { type: "text", className: "input", name: `${f.key}.exe`, placeholder: "chrome.exe", value: isProc ? v.slice(8) : "" });
  exe.setAttribute("aria-label", "Исполняемый файл приложения");
  exe.pattern = ".*\\.exe";
  // The programs playing sound now drop down under the field; any other name can still be typed.
  const apps = el("datalist", { id: `${id}-apps` });
  exe.setAttribute("list", apps.id);
  let listed = false;
  const listApps = () => {
    if (listed) return;
    listed = true;
    void api.listAudioApps().then((names) => apps.replaceChildren(...names.map((n) => el("option", { value: n })))).catch(() => (listed = false));
  };
  exe.addEventListener("focus", listApps);
  const sync = () => {
    exe.hidden = s.value !== "process";
    exe.required = s.value === "process";
    if (s.value === "process") listApps();
  };
  s.addEventListener("change", sync);
  sync();
  return [el("div", { className: "pair" }, s, exe, apps), () => (s.value === "process" ? `process:${exe.value.trim()}` : "system")];
};

const hotkeyControl: Control = (f, value, id) => {
  const action = f.key.slice("hotkeys.".length) as HotkeyAction;
  let accel = String(value ?? DEFAULT_HOTKEYS[action] ?? "");
  const i = el("input", { type: "text", className: "input hotkey", id, name: f.key, readOnly: true, value: keyLabel(accel), placeholder: "нажмите сочетание" });
  i.dataset.action = action;
  i.addEventListener("keydown", (e) => {
    if (e.key === "Tab" && !e.ctrlKey && !e.altKey) return;
    e.preventDefault();
    if (e.key === "Escape" && !e.ctrlKey && !e.altKey && !e.shiftKey) return i.blur();
    const a = accelerator(e, api.isMac);
    if (!a) return;
    accel = a;
    i.value = keyLabel(a);
    hotkeysChanged();
  });
  const reset = el("button", { type: "button", className: "btn-ghost small", textContent: "По умолчанию" });
  reset.onclick = () => {
    accel = DEFAULT_HOTKEYS[action];
    i.value = keyLabel(accel);
    hotkeysChanged();
  };
  hotkeyReaders.set(action, () => accel);
  return [el("div", { className: "hotkey-row" }, i, reset, el("p", { className: "hint error", id: `${id}-problem` })), () => accel];
};

const logsControl: Control = () => {
  const open = el("button", { type: "button", className: "btn-ghost", textContent: "Открыть папку логов" });
  open.onclick = () => api.openLogs();
  // The file this window edits: for support, not in the title bar.
  return [el("div", { className: "control" }, open, el("p", { className: "hint", textContent: `Файл настроек: ${snapshot.path}` })), () => undefined];
};

/** Not a config.json key: main keeps the theme with the window positions and applies it at once. */
const themeControl: Control = (_f, _value, id) => {
  const group = el("div", { className: "themes", id });
  group.setAttribute("role", "radiogroup");
  const mark = (id: string) => {
    for (const b of group.children) b.setAttribute("aria-checked", String((b as HTMLElement).dataset.theme === id));
  };
  for (const t of THEMES) {
    const [name, note] = THEME_TEXT[t];
    // data-theme scopes that theme's tokens to the card: it previews itself.
    const b = el("button", { type: "button", className: "theme" }, el("span", { className: "sw", ariaHidden: "true" }, el("span", { className: "sw-q" }), el("span", { className: "sw-a", textContent: "Аа" })), el("span", { className: "sw-name", textContent: name }), el("span", { className: "sw-note", textContent: note }));
    b.dataset.theme = t;
    b.setAttribute("role", "radio");
    b.onclick = () => {
      mark(t);
      api.setTheme(t);
    };
    group.append(b);
  }
  mark(document.documentElement.dataset.theme ?? "");
  return [group, () => undefined];
};

const privacyControl: Control = () => {
  const out = el("div", { className: "privacy-out" });
  const run = el("button", { type: "button", className: "btn-ghost", textContent: "Проверить захват" });
  run.onclick = async () => {
    run.disabled = true;
    out.replaceChildren(el("p", { className: "hint", textContent: "Снимаю экран…" }));
    try {
      const r = await api.privacyTest();
      const list = el("ul", { className: "privacy-list" }, ...r.windows.map((w) => el("li", { className: w.hidden === null ? "hint" : w.hidden ? "ok" : "bad", textContent: `${w.name}: ${w.hidden === null ? "проверьте на снимке" : w.hidden ? "скрыто" : "ВИДНО в захвате"}` })));
      if (r.osOk === false) list.append(el("li", { className: "bad", textContent: "Windows старше 10 2004: окна видны чёрными прямоугольниками" }));
      const img = el("img", { src: r.image, alt: "Экран так, как его видят другие программы" });
      out.replaceChildren(list, ...(r.note ? [el("p", { className: "hint", textContent: r.note })] : []), img);
    } catch (e) {
      out.replaceChildren(el("p", { className: "hint error", textContent: `Не удалось: ${e}` }));
    } finally {
      run.disabled = false;
    }
  };
  return [el("div", { className: "privacy" }, run, out), () => undefined];
};

/** Model ids the provider listed at the last check; offered under the model fields until the provider changes. */
let listedModels: string[] = [];

/** «Проверить подключение»: the provider's model list with the values in the form, before saving. */
const llmCheckControl: Control = () => {
  const out = el("p", { className: "hint" });
  const run = el("button", { type: "button", className: "btn-ghost", textContent: "Проверить подключение" });
  run.onclick = async () => {
    run.disabled = true;
    out.className = "hint";
    out.textContent = "Проверяю…";
    const r = await api.checkLlm({ provider: input(PROVIDER)?.value ?? "", baseUrl: input("llm.baseUrl")?.value ?? "", key: input("llm.apiKey")?.value ?? "" });
    run.disabled = false;
    if (r.ok) {
      listedModels = r.models ?? [];
      out.textContent = listedModels.length ? `Работает. Моделей у провайдера: ${listedModels.length}, они в подсказках полей модели.` : "Работает.";
      syncLlm(false);
    } else {
      out.className = "hint error";
      out.textContent = humanError(r.kind);
      out.dataset.tip = r.error ?? "";
    }
  };
  return [el("div", {}, run, out), () => undefined];
};

const modelsControl: Control = (f, value) => {
  const ops = f.pack ? packOps(f.pack) : { ...WHISPER, onUse: reportUse };
  const box = el("ul", { className: "models" });
  renderModels(box, ops).catch(() => box.replaceChildren(el("li", { className: "hint", textContent: "Список моделей недоступен." })));
  api.models.onChange(() => void renderModels(box, ops));
  return [box, () => value];
};

const inputControl: Control = (f, value, id) => {
  const i = el("input", { type: f.kind === "secret" ? "password" : "text", className: "input", id, name: f.key, value: String(value ?? "") });
  i.autocomplete = "off";
  i.spellcheck = false;
  return [i, () => i.value];
};

const CONTROLS: Record<Kind, Control> = {
  bool: switchControl,
  number: numberControl,
  textarea: textareaControl,
  list: textareaControl,
  model: modelControl,
  select: selectControl,
  llmtype: selectControl,
  mic: selectControl,
  source: sourceControl,
  hotkey: hotkeyControl,
  logs: logsControl,
  theme: themeControl,
  privacy: privacyControl,
  brand: (_f, _value, id) => [brandControl(id), () => undefined],
  llmcheck: llmCheckControl,
  models: modelsControl,
  pack: modelsControl,
  text: inputControl,
  secret: inputControl,
};

const control: Control = (f, value, id, mics) => CONTROLS[f.kind](f, value, id, mics);

/** Settings → Кастомизация: not a config.json key, main builds the renamed program and restarts. */
function brandControl(id: string): HTMLElement {
  const name = el("input", { type: "text", className: "input", id, maxLength: NAME_MAX, autocomplete: "off", spellcheck: false });
  const nameErr = el("p", { className: "hint error" });
  const preview = el("img", { className: "brand-icon", alt: "Значок программы" });
  const pick = el("input", { type: "file", accept: ".ico,.png", hidden: true });
  const iconErr = el("p", { className: "hint error" });
  const status = el("p", { className: "hint" });
  const applyBtn = el("button", { type: "button", className: "btn", textContent: "Применить и перезапустить" });
  const resetBtn = el("button", { type: "button", className: "btn-ghost", textContent: "Вернуть исходные" });
  /** A picked file, null for the original icon, undefined: keep the current one. */
  let icon: string | null | undefined;
  let original = "";
  let originalIcon = "";

  const say = (p: HTMLElement, text: string) => {
    p.textContent = text;
  };
  const fail = (text: string) => {
    status.textContent = text;
    status.classList.add("error");
  };
  const load = () =>
    api.brand.info().then((i) => {
      original = i.original;
      originalIcon = i.originalIcon;
      name.placeholder = i.original;
      name.value = i.name ?? "";
      preview.src = i.icon;
      icon = undefined;
      status.classList.remove("error");
      status.textContent = i.name ? `Сейчас: «${i.name}»${i.customIcon ? " со своим значком" : ""}.` : `Сейчас исходные имя и значок («${i.original}»).`;
      if (i.error) fail(`Прошлое изменение не применено и отменено: ${i.error}`);
      showPresets(i.presets);
    });
  // Names and icons of standard Windows programs: one click fills the name and the icon.
  const presets = el("div", { className: "brand-presets" });
  presets.setAttribute("role", "radiogroup");
  presets.setAttribute("aria-label", "Готовые варианты");
  const markPreset = (id: string | null) => {
    for (const b of presets.children) b.setAttribute("aria-checked", String((b as HTMLElement).dataset.preset === id));
  };
  const showPresets = (list: BrandInfo["presets"]) => {
    presets.replaceChildren(
      ...list.map((p) => {
        const b = el("button", { type: "button", className: "brand-preset" }, el("img", { src: p.icon, alt: "" }), el("span", { textContent: p.name }));
        b.dataset.preset = p.id;
        b.setAttribute("role", "radio");
        b.onclick = () => {
          name.value = p.name;
          icon = `${PRESET_ICON}${p.id}`;
          preview.src = p.icon;
          nameErr.textContent = iconErr.textContent = "";
          markPreset(p.id);
        };
        return b;
      }),
    );
    presets.hidden = !list.length;
    markPreset(null);
  };
  name.addEventListener("input", () => {
    markPreset(null);
    nameErr.textContent = name.value.trim() ? (nameProblem(name.value) ?? "") : "";
  });
  // Enter would submit the settings form.
  name.addEventListener("keydown", (e) => e.key === "Enter" && e.preventDefault());
  const choose = small("Выбрать значок…", () => pick.click());
  const plain = small("Исходный значок", () => {
    icon = null;
    iconErr.textContent = "";
    preview.src = originalIcon;
    markPreset(null);
  });
  pick.onchange = async () => {
    const f = pick.files?.[0];
    pick.value = "";
    if (!f) return;
    if (f.size > ICON_MAX_BYTES) return say(iconErr, "Файл больше 1 МБ");
    const path = api.pathForFile(f);
    const r = await api.brand.checkIcon(path).catch((e) => ({ error: String(e) }));
    if ("error" in r) return say(iconErr, r.error);
    iconErr.textContent = "";
    icon = path;
    preview.src = r.url;
    markPreset(null);
  };

  applyBtn.onclick = async () => {
    const value = name.value.trim() || original;
    const problem = nameProblem(value);
    if (problem) return say(nameErr, problem);
    if (value === original && icon !== undefined && icon !== null) return say(nameErr, "Чтобы сменить значок, задайте и своё имя");
    if (value === original) return resetBtn.click();
    const call = await api.calls.current();
    const warn = call?.dir ? ` Звонок «${call.title}» закроется.` : "";
    if (!(await askConfirm(`Программа перезапустится под именем «${value}».${warn} Продолжить?`, "Перезапустить"))) return;
    applyBtn.disabled = resetBtn.disabled = true;
    status.classList.remove("error");
    status.textContent = "Готовлю файл программы…";
    try {
      const r = await api.brand.apply(value, icon);
      // Success quits the app; an answer means nothing changed.
      if (r) fail(r.error);
    } catch (e) {
      fail(String(e));
    } finally {
      applyBtn.disabled = resetBtn.disabled = false;
    }
  };
  resetBtn.onclick = async () => {
    if (!(await askConfirm(`Вернуть имя «${original}» и исходный значок? Программа перезапустится.`, "Вернуть"))) return;
    applyBtn.disabled = resetBtn.disabled = true;
    await api.brand.reset().catch((e) => fail(String(e)));
    await load();
    applyBtn.disabled = resetBtn.disabled = false;
  };
  void load().catch((e) => fail(`Не удалось прочитать настройки: ${e}`));
  return el(
    "div",
    { className: "brand" },
    presets,
    el("p", { className: "hint", textContent: "Или своё имя и значок:" }),
    name,
    nameErr,
    el("div", { className: "brand-row" }, preview, choose, plain, pick),
    el("p", { className: "hint", textContent: "Файл .ico или квадратный .png от 32×32 до 1 МБ." }),
    iconErr,
    el("div", { className: "brand-row" }, applyBtn, resetBtn),
    status,
  );
}

/** The in-app guide: first in the list, a page to read rather than a form section. */
const GUIDE = "guide";
if (api.isMac) {
  $("guide-intro").textContent = "Подсказки — полупрозрачный текст поверх рабочего стола. Клики проходят сквозь него. ⌘⌥X включает перемещение и управление, повторное нажатие возвращает пропуск кликов. ⌘⌥H скрывает и возвращает подсказку. Транскрипт открывается отдельно из значка Суфлёра в строке меню.";
  $("guide-privacy").textContent = "Перед звонком проверьте скрытие окон на стороне второго участника. macOS и приложения звонков используют разные способы захвата. Раздел «Приватность» показывает снимок для проверки.";
  $("guide-audio").textContent = "Микрофон и звук собеседника захватываются раздельно через Core Audio. macOS запросит разрешения на микрофон и запись системного аудио.";
  $("guide-stt").textContent = "whisper.cpp распознаёт речь локально. На Apple Silicon используется Metal, в настройках можно выбрать обработку на CPU.";
}

const hotkeyReaders = new Map<HotkeyAction, () => string>();
/** Actions whose saved keys failed to register in main. */
let failedHotkeys: HotkeyAction[] = [];

/** Marks keys used twice in the form and keys another program holds. */
function hotkeysChanged(): void {
  const keys = Object.fromEntries([...hotkeyReaders].map(([a, read]) => [a, read()]));
  const dups = duplicates(keys, api.isMac);
  const label = (a: string) => SECTIONS.find((s) => s.id === "hotkeys")!.fields.find((f) => f.key === `hotkeys.${a}`)?.label ?? a;
  for (const [action, read] of hotkeyReaders) {
    const id = `f-hotkeys-${action}`;
    const input = document.getElementById(id) as HTMLInputElement | null;
    const problem = document.getElementById(`${id}-problem`);
    if (!input || !problem) continue;
    const same = dups.get(action);
    const saved = initial.get(`hotkeys.${action}`) === JSON.stringify(read());
    const text = same
      ? `То же сочетание у «${label(same[0]!)}»`
      : failedHotkeys.includes(action) && saved
        ? "Не работает: сочетание занято другой программой"
        : "";
    input.setCustomValidity(same ? text : "");
    problem.textContent = text;
    problem.hidden = !text;
  }
  markDirty();
}

function reportUse(res: SaveResult, m: ModelInfo): void {
  saveState.className = res.ok ? "done" : "error";
  saveState.textContent = res.ok ? `Модель ${m.label}. Ядро перезапускается.` : `Не выбрана: ${res.error}`;
}

function showSection(id: string): void {
  for (const b of nav.querySelectorAll<HTMLButtonElement>("button")) {
    if (b.dataset.section === id) b.setAttribute("aria-current", "true");
    else b.removeAttribute("aria-current");
  }
  for (const fs of form.querySelectorAll<HTMLElement>("fieldset")) fs.hidden = fs.dataset.section !== id;
  const guide = id === GUIDE;
  $("guide").hidden = !guide;
  form.hidden = guide;
  document.body.classList.toggle("on-guide", guide);
}

/** The version line at the top of the guide: one action for each step of an update. */
function renderUpdate(u: UpdateState): void {
  const text = (t: string, cls = "hint") => el("span", { className: cls, textContent: t });
  const btn = (t: string, run: () => void, cls = "btn small") => small(t, run, cls);
  const v = `Версия ${u.version}`;
  const parts: Record<UpdateState["state"], () => HTMLElement[]> = {
    dev: () => [text(api.isMac ? `${v}. Обновление macOS-сборки выполняется установкой нового DMG.` : `${v}. Обновления работают в установленном приложении.`)],
    idle: () => [text(v), btn("Проверить обновления", api.update.check, "btn-ghost small")],
    checking: () => [text(`${v}. Проверяю обновления…`)],
    latest: () => [text(`${v}, последняя.`), btn("Проверить снова", api.update.check, "btn-ghost small")],
    available: () => [text(`${v}. Вышла ${u.latest}.`), btn("Скачать", api.update.download)],
    downloading: () => {
      const bar = el("progress", { max: 100, value: u.percent ?? 0 });
      bar.setAttribute("aria-label", `Загрузка версии ${u.latest}`);
      return [text(`Скачиваю ${u.latest}`), bar, text(`${u.percent ?? 0}\u00a0%`, "hint num")];
    },
    ready: () => [text(`Версия ${u.latest} скачана.`), btn("Перезапустить и обновить", api.update.install)],
    error: () => [text(`${v}. Обновление не удалось: ${u.error}`, "hint error"), btn("Повторить", api.update.check, "btn-ghost small")],
  };
  $("update").replaceChildren(...parts[u.state]());
}

/** The guide's hotkey table, from the keys in effect: what the user set, else the defaults. */
function renderGuideKeys(): void {
  const keys = SECTIONS.find((s) => s.id === "hotkeys")!.fields;
  $("guide-keys").replaceChildren(
    ...keys.map((f) => {
      const accel = String(dotted(snapshot.effective, f.key) ?? "");
      return el("tr", {}, el("td", { textContent: f.label }), el("td", { textContent: keyLabel(accel) }));
    }),
  );
}

function render(mics: string[]): void {
  nav.replaceChildren();
  form.replaceChildren();
  const g = el("button", { type: "button", textContent: "Справка" });
  g.dataset.section = GUIDE;
  g.onclick = () => showSection(GUIDE);
  nav.append(el("li", {}, g));
  renderGuideKeys();
  for (const sec of SECTIONS) {
    if (api.isMac && sec.id === "brand") continue;
    const b = el("button", { type: "button", textContent: sec.title });
    b.dataset.section = sec.id;
    b.onclick = () => showSection(sec.id);
    nav.append(el("li", {}, b));

    const fs = el("fieldset", {}, el("legend", {}, el("h2", { textContent: sec.title })));
    fs.dataset.section = sec.id;
    if (sec.note) fs.append(el("p", { className: "note", textContent: sec.note }));
    for (const f of sec.fields) {
      if (api.isMac && (f.key === "stt.cudaDir" || f.key === "stt.vulkanDir" || f.key === "stt.gpuDevice")) continue;
      const id = `f-${f.key.replace(/\./g, "-")}`;
      // The connection type is derived from backend+provider in syncLlm, never saved itself.
      const value = f.kind === "llmtype" ? "key" : dotted(snapshot.effective, f.key) ?? dotted(snapshot.raw, f.key);
      const [ctl, read] = control(f, value, id, mics);
      if (f.kind !== "llmtype") {
        readers.set(f.key, read);
        initial.set(f.key, JSON.stringify(read()));
      }
      const label = el("label", { htmlFor: id, textContent: f.label });
      const body = el("div", { className: "control" }, ctl);
      if (f.hint) body.append(el("p", { className: "hint", id: `${id}-hint`, textContent: f.hint }));
      const row = el("div", { className: "field" }, label, body);
      rows.set(f.key, { field: f, row });
      fs.append(row);
    }
    form.append(fs);
  }
  form.append(modelList);
  syncLlm(false);
  for (const key of ["llmType", BACKEND, PROVIDER]) input(key)?.addEventListener("change", () => syncLlm(true));
  const asked = location.hash.slice(1);
  showSection(asked === GUIDE || SECTIONS.some((s) => s.id === asked) ? asked : SECTIONS[0]!.id);
}

const input = (key: string) => document.getElementById(`f-${key.replace(/\./g, "-")}`) as HTMLInputElement | HTMLSelectElement | null;

/** Fits the answer fields to the connection: which rows show, the model suggestions, the provider's note.
 * `switched`: the user just changed the connection, so models the new one does not offer get its defaults. */
function syncLlm(switched: boolean): void {
  const be = input(BACKEND);
  const pv = input(PROVIDER);
  const tp = input("llmType");
  if (!be || !pv || !tp) return;
  if (switched) {
    if (tp.value === "subscription") be.value = "claude-code";
    else if (tp.value === "local") {
      be.value = "openai";
      if (!provider(pv.value).local) pv.value = "ollama";
    } else {
      if (!pv.value || provider(pv.value).local) pv.value = "anthropic";
      be.value = pv.value === "anthropic" ? "api" : "openai";
    }
  } else {
    const t = connectionType(be.value, pv.value);
    tp.value = t;
    if (t === "key") {
      // A hand-edited config: backend api is always Anthropic; openai never points at anthropic.
      if (be.value === "api") pv.value = "anthropic";
      if (be.value === "openai" && pv.value === "anthropic") be.value = "api";
    }
  }
  rows.get(BACKEND)!.row.hidden = true;
  const backend = be.value;
  const prov = pv.value;
  for (const { field, row } of rows.values()) {
    if (field.show) row.hidden = !field.show.is.includes(input(field.show.key)?.value ?? "");
  }
  if (switched) listedModels = [];
  const offered = modelChoices(backend, prov);
  const choices = backend === "openai" ? [...offered, ...listedModels.filter((m) => !offered.includes(m))] : offered;
  const names = new Map(CLAUDE_MODELS);
  modelList.replaceChildren(...choices.map((m) => el("option", { value: m, textContent: names.get(m) ?? "" })));
  const hint = document.getElementById(`f-${PROVIDER.replace(/\./g, "-")}-hint`);
  if (hint) {
    const p = provider(prov);
    hint.textContent = p.keyUrl ? `${p.hint} Ключ: ${p.keyUrl}` : p.hint;
  }
  const key = rows.get("llm.apiKey")?.row;
  if (key) key.hidden = backend !== "openai" || Boolean(provider(prov).local);
  if (!switched) return;
  // The «Адрес API» override belongs to the chosen provider: a stale one (e.g. bigmodel.cn from
  // plain GLM) would silently point a Coding Plan key at the pay-as-you-go endpoint.
  const bu = input("llm.baseUrl");
  if (bu) bu.value = "";
  const defaults = defaultModels(backend, prov);
  MODEL_KEYS.forEach((k, n) => {
    const i = input(k);
    if (i && !choices.includes(i.value)) i.value = defaults[n]!;
  });
  markDirty();
}

function changes(): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [key, read] of readers) {
    const v = read();
    if (JSON.stringify(v) !== initial.get(key)) out[key] = v;
  }
  return out;
}

function markDirty(): void {
  const n = Object.keys(changes()).length;
  saveState.className = n ? "pending" : "";
  saveState.textContent = n ? `Несохранённых изменений: ${n}` : "";
}

form.addEventListener("input", markDirty);
form.addEventListener("change", markDirty);

form.addEventListener("submit", async (e) => {
  e.preventDefault();
  const bad = form.querySelector<HTMLInputElement>(":invalid");
  if (bad) {
    showSection(bad.closest("fieldset")!.dataset.section!);
    bad.reportValidity();
    bad.focus();
    return;
  }
  const patch = changes();
  if (!Object.keys(patch).length) {
    saveState.className = "";
    saveState.textContent = "Нечего сохранять.";
    return;
  }
  // Claude settings apply in place; audio, recognition and paths restart the core, and in a call the
  // answer being written is cut off.
  const restarts = Object.keys(patch).some((k) => !appliesWithoutRestart(k));
  const call = restarts ? await api.calls.current().catch(() => null) : null;
  if (call?.dir && !(await askConfirm(`Идёт звонок «${call.title}». Сохранение перезапустит ядро на несколько секунд: подсказка, которая пишется сейчас, оборвётся. Сохранить?`, "Сохранить"))) return;
  saveBtn.disabled = true;
  saveState.className = "";
  saveState.textContent = "Сохраняю…";
  const res = await api.saveConfig(patch).catch((e) => ({ ok: false as const, error: String(e), live: false }));
  saveBtn.disabled = false;
  if (!res.ok) {
    saveState.className = "error";
    saveState.textContent = `Не сохранено: ${res.error}`;
    return;
  }
  for (const [k, v] of Object.entries(patch)) initial.set(k, JSON.stringify(v));
  if (Object.keys(patch).some((k) => k.startsWith("hotkeys."))) {
    failedHotkeys = await api.hotkeyFailures();
    hotkeysChanged();
  }
  saveState.className = "done";
  saveState.textContent = restarts ? "Сохранено. Ядро перезапускается." : res.live ? "Сохранено и применено." : "Сохранено.";
});

$("btn-cancel").onclick = async () => {
  if (Object.keys(changes()).length && !(await askConfirm("Закрыть без сохранения изменений?", "Закрыть", "Отмена", true))) return;
  api.closeWindow();
};

guardPopups();
api.update.onChange(renderUpdate);
void api.update.state().then(renderUpdate);
// Opened again from an overlay's «?» or the tray while this window is up.
api.onUi((m) => m.kind === "section" && showSection(m.id));
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !document.querySelector("dialog[open]")) $("btn-cancel").click();
});

(async () => {
  snapshot = await api.loadConfig();
  const mics = await api.listMics().catch(() => []);
  failedHotkeys = await api.hotkeyFailures().catch(() => []);
  render(mics);
  hotkeysChanged();
})();
