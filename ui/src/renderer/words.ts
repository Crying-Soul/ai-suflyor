// What the windows say, as pure functions (no DOM): loaded by tests as well as the pages.
import type { ErrorKind, Status, SttState } from "../shared/protocol";

/** "CommandOrControl+Alt+PageUp" as the user reads it: "Ctrl+Alt+PageUp". */
export function keyLabel(accel: string, isMac = false): string {
  const label = accel.replace(/CommandOrControl|CmdOrCtrl/g, isMac ? "⌘" : "Ctrl");
  return isMac ? label.replace(/Command|Super|Meta/g, "⌘").replace(/Control|Ctrl/g, "⌃").replace(/Alt|Option/g, "⌥") : label;
}

/** Russian label of the core's STT state. */
export function sttLabel(stt: SttState): string {
  switch (stt.state) {
    case "off":
      return "распознавание выключено";
    case "loading":
      return "загружаю модель речи…";
    case "ready":
      return stt.gpu ? "готово, GPU" : "готово, CPU";
    // The raw cause goes to the tooltip; «Проверка готовности» names the fix.
    case "error":
      return "распознавание не запущено";
  }
}

/** A model failure in words, by its kind (the raw cause goes to a tooltip or a fold, never in front).
 * Neutral wording: the model may be Claude, GPT, GigaChat or a local one. */
export function humanError(kind: ErrorKind | undefined): string {
  switch (kind) {
    case "timeout":
      return "Модель не ответила вовремя";
    case "auth":
      return "Модель не подключена: проверьте ключ или вход";
    case "rate_limit":
    case "overloaded":
      return "Модель перегружена, повторите через минуту";
    case "quota":
      return "На счёте провайдера закончились деньги или лимит";
    case "network":
      return "Нет связи с моделью";
    case "region":
      return "Провайдер не пускает эту сеть: смените сервер VPN";
    case "refused":
      return "Модель отказалась отвечать на этот вопрос";
    default:
      return "Модель недоступна";
  }
}

/** core_down in words: restarting by itself, or stopped for good (then the tray restarts it). */
export function coreDownText(raw: string): string {
  return /gave up/.test(raw) ? "Ядро остановилось. Перезапуск: значок в трее → «Перезапустить ядро»" : "Ядро перезапускается…";
}

export function modelLabel(s: Status): string {
  return s.model.replace(/^claude-/, "").replace(/-(\d+)-(\d+)$/, " $1.$2");
}
