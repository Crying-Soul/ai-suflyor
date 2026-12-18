<div align="center">
  <img src=".github/media/social-preview.png" alt="Suflyor — local live call prompter" width="720">
  <h1>Suflyor</h1>
  <p><strong>A local-first desktop assistant for live interviews, exams, online tests and calls.</strong></p>
  <p>Listens to both sides of the conversation, transcribes speech locally with whisper.cpp, and streams a short hint plus a full answer from the model you choose.</p>
</div>

<div align="center">
  <a href="https://github.com/Crying-Soul/ai-suflyor/releases/latest">
    <img src="https://img.shields.io/badge/Download-Latest%20Release-blue?style=for-the-badge" alt="Download the latest release">
  </a>
</div>

<div align="center">
  <a href="https://github.com/Crying-Soul/ai-suflyor/actions/workflows/ci.yml"><img src="https://github.com/Crying-Soul/ai-suflyor/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/license-MIT-green" alt="MIT license">
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20Apple%20Silicon-lightgrey" alt="Platforms">
</div>

Suflyor is a Rust core with a thin Electron UI. Audio capture, voice activity detection, speech recognition, transcript cleanup, context assembly and retrieval run on your computer. Only the question, the assembled call context and, when you press the screenshot hotkey, a window capture are sent to the LLM provider you configure.

Use the application only where AI assistance and recording are permitted. You are responsible for consent, confidentiality, and the rules of the interview, exam, meeting, or service you use.

<img src=".github/media/demo.gif" alt="The other side asks a question; the transcript fills in and a quick hint plus a full answer arrive in the hints window" width="968">

## Features

- **Local speech pipeline:** WASAPI capture on Windows and CoreAudio on macOS, native-rate downmix and resampling to 16 kHz, Silero VAD, end-of-turn detection, and whisper.cpp through FFI with CUDA, Vulkan or Metal acceleration.
- **Efficient decoding:** two-lane STT queue (the other side first), speculative pause decoding, local-agreement partials, sticky language detection for short clips, and STT cleanup that removes fillers, collapses decoder loops and canonicalizes spoken technical terms.
- **Interview and exam modes:** interview calls can use HR, technical, system design or final stages and the full profile history. Exam calls are always isolated and answer graded questions from the exam call and its subject folder only.
- **Isolated calls:** for interviews too, an isolated call ignores the profile, earlier calls and the global glossary.
- **Two-tier answers:** a one-line quick hint from a fast model arrives first, followed by a full spoken answer with optional follow-up bullets. Both tiers see the same retrieved excerpts.
- **Question classifier:** a deterministic answer-worthiness classifier filters acknowledgements, greetings, meta talk and reading aloud before automatic answers start.
- **Context folders:** profile, company/project folders and calls store Markdown notes, a glossary and files (PDF up to roughly 300 pages, DOCX, Markdown, text). Folders are imported recursively with nested paths preserved.
- **Automatic glossary:** terms from loaded headings, inline code, bold text and technical tokens are merged with manual glossaries and passed to Whisper as spelling hints.
- **Hybrid retrieval for large contexts:** BM25 plus character n-gram cosine similarity, reciprocal rank fusion, deterministic reranking and STT-aware query rewriting. A generated brief condenses large folders, and a call summary is written when the call ends.
- **Screenshots and translation:** `Ctrl+Alt+S` sends the active window with the last question; the other side's speech can be translated inline while answers stay in the spoken language.
- **Stealth and privacy:** on Windows, Suflyor windows are excluded from supported screen capture and screen sharing; API keys are encrypted with OS facilities; local models can run without any outbound requests.
- **Providers:** Anthropic Messages API, Claude Code (`claude -p` stream-json), and any OpenAI-compatible endpoint including OpenAI, DeepSeek, Qwen, OpenRouter, GigaChat, Ollama and LM Studio.
- **Customizable UI:** Russian interface, graphitic default theme plus light, night and contrast themes, transcript and hints overlays, and a camera-edge mini mode.

<img src=".github/media/screen.gif" alt="The interviewer shares code; the screenshot hotkey sends the active window and an explanation arrives" width="1096">

## Modes and context

| Mode | Context used | Behaviour |
| --- | --- | --- |
| Interview | Profile, company folder, earlier calls in the folder, current call | Stage focus for HR, technical, system design or final; uses real experience from the profile when a question asks about it |
| Interview, isolated | Current call and its folder only | Profile, earlier calls and global glossary are excluded |
| Exam / online test | Current exam call and its subject folder only | Always isolated; answers the graded question from the materials, with no personal experience or self-introduction |

