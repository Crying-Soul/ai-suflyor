// The app's only always-present handle: overlays skip the taskbar, so without this a hidden
// overlay pair could be found only by hotkey, and there was no way to quit.
import { app, Menu, Tray, nativeImage } from "electron";
import { rasterize } from "../shared/mark";
import { customIcon, customName } from "./branding";
import { updatesSupported } from "./update";

interface TrayActions {
  toggleWindows(): void;
  openCalls(): void;
  openTranscript(): void;
  openSettings(section?: string): void;
  togglePreset(): void;
  toggleClickThrough(): void;
  openReady(): void;
  checkUpdates(): void;
  restartCore(): void;
  quit(): void;
}

/** The app's mark (src/shared/mark.ts) at the given sizes: tray, window and taskbar icons. */
export function markImage(sizes: [size: number, scale: number][] = [[16, 1], [32, 2]]): Electron.NativeImage {
  const img = nativeImage.createEmpty();
  for (const [size, scale] of sizes) {
    const rgba = rasterize(size);
    // createFromBitmap takes BGRA.
    const bgra = Buffer.from(rgba);
    for (let i = 0; i < bgra.length; i += 4) {
      bgra[i] = rgba[i + 2]!;
      bgra[i + 2] = rgba[i]!;
    }
    img.addRepresentation({ scaleFactor: scale, width: size, height: size, buffer: nativeImage.createFromBitmap(bgra, { width: size, height: size }).toPNG() });
  }
  return img;
}

// Held at module level: a collected Tray takes its icon with it.
let tray: Tray | null = null;

export function createTray(a: TrayActions): void {
  // The custom icon and name (Settings → Кастомизация) are on disk before the tray exists: no switch-over.
  tray = new Tray(customIcon() ?? markImage());
  // No call title here: hovering the tray during a full-screen share would show it.
  tray.setToolTip(customName() ?? app.getName());
  tray.setContextMenu(
    Menu.buildFromTemplate([
      { label: process.platform === "darwin" ? "Показать или скрыть подсказку" : "Показать или скрыть окна", click: a.toggleWindows },
      ...(process.platform === "darwin" ? [{ label: "Транскрипт", click: a.openTranscript }] : []),
      { label: "Звонки", click: a.openCalls },
      { label: "Настройки", click: () => a.openSettings() },
      { label: "Справка", click: () => a.openSettings("guide") },
      { label: "Проверка готовности", click: a.openReady },
      ...(updatesSupported ? [{ label: "Проверить обновления", click: a.checkUpdates }] : []),
      { label: "Перезапустить ядро", click: a.restartCore },
      { type: "separator" },
      { label: "«У камеры»", click: a.togglePreset },
      { label: process.platform === "darwin" ? "Переместить подсказку / пропускать клики" : "Клики сквозь окна", click: a.toggleClickThrough },
      { type: "separator" },
      { label: "Выход", click: a.quit },
    ]),
  );
  // On macOS a click opens the native menu. It must not also hide the HUD.
  if (process.platform !== "darwin") tray.on("click", a.toggleWindows);
}
