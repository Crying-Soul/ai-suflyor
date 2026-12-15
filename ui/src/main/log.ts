// Log files the user can send: everything main prints (core stderr included) goes to userData/logs/YYYY-MM-DD.log.
import fs from "node:fs";
import path from "node:path";
import { format } from "node:util";

const KEEP_DAYS = 7;

const day = (d: Date) => `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;

/** Deletes `*.log` files older than `keepDays`; returns the names removed. */
export function prune(dir: string, now = Date.now(), keepDays = KEEP_DAYS): string[] {
  const removed: string[] = [];
  for (const name of fs.existsSync(dir) ? fs.readdirSync(dir) : []) {
    const file = path.join(dir, name);
    if (name.endsWith(".log") && now - fs.statSync(file).mtimeMs > keepDays * 86_400_000) {
      fs.rmSync(file, { force: true });
      removed.push(name);
    }
  }
  return removed;
}

/** Buffered log file writer: lines collect briefly and go out as one append per file per batch. */
export function createLogSink(dir: string, delayMs = 100) {
  const pending = new Map<string, string[]>();
  let timer: NodeJS.Timeout | null = null;
  const flush = () => {
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
    if (!pending.size) return;
    const entries = [...pending];
    pending.clear();
    for (const [file, lines] of entries) {
      try {
        fs.appendFileSync(file, lines.join(""));
      } catch {
        // a full or locked disk must not crash the app
      }
    }
  };
  const log = (now: Date, line: string) => {
    const file = path.join(dir, `${day(now)}.log`);
    let lines = pending.get(file);
    if (!lines) {
      lines = [];
      pending.set(file, lines);
    }
    lines.push(line);
    if (!timer) {
      timer = setTimeout(() => {
        timer = null;
        flush();
      }, delayMs);
    }
  };
  return { log, flush };
}

let sink: ReturnType<typeof createLogSink> | null = null;

/** Writes pending lines synchronously before an immediate exit (hand-over, crash, quit). */
export function flushLogs(): void {
  sink?.flush();
}

/** Tees console.log/warn/error into the day's file. */
export function startLogs(dir: string): void {
  fs.mkdirSync(dir, { recursive: true });
  prune(dir);
  const buffered = createLogSink(dir);
  sink = buffered;
  const write = (level: string, args: unknown[]) => {
    const now = new Date();
    const time = `${now.toTimeString().slice(0, 8)}.${String(now.getMilliseconds()).padStart(3, "0")}`;
    buffered.log(now, `${time} ${level} ${format(...args)}\n`);
  };
  for (const level of ["log", "warn", "error"] as const) {
    const orig = console[level].bind(console);
    console[level] = (...args: unknown[]) => {
      orig(...args);
      write(level === "log" ? "INFO" : level.toUpperCase(), args);
    };
  }
}
