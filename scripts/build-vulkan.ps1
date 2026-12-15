# Builds ggml-vulkan.dll from the same whisper.cpp tag as the bundled whisper.dll
# (core/crates/stt/native/include/VERSION) so the ggml backend ABI matches, and packs it
# into release\whisper-vulkan-<tag>-x64.zip for the Vulkan pack (ui/src/main/vulkan.ts).
# Needs: cmake, MSVC, and the Vulkan SDK (glslc on PATH, VULKAN_SDK set).
# CI: .github/workflows/vulkan.yml installs the SDK and calls this script.
# Local, after installing the SDK and CMake:
#   powershell -ExecutionPolicy Bypass -File scripts\build-vulkan.ps1
param(
  [string]$WhisperTag = "",
  [string]$OutputDir = ""
)
$ErrorActionPreference = "Stop"

$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$tag = if ($WhisperTag) { $WhisperTag } else { (Get-Content (Join-Path $root "core\crates\stt\native\include\VERSION") -Raw).Trim() }
$outDir = if ($OutputDir) { $OutputDir } else { Join-Path $root "release" }
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

if (-not (Get-Command cmake -ErrorAction SilentlyContinue)) { throw "cmake not found: install CMake and rerun" }
if (-not (Get-Command glslc.exe -ErrorAction SilentlyContinue)) { throw "glslc not found: install the Vulkan SDK, it adds glslc to PATH" }

# The release DLLs (whisper.dll, ggml.dll) come from whisper.cpp build-tag releases (bNNNN);
# a ggml-vulkan.dll of another tag does not load into them.
$src = Join-Path $env:TEMP "whisper.cpp-$tag"
if (Test-Path $src) { Remove-Item -Recurse -Force $src }
git clone --depth 1 --branch $tag https://github.com/ggml-org/whisper.cpp $src
if ($LASTEXITCODE -ne 0) { throw "clone of whisper.cpp@$tag failed" }

$build = Join-Path $src "build-vulkan"
# GGML_BACKEND_DL matches the release build, whose whisper.dll discovers ggml-*.dll
# at runtime; GGML_NATIVE=OFF keeps the backend free of a specific CPU's instruction set.
# SPIRV_PREFIX: where the SPIRV-Headers CMake config was installed (the CI sets it;
# the Windows Vulkan SDK does not carry the package itself).
$extra = @()
if ($env:SPIRV_PREFIX) { $extra += "-DCMAKE_PREFIX_PATH=$env:SPIRV_PREFIX" }
cmake -S $src -B $build -A x64 -DGGML_VULKAN=ON -DGGML_BACKEND_DL=ON -DGGML_NATIVE=OFF `
  -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_EXAMPLES=OFF -DWHISPER_BUILD_SERVER=OFF -DBUILD_SHARED_LIBS=ON @extra
if ($LASTEXITCODE -ne 0) { throw "cmake configure failed" }
cmake --build $build --config Release --target ggml-vulkan
if ($LASTEXITCODE -ne 0) { throw "cmake build failed" }
$dll = Get-ChildItem $build -Recurse -Filter "ggml-vulkan.dll" | Select-Object -First 1
if (-not $dll) { throw "ggml-vulkan.dll not produced" }
# Flat layout: the pack unpacks straight into its directory (ui/src/main/vulkan.ts).
$zip = Join-Path $outDir "whisper-vulkan-$tag-x64.zip"
Compress-Archive $dll.FullName $zip -Force
Write-Host "Pack: $zip"
Write-Host (Get-FileHash $zip -Algorithm SHA256).Hash