Context is assembled in a stable order (profile, folder, earlier calls, current call) so the prompt cache stays warm. Large corpora are condensed into a cached brief; documents are retrieved per question through the hybrid index. A separate preview shows the assembled prompt, token estimate and merged glossary.

## Quick start

1. Download `Suflyor-Setup-<version>.exe` from the [latest release](https://github.com/Crying-Soul/ai-suflyor/releases/latest) and run it on Windows 10 2004+ or Windows 11 x64.
2. If SmartScreen warns about an unsigned build, choose **More info** then **Run anyway**. The SHA-256 checksum is on the release page; verify it with `Get-FileHash .\Suflyor-Setup-<version>.exe`.
3. The setup check downloads the speech recognition model and, on NVIDIA GPUs, the CUDA runtime (Vulkan is offered for AMD and Intel GPUs).
4. Connect a model in **Settings -> Answers**: an Anthropic API key, Claude Code with your subscription, or another OpenAI-compatible provider. Ollama can be connected from the **Free and other** tab.
5. Open **Calls**, create a folder for the company or subject, add context files, create a call, choose **Interview** or **Exam**, and press **Start call**.

Test audio capture and provider access before an important session. The first local request may be slower while models are loaded into memory or VRAM.

## Data flow at a glance

Audio, transcripts, answers, notes, briefs and summaries remain on the computer, by default under `Documents\Suflyor` (configurable with `dataDir`). API keys are stored encrypted with DPAPI on Windows or Keychain on macOS and are passed to the core through environment variables or `reload_llm`, never read from `config.json` by the core.

| Action | Data sent | Destination |
| --- | --- | --- |
| Speech recognition | Captured audio frames | Local whisper.cpp (GPU or CPU) |
| End-of-turn detection and VAD | Audio features / short audio windows | Local ONNX models |
| Quick hint and full answer | Question, assembled context, retrieved excerpts, optional screenshot | The configured LLM provider (`api`, Claude Code, or OpenAI-compatible endpoint) |
| Brief and call summary | Assembled materials or transcript and hints | The configured LLM provider |
| Local model (Ollama / LM Studio) | Prompt and context | The local endpoint you configure; nothing leaves the machine |
| Update check | Current app version | GitHub Releases |
| Logs and recordings | Local diagnostics; raw WAV only when debug recording is enabled | Local data folder |

Screenshots are saved to the call folder as lossless WebP. Use **Settings -> Privacy -> Check capture** to verify that Suflyor windows are hidden from capture on your machine. Capture exclusion is best-effort and does not protect against a phone camera pointed at the screen or external capture cards.

## AI providers

### Anthropic Claude

Use the Messages API with an API key, or Claude Code with your existing login. Set `llm.backend` to `api` or `claude-code` in `config.json`. The UI encrypts the API key and passes it to the core on start and reload.

### OpenAI-compatible providers

Set `llm.backend` to `openai`, choose `llm.provider` and optionally override `llm.baseUrl`. The provider key comes from `SUFLYOR_LLM_API_KEY` or the UI. DeepSeek thinking is disabled automatically and token limits are scaled for the provider.

### Local models

Install [Ollama](https://ollama.com), pull a model such as `qwen3:14b`, and connect Ollama in the setup check or in Settings. With a local model, no audio, transcript, context or answer leaves the computer. A discrete GPU is recommended for local LLM latency; speech recognition works on CPU as well.

## Platform notes

- **Windows:** WASAPI loopback captures system audio; microphone and system streams are captured at the device's native rate and channel count, then downmixed and resampled locally. Windows 10 2004+ is required for window capture exclusion. The installer is built with `npm run dist` under `ui/`.
- **macOS Apple Silicon:** macOS 14.2+ is required. CoreAudio captures system audio and microphone; whisper.cpp uses Metal. Hints render as click-through translucent overlays. `Cmd+Option+X` toggles move/click control, `Cmd+Option+H` hides or shows hints, `Cmd+Option+,` opens settings, and `Cmd+Option+Space` asks manually. First builds are unsigned and updates are installed manually; macOS may ask again for Keychain access after an update.
- **GPU acceleration:** NVIDIA GPUs use CUDA (`whisper/` prebuilt DLLs, CUDA 12.4); AMD and Intel GPUs use Vulkan (`ggml-vulkan.dll` from Settings or the `whisper-vulkan` workflow); without a GPU a smaller model runs on CPU. The CUDA backend is loaded explicitly so whisper never silently falls back to CPU.
- **Screenshots:** on Windows, `Ctrl+Alt+S` captures the active window and attaches it to the last question. Protected Suflyor windows drop out of the capture.
- **Linux:** not officially packaged; the core and UI can be built from source on a best-effort basis.

## Development

### Requirements

- Rust stable (edition 2024) and Cargo
- Node.js 24 and npm
- Windows 10 2004+ / 11 x64, or macOS 14.2+ on Apple Silicon
- Visual C++ build tools on Windows; Xcode Command Line Tools and CMake on macOS

### Setup

```powershell
powershell -ExecutionPolicy Bypass -File scripts\get-whisper.ps1 -Cuda  # whisper.cpp DLLs and model in .\whisper
copy config.example.json config.json                                   # llm.backend: api | claude-code | openai
cargo build --release --manifest-path core\Cargo.toml
cd ui; npm install; npm start
```

On macOS:

```bash
xcode-select --install
bash scripts/get-whisper-macos.sh
MACOSX_DEPLOYMENT_TARGET=14.2 cargo build --release --manifest-path core/Cargo.toml
cd ui && npm ci && npm start
```

Run the core standalone with `core\target\release\suflyor-core.exe --config config.json`. It exits on stdin EOF, so keep stdin open. Keys for standalone runs come from `ANTHROPIC_API_KEY` or `SUFLYOR_LLM_API_KEY`.

### Useful commands

| Command | Purpose |
| --- | --- |
| `cargo test --manifest-path core/Cargo.toml` | Run core tests and regenerate `ui/src/shared/generated/protocol.ts` |
| `cargo fmt --all --check` | Check Rust formatting |
| `cargo clippy --all-targets -- -D warnings` | Lint the Rust workspace |
| `npm run typecheck` (in `ui/`) | Type-check the UI |
| `npm run lint` (in `ui/`) | Biome lint |
| `npm test` (in `ui/`) | Run UI tests |
| `npm run coverage` (in `ui/`) | UI tests with the 80% line coverage gate |
| `npm run build` (in `ui/`) | Build the Electron main, preload and renderer bundles |
| `npm start` (in `ui/`) | Build and launch the app in development |
| `npm run dist` (in `ui/`) | Build the core (dist profile) and Windows NSIS installer |
| `npm run dist:mac` (in `ui/`) | Build the core and macOS DMG on Apple Silicon |
| `core\target\release\suflyor-core.exe list-mics` | List capture devices |
| `core\target\release\suflyor-core.exe print-context <call-dir>` | Print the assembled system prompt and context notes |
| `core\target\release\suflyor-core.exe brief <call-dir>` | Build and save a call brief |
| `core\target\release\suflyor-core.exe eval <dir>` | Run the offline answer evaluation set |
| `core\target\release\suflyor-core.exe metrics` | Show latency percentiles from `metrics.jsonl` |
| `core\target\release\suflyor-core.exe check-llm` | Check the configured provider's model list |

CI runs Rust formatting, Clippy, tests with a 65% line coverage floor, dependency checks, UI typecheck/lint/tests/coverage and the macOS packaging check on each push. See `.github/workflows/ci.yml`.

### Project structure

```text
core/
├── crates/
│   ├── audio/       # WASAPI / CoreAudio capture, downmix and resampling
│   ├── vad/         # Silero VAD and utterance segmentation
│   ├── stt/         # whisper.cpp FFI and decode options
│   ├── eot/         # end-of-turn model (smart-turn v3.2)
│   ├── textproc/    # STT cleanup, canonicalization, turn classifier
│   ├── rag/         # chunking, hybrid BM25 + n-gram retrieval, rerank
│   └── protocol/    # NDJSON protocol types and TypeScript export
└── suflyor-core/
    └── src/         # audio pipeline, STT worker, context, brief, answer pipeline, LLM clients, CLI
ui/
├── src/
│   ├── main/        # Electron main process, core process, calls storage, models, updates
│   ├── renderer/    # transcript, hints, calls and settings windows
│   └── shared/      # protocol types, generated protocol, themes, UI helpers
├── static/          # HTML, CSS, themes and fonts
└── scripts/         # build scripts and icon generation
scripts/             # whisper setup, Vulkan build, release, end-to-end checks
packaging/           # winget packaging templates
.github/             # CI workflows, issue templates, media assets
```

Useful core subcommands also include `print-config`, `extract`, `snap`, `check-affinity`, `eval-cases`, `check-llm` and `metrics`. See [CONTRIBUTING.md](CONTRIBUTING.md) for contribution guidelines and [SECURITY.md](SECURITY.md) for private vulnerability reporting.

## License

Suflyor is released under the [MIT License](LICENSE). Third-party components and model files remain subject to their own licenses.

Recording calls without consent may be illegal. Company or platform rules may prohibit assistance during interviews or exams. Check the laws of your country and the rules of your employer or institution.
