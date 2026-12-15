// The core's dataDir, resolved the way `Config::load` does it in `core/suflyor-core/src/config.rs`:
// an absolute path as is, a relative one against the config file's folder (else the bundled
// resources), and the default Documents/Suflyor. Pure for the startup path and its test.
import fs from "node:fs";
import path from "node:path";

export function resolveDataDir(
  raw: Record<string, unknown>,
  configFile: string,
  documents: string,
  resources: string,
  exists: (p: string) => boolean = fs.existsSync,
): string {
  const configured = typeof raw.dataDir === "string" ? raw.dataDir : "";
  if (!configured.trim()) return path.join(documents, "Suflyor");
  if (path.isAbsolute(configured)) return configured;
  const beside = path.resolve(path.dirname(configFile), configured);
  if (exists(beside)) return beside;
  const bundled = path.resolve(resources, configured);
  return exists(bundled) ? bundled : beside;
}
