// The app's windows: the two overlays (positions, presets, zoom, theme survive restarts) and the normal windows.
import { app, BrowserWindow, screen, type Rectangle } from "electron";
import fs from "node:fs";
import path from "node:path";
import type { ThemeId, UiMessage } from "../shared/protocol";
import { toTheme } from "../shared/protocol";
import { customIcon } from "./branding";
import { markImage } from "./tray";
import { isMac } from "./config";
import { writeAtomic } from "./json-file";

type OverlayName = "transcript" | "hints";

/** Every open window; null/absent when closed. */
export const wins: {
  overlays: Partial<Record<OverlayName, BrowserWindow>>;
  settings: BrowserWindow | null;
  calls: BrowserWindow | null;
  ready: BrowserWindow | null;
} = { overlays: {}, settings: null, calls: null, ready: null };
const overlays = wins.overlays;
/** Overlay pages load while hidden; they are shown once the startup readiness check is known. */
let overlaysAllowed = true;
const overlayReady = new WeakSet<BrowserWindow>();
/** Debug mode: windows stay visible in capture (the normal mode hides them from shares and OBS). */
let captureVisible = false;

export function setCaptureVisible(visible: boolean): void {
  captureVisible = visible;
  for (const w of BrowserWindow.getAllWindows()) w.setContentProtection(!visible);
}

/** Per theme: the window background before the page paints and the native caption buttons (each theme's paper and ink in sRGB). */
const CHROME: Record<ThemeId, { paper: string; symbol: string }> = {
  graphite: { paper: "#161618", symbol: "#f2f1ee" },
  night: { paper: "#000000", symbol: "#e9e8e4" },
  day: { paper: "#f6f5f1", symbol: "#16161a" },
  contrast: { paper: "#000000", symbol: "#ffffff" },
};
const paper = () => CHROME[win.theme].paper;
const titleBar = () => ({ color: paper(), symbolColor: CHROME[win.theme].symbol, height: 40 });

/** The taskbar and Alt+Tab icon of the normal windows (overlays stay out of both). */
let icon: Electron.NativeImage | undefined;
const windowIcon = () => (icon ??= customIcon() ?? markImage([[32, 1], [64, 2]]));

function webPreferences(): Electron.WebPreferences {
  return { preload: path.join(__dirname, "preload.js"), contextIsolation: true, nodeIntegration: false, sandbox: true };
}

// ---------- overlay windows: positions survive restarts ----------

const stateFile = () => path.join(app.getPath("userData"), "windows.json");

/** Two position presets (at the desk, by the camera) and the text zoom. */
type Preset = "normal" | "camera";
interface WinState {
  preset: Preset;
  normal: Partial<Record<OverlayName, Rectangle>>;
  camera: Partial<Record<OverlayName, Rectangle>>;
  zoom: number;
  theme: ThemeId;
}

function loadState(): WinState {
  let raw: Record<string, unknown> = {};
  try {
    raw = JSON.parse(fs.readFileSync(stateFile(), "utf8"));
  } catch {}
  // The first version stored {transcript, hints} only: that is the normal preset.
  const normal = (raw.normal ?? { transcript: raw.transcript, hints: raw.hints }) as WinState["normal"];
  return { preset: raw.preset === "camera" ? "camera" : "normal", normal, camera: (raw.camera ?? {}) as WinState["camera"], zoom: Number(raw.zoom) || 1, theme: toTheme(raw.theme) };
}

const win = loadState();
let saveTimer: NodeJS.Timeout | undefined;
function saveState(): void {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    try {
      writeAtomic(stateFile(), JSON.stringify(win));
    } catch (e) {
      console.warn(`[windows] cannot save positions: ${e}`);
    }
  }, 500);
}

/** A saved rectangle is usable only if a good part of it is on a connected display. */
function onScreen(r: Rectangle | undefined): r is Rectangle {
  return Boolean(r) && screen.getAllDisplays().some(({ workArea: a }) => {
    const w = Math.min(r!.x + r!.width, a.x + a.width) - Math.max(r!.x, a.x);
    const h = Math.min(r!.y + r!.height, a.y + a.height) - Math.max(r!.y, a.y);
    return w >= 120 && h >= 80;
  });
}

/** By the camera the hints shrink to a strip at the top centre of their display: eyes stay near the lens. */
function cameraStrip(): Rectangle {
  const near = overlays.hints ? screen.getDisplayMatching(overlays.hints.getBounds()) : screen.getPrimaryDisplay();
  const a = near.workArea;
  const width = Math.min(640, a.width - 40);
  return { x: Math.round(a.x + (a.width - width) / 2), y: a.y + 8, width, height: 168 };
}

