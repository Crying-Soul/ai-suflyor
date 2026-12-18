// The CUDA backend for whisper (NVIDIA): ~1.1 GB of DLLs the installer leaves out.
// Taken from the whisper.cpp release the bundled whisper.dll comes from (whisper/VERSION,
// written by get-whisper.ps1): a mismatched ggml-cuda.dll loads fine and segfaults the core
// at the first model load, so the pack is stamped with the tag and re-downloaded on a bump.
import { execFile } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { promisify } from "node:util";
import { apiFetch, bundledTag, sha256, type Job } from "./models.ts";
import { fetchFile, pack } from "./pack.ts";

const TAG = bundledTag();
const ASSET = "whisper-bin-win-cuda-12.4.0-x64.zip";
const ZIP_URL = TAG ? `https://github.com/ggml-org/whisper.cpp/releases/download/${TAG}/${ASSET}` : "";
const ZIP = "whisper-cuda.zip";
/** What ggml-cuda.dll needs; the rest of the archive duplicates the bundled DLLs. */
const FILES = ["ggml-cuda.dll", "cudart64_12.dll", "cublas64_12.dll", "cublasLt64_12.dll"];

/** The asset's digest from the GitHub API: an archive under the tag's URL that does not match
    GitHub's own hash must not install (these DLLs load into the core). */
async function zipSha256(job: Job): Promise<string> {
  if (!TAG) throw new Error("рядом с whisper.dll нет VERSION: обновите установку");
  const r = await apiFetch()(`https://api.github.com/repos/ggml-org/whisper.cpp/releases/tags/${TAG}`, {
    signal: job.controller.signal,
    headers: { "User-Agent": "suflyor" },
  });
  if (!r.ok) throw new Error(`список релизов whisper.cpp: HTTP ${r.status}`);
  let release: { assets?: { name?: string; digest?: string }[] };
  try {
    release = (await r.json()) as typeof release;
  } catch {
    throw new Error("список релизов whisper.cpp: ответ не JSON (прокси?)");
  }
  const digest = release.assets?.find((a) => a.name === ASSET)?.digest ?? "";
  return digest.startsWith("sha256:") ? digest.slice("sha256:".length) : "";
}

export const cuda = pack({
  info: { id: "cuda", label: "CUDA для Whisper", sizeMb: 701, note: "Распознавание на видеокарте NVIDIA, в несколько раз быстрее. Без неё Whisper работает на процессоре." },
  files: FILES,
  progress: [ZIP, `${ZIP}.part`],
  tag: { file: "tag.txt", want: () => TAG },
  async install(dir, job) {
    // Download first: a resume of an interrupted run completes even without the API.
    const zip = path.join(dir, ZIP);
    await fetchFile(ZIP_URL, zip, job);
    const want = await zipSha256(job);
    if (!want) throw new Error("не удалось сверить отпечаток архива CUDA (GitHub API), попробуйте позже");
    if ((await sha256(zip)) !== want) {
      fs.rmSync(zip, { force: true });
      throw new Error("архив CUDA повреждён или подменён (sha256 не совпал), скачайте ещё раз");
    }
    const tmp = path.join(dir, "unpack");
    fs.rmSync(tmp, { recursive: true, force: true });
    fs.mkdirSync(tmp);
    // Windows' own bsdtar reads zip; a tar earlier in PATH (Git's) may not.
    const tar = path.join(process.env.SystemRoot ?? "C:\\Windows", "System32", "tar.exe");
    await promisify(execFile)(tar, ["-xf", zip, "-C", tmp, ...FILES.map((f) => `Release/${f}`)], { windowsHide: true });
    for (const f of FILES) fs.renameSync(path.join(tmp, "Release", f), path.join(dir, f));
    fs.rmSync(tmp, { recursive: true, force: true });
    fs.rmSync(zip, { force: true });
  },
});
