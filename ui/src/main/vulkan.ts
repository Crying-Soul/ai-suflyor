// The Vulkan backend for whisper (AMD/Intel GPUs): one small DLL, no runtime of its own
// (vulkan-1.dll ships with the GPU driver). Built by CI (.github/workflows/vulkan.yml,
// scripts/build-vulkan.ps1) from the whisper.cpp release the bundled whisper.dll comes from
// (whisper/VERSION, see bundledTag): a mismatched ggml-vulkan.dll segfaults the core.
import { execFile } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { promisify } from "node:util";
// .ts: node --test runs this file unbundled
import { bundledTag, sha256 } from "./models.ts";
import { fetchFile, pack } from "./pack.ts";

/** The whisper.cpp tag the backend was built from: bump the release with whisper/VERSION. */
export const TAG = bundledTag() ?? "b5907";
const RELEASE = `https://github.com/Crying-Soul/ai-suflyor/releases/download/whisper-vulkan-${TAG}`;
export const ZIP_URL = `${RELEASE}/whisper-vulkan-${TAG}-x64.zip`;
/** Pinned by hand from the CI build output: these DLLs load into the core, so a swapped archive must not install. */
export const ZIP_SHA256 = "9736ce7d82c6affccd6a1657c013a6316ca20c61d0b079f803758dced32c4e96";
const ZIP = "whisper-vulkan.zip";
/** The zip is flat; ggml-vulkan.dll needs nothing next to it: vulkan-1.dll comes with the GPU driver. */
const FILES = ["ggml-vulkan.dll"];

export const vulkan = pack({
  info: {
    id: "vulkan",
    label: "Vulkan для Whisper",
    sizeMb: 13,
    note: "Распознавание на видеокарте AMD или Intel, в несколько раз быстрее. Без неё Whisper работает на процессоре.",
  },
  files: FILES,
  progress: [ZIP, `${ZIP}.part`],
  tag: { file: "tag.txt", want: () => TAG },
  async install(dir, job) {
    const zip = path.join(dir, ZIP);
    await fetchFile(ZIP_URL, zip, job);
    if ((await sha256(zip)) !== ZIP_SHA256) {
      fs.rmSync(zip, { force: true });
      throw new Error("архив Vulkan повреждён или подменён (sha256 не совпал), скачайте ещё раз");
    }
    const tmp = path.join(dir, "unpack");
    fs.rmSync(tmp, { recursive: true, force: true });
    fs.mkdirSync(tmp);
    // Windows' own bsdtar reads zip; a tar earlier in PATH (Git's) may not.
    const tar = path.join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe");
    await promisify(execFile)(tar, ["-xf", zip, "-C", tmp], { windowsHide: true });
    for (const f of FILES) fs.renameSync(path.join(tmp, f), path.join(dir, f));
    fs.rmSync(tmp, { recursive: true, force: true });
    fs.rmSync(zip, { force: true });
  },
});