function boundsFor(name: OverlayName, preset: Preset): Rectangle {
  const saved = win[preset][name];
  if (onScreen(saved)) return saved;
  if (preset === "camera") return name === "hints" ? cameraStrip() : boundsFor(name, "normal");
  return defaultBounds(name);
}

function defaultBounds(name: OverlayName): Rectangle {
  const a = screen.getPrimaryDisplay().workArea;
  if (isMac && name === "hints") {
    const width = Math.min(780, a.width - 80);
    const height = Math.min(360, a.height - 100);
    return { x: Math.round(a.x + (a.width - width) / 2), y: a.y + a.height - height - 40, width, height };
  }
  return name === "transcript"
    ? { x: a.x + 40, y: a.y + 40, width: 420, height: Math.min(640, a.height - 80) }
    : { x: a.x + a.width - 500, y: a.y + 40, width: 460, height: Math.min(560, a.height - 80) };
}

/** Loads a page with the theme in its URL, so it paints in that theme from the first frame. */
function load(w: BrowserWindow, page: string, hash?: string): void {
  void w.loadFile(path.join(__dirname, `${page}.html`), { query: { theme: win.theme, presentation: isMac ? (page === "hints" ? "hud" : page === "transcript" ? "transcript" : "") : "" }, hash });
}

export function setTheme(id: ThemeId): void {
  win.theme = id;
  saveState();
  for (const w of BrowserWindow.getAllWindows()) {
    w.setBackgroundColor(isMac && w === overlays.hints ? "#00000000" : paper());
    // Only the normal windows have native caption buttons; overlays are frameless.
    if (!isMac && (w === wins.settings || w === wins.calls || w === wins.ready)) w.setTitleBarOverlay(titleBar());
    sendUi(w, { kind: "theme", id });
  }
}

/** `replay` sends a reloaded page what it missed (the last status and call). */
export function createOverlay(name: OverlayName, replay: (w: BrowserWindow) => void): void {
  const mini = win.preset === "camera" && name === "hints";
  const hud = isMac && name === "hints";
  const separateTranscript = isMac && name === "transcript";
  const w = new BrowserWindow({
    ...boundsFor(name, win.preset),
    minWidth: 320,
    minHeight: mini ? 120 : 260,
    frame: separateTranscript,
    titleBarStyle: separateTranscript ? "hidden" : undefined,
    trafficLightPosition: separateTranscript ? { x: 14, y: 13 } : undefined,
    type: hud ? "panel" : undefined,
    transparent: hud,
    hasShadow: !hud,
    resizable: !hud,
    minimizable: !hud,
    maximizable: !hud,
    fullscreenable: !hud,
    closable: !hud,
    // Clicks work, but the keyboard stays in the call app: typing in chat is never stolen.
    focusable: separateTranscript,
    // Not in the taskbar or Alt+Tab, where a share or a recording could show its preview.
    skipTaskbar: !separateTranscript,
    // Opaque: a transparent frameless window loses edge resizing on Windows.
    backgroundColor: hud ? "#00000000" : paper(),
    alwaysOnTop: !separateTranscript,
    show: false,
    title: name === "transcript" ? "Транскрипт" : hud ? "Suflyor HUD" : "Подсказки",
    webPreferences: webPreferences(),
  });
  if (!separateTranscript) w.setAlwaysOnTop(true, "screen-saver");
  if (hud) {
    w.setVisibleOnAllWorkspaces(true, { visibleOnFullScreen: true, skipTransformProcessType: true });
    w.setIgnoreMouseEvents(clickThrough, { forward: true });
    w.on("page-title-updated", (e) => e.preventDefault());
  }
  w.setContentProtection(!captureVisible);
  load(w, name);
  w.once("ready-to-show", () => {
    overlayReady.add(w);
    if (!separateTranscript && overlaysAllowed) w.showInactive();
  });
  if (separateTranscript) {
    w.on("close", (e) => {
      if (!quitting) { e.preventDefault(); w.hide(); }
    });
  }
  // Replay the last status after a renderer (re)load.
  w.webContents.on("did-finish-load", () => {
    w.webContents.setZoomFactor(win.zoom);
    sendUi(w);
    replay(w);
  });
  const save = () => {
    win[win.preset][name] = w.getBounds();
    saveState();
  };
  w.on("moved", save);
  w.on("resized", save);
  w.on("closed", () => delete overlays[name]);
  overlays[name] = w;
}

