// Branding state on disk, parsed without Electron so tests can load it directly.
export interface State {
  /** The custom name; null: the original name and icon. */
  name: string | null;
  /** A custom icon is stored in `iconFile()`. */
  icon: boolean;
  /** What the copy on disk was built from (`stamp`); differs after an update or a change. */
  built?: string;
  /** Names of earlier copies to delete once they no longer run. */
  old: string[];
  /** Why the last change failed; shown in Settings until the next change. */
  error?: string;
}

export function stateFromJSON(text: string): State {
  try {
    const s = JSON.parse(text);
    return { name: typeof s.name === "string" ? s.name : null, icon: s.icon === true, built: s.built, old: Array.isArray(s.old) ? s.old : [], error: s.error };
  } catch {
    return { name: null, icon: false, built: undefined, old: [], error: undefined };
  }
}
