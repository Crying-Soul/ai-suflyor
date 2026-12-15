# Suflyor

Suflyor listens to a call and suggests what to answer. It runs on Windows and Apple Silicon Macs. Speech is transcribed by whisper.cpp on your own PC. When the interviewer asks a question, the model sends a one-line thesis first and the full answer right after. Windows excludes Suflyor's windows from screen capture, so they do not show up in a screen share or a recording.

The code is MIT. You pick the model: Claude, GPT, DeepSeek, or a local one in Ollama.

<img src=".github/media/demo.gif" alt="The interviewer asks a question, the transcript fills in word by word, a short and a full answer appear on the right" width="968">

[Download the installer](https://github.com/Crying-Soul/ai-suflyor/releases/latest) for Windows 10 2004+ and 11, x64. The Apple Silicon macOS 14.2+ build is described below. [Русский](README.md)

[![CI](https://github.com/Crying-Soul/ai-suflyor/actions/workflows/ci.yml/badge.svg)](https://github.com/Crying-Soul/ai-suflyor/actions/workflows/ci.yml)

The interface is in Russian for now; an English UI is planned. Interviews in English already work, see below.

## How a call goes

Before the call, you fill in «Обо мне» (about me) and a folder for the company in the Calls window: your resume, the job description, notes. Files can be PDF (up to ~300 pages) or DOCX. The model reads all of it before every answer, along with summaries of earlier calls with the same company.

During the call, the transcript shows both sides, one block per speaker, with the interviewer's questions highlighted. Recognition runs on a GPU (NVIDIA via CUDA, AMD or Intel via Vulkan), or on the CPU without one. A hint appears on the right on its own or on Ctrl+Alt+Space. If the interviewer shows code, Ctrl+Alt+S sends a snapshot of the active window to the model with the last question.

<img src=".github/media/screen.gif" alt="The interviewer shows code on screen, a hotkey sends a snapshot to the model, an explanation of the bug appears on the right" width="1096">

In an English interview, the interviewer's speech is translated into Russian right in the transcript, technical terms stay in English. The model writes the line you say aloud in English and the notes around it in Russian.

<img src=".github/media/english.gif" alt="An English question in the transcript with a translation below and a hint on the right" width="956">

The «Что сказать» (what to say) and «Вопросы» (what to ask) buttons suggest how to keep the conversation going and what to ask yourself. In the «У камеры» (at the camera) mode the hint sits in a slim strip along the top edge of the screen, next to the webcam: your gaze does not drift sideways.

<img src=".github/media/hints-mini.png" alt="The at-the-camera mode: the hint as a strip along the top edge of the screen">

After the call, Suflyor writes a summary: topics, questions with your answers, agreements. The transcript and summary stay in the call's folder, and the next call with that company builds on them.

<img src=".github/media/calls-live.png" alt="The Calls window: notes and the glossary of the current call">

## How it differs from Cluely, Final Round AI and LockedIn AI

Those are closed source, transcribe in the vendor's cloud, choose the model for you, and charge a monthly subscription. Suflyor is open source and keeps speech on your PC. You choose the model and pay the provider per token with your own key, or use a Claude subscription via Claude Code, or a local model for free. Based on the vendors' public descriptions as of November 2026.

## Requirements and cost

- Windows 10 2004+ or Windows 11, x64.
- macOS 14.2+ on Apple Silicon, arm64. System audio and microphone capture use CoreAudio taps, and speech recognition uses Metal.
- A GPU is optional. With NVIDIA (CUDA), text appears in 0.2–0.4 s; with AMD or Intel (Vulkan), about 0.5 s on the same card (measured on an RTX 2060 SUPER, large-v3-turbo). Without one, a smaller model runs on the CPU.
- Disk: installer ~125 MB, speech model 0.5–1.6 GB. GPU acceleration (CUDA or Vulkan) is downloaded separately.
- A language model: a provider API key, a Claude subscription via Claude Code, or a local model in Ollama / LM Studio.

The app is free. Answers are billed by the model provider, usually tens of cents per interview hour. A token and cost counter sits at the bottom of the transcript window. A Claude Code subscription or a local model costs nothing extra.

## Install

### Windows

1. Download `Suflyor-Setup-<version>.exe` from the [latest release](https://github.com/Crying-Soul/ai-suflyor/releases/latest) and run it.
2. If Windows shows "Windows protected your PC", click More info → Run anyway. The installer is unsigned and not downloaded often yet, so SmartScreen does not know it. The SHA-256 is on the release page: check it with `Get-FileHash .\Suflyor-Setup-<version>.exe`.
3. The readiness check («Проверка готовности») downloads the speech model and, on NVIDIA GPUs, CUDA acceleration, or Vulkan on AMD.
4. Connect a model: an Anthropic API key, Claude Code with a subscription, or another provider (Settings → Answers → «Другой провайдер»).

Suflyor checks for updates by itself. Check manually in «Справка» (Help) or in the tray menu.

### macOS, Apple Silicon

The initial macOS version supports Apple Silicon and macOS 14.2+. Building it requires Xcode Command Line Tools, CMake, Rust stable, and Node.js 24.

```bash
xcode-select --install
bash scripts/get-whisper-macos.sh
MACOSX_DEPLOYMENT_TARGET=14.2 cargo build --release --manifest-path core/Cargo.toml
cd ui && npm ci && npm start
```

On Mac, hints appear as translucent text above the workspace, including AeroSpace. Clicks pass through by default. `⌘⌥X` enables moving and interacting with the hints; press it again to restore click-through. `⌘⌥H` hides or shows the hints. Open the transcript separately from the menu-bar icon.

Press `⌘⌥,` (Command + Option + comma) or reopen a running Suflyor in Finder to open Settings. You can also press `⌘⌥X` to reveal the «Настройки» button on the hints panel.

Automatic answers respond to questions from the other participant over system audio. Press `⌘⌥Space` to ask manually. To check the recognized text, open «Транскрипт» from the menu bar.

At first launch, grant the requested microphone and system-audio permissions, then download a model in the readiness check. The first `.app` and `.dmg` builds have no developer certificate, and macOS updates are installed manually for now. After an update macOS may ask again for permission to access the saved key in Keychain.

### Free, no API key

Install [Ollama](https://ollama.com) and run `ollama pull qwen3:14b`. The model is ~9 GB and wants a GPU with 12 GB or more; on a weaker PC use `qwen3:4b`. In the readiness check, open the «Бесплатно и другие» (free and others) tab and click «Подключить Ollama». With a local model nothing leaves your computer.

You can use a local model for the first call. Connect Claude or GPT separately in the answer settings.

## Questions

**Can Zoom, Teams, Google Meet or OBS see the windows?** On Windows, no. Windows itself excludes them from screen capture (Windows 10 2004 and later), so apps that capture the screen do not see them. Check it on your PC: Settings → Privacy → «Проверить захват». A phone camera pointed at the screen or a capture card still sees them.

**What about capture on macOS?** In prototype testing on macOS 26.2, the Electron 45.6 overlay did not appear in capture by Telemost 3.7. This observation covers that client and version pair. It does not guarantee capture exclusion in other clients or versions. Test capture for each client through Settings → Privacy → «Проверить захват».

**Claude is unavailable in my country. What do I pick?** YandexGPT, DeepSeek, Qwen, OpenRouter, or a local model: Settings → Answers → «Подключение» → «Другой провайдер», then the provider, the key and the model.

**Does it work without an NVIDIA GPU?** Yes. NVIDIA is accelerated through CUDA, AMD and Intel through Vulkan: download the pack in Settings → Recognition («Видеокарта (NVIDIA)» or «Видеокарта (AMD/Intel)»); on AMD, the readiness check offers it. With no GPU at all, recognition runs on the CPU with a model that keeps up with speech. The «Использовать GPU» switch in the same settings turns both accelerations off. A local language model without a GPU answers slowly, so use a cloud provider in that case.

**Where does my data go?** Audio, transcripts, notes and summaries stay on your PC (`Documents\Suflyor` by default). Only the question with the call context and, on a hotkey, a window snapshot go to the model. With Ollama or LM Studio nothing leaves your computer. API keys are encrypted using OS storage: DPAPI on Windows and Keychain on macOS.

**Which model should I pick?** Try Claude Sonnet, Opus or GPT for full answers. For quick hints, try Claude Haiku, GPT-6 Luna, Gemini Flash or deepseek-chat. Turn off «Сначала быстрая подсказка» to send a single request for each question.

No answer found? Ask in [Discussions](https://github.com/Crying-Soul/ai-suflyor/discussions) or [report a bug](https://github.com/Crying-Soul/ai-suflyor/issues/new/choose). Attach the log: Settings → Debug → «Открыть папку логов».

## Architecture and build

The Rust core (`core/`) does WASAPI capture on Windows and CoreAudio capture on macOS, Silero VAD, whisper.cpp over FFI, and the model clients (Anthropic Messages API, Claude Code, OpenAI-compatible Chat Completions). On macOS, whisper.cpp uses Metal; on Windows, CUDA and Vulkan (the `stt.cudaDir` and `stt.vulkanDir` backends load on demand, `stt.useGpu` is the switch). The Electron UI (`ui/`) has the windows, hotkeys and settings. They talk NDJSON over the core's stdio.

You need Windows or macOS 14.2+ on Apple Silicon, Rust stable, and Node.js 24. A GPU is optional on Windows.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\get-whisper.ps1 -Cuda   # whisper.cpp DLLs and a model in .\whisper
copy config.example.json config.json                                     # llm.backend: "api", "claude-code" or "openai"; key: ANTHROPIC_API_KEY or SUFLYOR_LLM_API_KEY
cargo build --release --manifest-path core\Cargo.toml
cd ui; npm install; npm start
```

Tests: `cargo test --manifest-path core\Cargo.toml`, and in `ui/`: `npm run typecheck` and `npm test`. CI runs them on every push (`.github/workflows/ci.yml`) for Windows and Apple Silicon macOS. Build the Windows installer with `npm run dist` in `ui/`, and the macOS package with `npm run dist:mac`. The Vulkan backend for whisper (`ggml-vulkan.dll`) is built by the `whisper-vulkan` workflow, or `scripts\build-vulkan.ps1` locally with the Vulkan SDK installed. How to help: [CONTRIBUTING.md](CONTRIBUTING.md).

## License and rules

[MIT](LICENSE).

Recording a call without the other side's consent may be illegal, and company or platform rules may forbid help during an interview. Check the law in your country and your employer's rules.
