// config.json: where it is, reading it, and writing dotted keys into it.
import { app } from "electron";
import fs from "node:fs";
import path from "node:path";
import type { Hotkeys } from "../shared/protocol";
import { DEFAULT_HOTKEYS } from "../shared/hotkeys";
import { readJson, setDotted, writeAtomic } from "./json-file";

/**
 * An installed build. Not `isPackaged`: Electron decides that by the exe's name, so the renamed
 * copy of electron.exe (Settings → Кастомизация) in dev would pass for an installed build.
 */
export const isPackaged = app.getAppPath().toLowerCase().startsWith(process.resourcesPath.toLowerCase());

export const isMac = process.platform === "darwin";

/** Project root in dev, bundled resources on macOS, the exe folder on Windows. */
export function rootDir(): string {
  if (!isPackaged) return path.resolve(app.getAppPath(), "..");
  return isMac ? process.resourcesPath : path.dirname(app.getPath("exe"));
}

function findConfig(): string | null {
  const candidates = [path.join(rootDir(), "config.json"), path.join(app.getPath("userData"), "config.json")];
  return candidates.find((p) => fs.existsSync(p)) ?? null;
}

/** Where a new config.json goes when none exists yet (the install folder may be read-only). */
export function newConfigPath(): string {
  return isPackaged ? path.join(app.getPath("userData"), "config.json") : path.join(rootDir(), "config.json");
}

let file = findConfig();

/** The config.json in use; null until one exists. */
export const configPath = (): string | null => file;

/** The stored config as written (no defaults filled in). */
export const readRaw = (): Record<string, unknown> => (file ? readJson(file) : {});

/** Debug mode: app windows stay visible in screen capture and shares. */
export function captureVisible(): boolean {
  const debug = readRaw().debug;
  return typeof debug === "object" && debug !== null && (debug as Record<string, unknown>).captureVisible === true;
}

/** The core's arguments: the config it should read. */
export const coreArgs = () => (file ? ["--config", file] : []);

/** A config path as the core resolves it: against the config's folder. */
export const configRel = (p: string) => path.resolve(path.dirname(file ?? newConfigPath()), p);

export function loadHotkeys(): Hotkeys {
  return { ...DEFAULT_HOTKEYS, ...(readRaw().hotkeys as Partial<Hotkeys> | undefined) };
}

/** Writes dotted keys into the stored config, keeping every key the form does not know. */
export function writeConfig(patch: Record<string, unknown>): { ok: true; path: string } | { ok: false; error: string } {
  const target = file ?? newConfigPath();
  const raw = readRaw();
  setDotted(raw, patch);
  try {
    writeAtomic(target, JSON.stringify(raw, null, 2) + "\n");
  } catch (e) {
    return { ok: false, error: String(e) };
  }
  file = target;
  return { ok: true, path: target };
}