/** Startup readiness resolved: show the overlays that already loaded while hidden. */
export function setOverlaysAllowed(allow: boolean): void {
  overlaysAllowed = allow;
  if (!allow) return;
  for (const [name, w] of Object.entries(overlays) as [OverlayName, BrowserWindow][]) {
    if ((name === "transcript" && isMac) || w.isDestroyed() || !overlayReady.has(w)) continue;
    if (!w.isVisible()) w.showInactive();
  }
}

// ---------- in-call comfort: presets, click-through, zoom ----------

let clickThrough = isMac;
let quitting = false;
app.on("before-quit", () => {
  quitting = true;
  // The HUD has no close button during use, but must let app.quit close it.
  if (isMac) overlays.hints?.setClosable(true);
});

export function sendUi(w: BrowserWindow | undefined, m?: UiMessage): void {
  w?.webContents.send("ui", m ?? { kind: "mode", mini: win.preset === "camera" && (!isMac || w === overlays.hints), clickThrough: clickThrough && (!isMac || w === overlays.hints), hud: isMac && w === overlays.hints, separateTranscript: isMac && w === overlays.transcript });
}

export function togglePreset(): void {
  win.preset = win.preset === "camera" ? "normal" : "camera";
  for (const [name, w] of Object.entries(overlays) as [OverlayName, BrowserWindow][]) {
    if (isMac && name === "transcript") continue;
    w.setMinimumSize(320, win.preset === "camera" && name === "hints" ? 120 : 260);
    w.setBounds(boundsFor(name, win.preset));
    sendUi(w);
  }
  saveState();
}

export function toggleClickThrough(): void {
  clickThrough = !clickThrough;
  for (const w of Object.values(overlays)) {
    if (isMac && w === overlays.transcript) continue;
    w.setIgnoreMouseEvents(clickThrough, { forward: true });
    sendUi(w);
  }
}

export function zoom(delta: number): void {
  win.zoom = Math.round(Math.min(1.6, Math.max(0.7, win.zoom + delta)) * 10) / 10;
  for (const w of Object.values(overlays)) w.webContents.setZoomFactor(win.zoom);
  saveState();
}

/** Brings back a normal window, minimized too (Win+D): with no taskbar button the tray is the only way back. */
function raise(w: BrowserWindow): void {
  if (w.isMinimized()) w.restore();
  if (isMac) {
    if (!onScreen(w.getBounds())) w.center();
    app.focus({ steal: true });
    w.show();
  }
  w.focus();
}

/** One protected utility window: no taskbar button (a full-screen share shows the taskbar) and no
 * taskbar entry to restore from (the tray raises it); the content stays out of screen shares —
 * settings show the API key and user context, calls show CVs, notes and transcripts. */
function openUtility(name: "settings" | "calls" | "ready", page: string, size: { width: number; height: number; minWidth: number; minHeight: number }, title: string, section?: string): void {
  const existing = wins[name];
  if (existing) {
    if (name === "settings" && section) sendUi(existing, { kind: "section", id: section });
    raise(existing);
    return;
  }
  const w = new BrowserWindow({
    ...size,
    title,
    backgroundColor: paper(),
    skipTaskbar: true,
    minimizable: false,
    titleBarStyle: "hidden",
    titleBarOverlay: isMac ? false : titleBar(),
    trafficLightPosition: isMac ? { x: 14, y: 13 } : undefined,
    icon: windowIcon(),
    show: false,
    webPreferences: webPreferences(),
  });
  w.once("ready-to-show", () => isMac ? raise(w) : w.show());
  w.setContentProtection(!captureVisible);
  load(w, page, section);
  w.on("closed", () => (wins[name] = null));
  wins[name] = w;
}

/** `section`: the Settings section to show ("guide" is the in-app guide). */
export function openSettings(section?: string): void {
  openUtility("settings", "settings", { width: 820, height: 640, minWidth: 640, minHeight: 480 }, "Настройки", section);
}

export function openCalls(): void {
  openUtility("calls", "calls", { width: 1040, height: 720, minWidth: 720, minHeight: 480 }, "Звонки");
}

/** Hides both overlays if any is visible, otherwise shows both. */
export function toggleWindows(): void {
  const all = Object.values(overlays).filter((w) => !isMac || w === overlays.hints);
  const anyVisible = all.some((w) => w.isVisible());
  for (const w of all) {
    if (anyVisible) w.hide();
    else if (overlaysAllowed && overlayReady.has(w)) w.showInactive();
  }
}

export function openReady(): void {
  openUtility("ready", "ready", { width: 600, height: 680, minWidth: 480, minHeight: 420 }, "Проверка готовности");
}


/** The Mac transcript is a separate, focusable window; keep its history while hidden. */
export function openTranscript(): void {
  const w = overlays.transcript;
  if (w) { w.show(); w.focus(); }
}
