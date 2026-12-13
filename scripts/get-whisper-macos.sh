#!/usr/bin/env bash
# Builds a relocatable, Metal-enabled whisper.cpp bundle for macOS.
#
# Run from the repository root:
#   scripts/get-whisper-macos.sh
#   scripts/get-whisper-macos.sh --model small
#   scripts/get-whisper-macos.sh --with-model   # also download a recognition model
#
# The source tag is deliberately tied to core/crates/stt/native/include/VERSION:
# the runtime shim uses that exact C API. All dylibs become ordinary files in
# whisper/, so electron-builder packages them without preserving symlinks.
set -euo pipefail

if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != arm64 ]; then
    echo "This build supports Apple Silicon macOS only." >&2
    exit 1
fi

ROOT=$(cd "$(dirname "$0")/.." && pwd)
VERSION=$(tr -d '[:space:]' < "$ROOT/core/crates/stt/native/include/VERSION")
MODEL=large-v3-turbo
SKIP_MODEL=true
while [ "$#" -gt 0 ]; do
    case "$1" in
        --model) MODEL=${2:?missing model name}; SKIP_MODEL=false; shift 2 ;;
        --with-model) SKIP_MODEL=false; shift ;;
        *) echo "usage: $0 [--model NAME] [--with-model]" >&2; exit 2 ;;
    esac
done

OUT="$ROOT/whisper"
CACHE="$ROOT/.whisper-cache/$VERSION-$(uname -m)"
mkdir -p "$OUT"

if [ ! -f "$CACHE/build/bin/libwhisper.dylib" ]; then
    rm -rf "$CACHE"
    mkdir -p "$CACHE"
    git clone --depth 1 --branch "$VERSION" https://github.com/ggml-org/whisper.cpp.git "$CACHE/source"
    cmake -S "$CACHE/source" -B "$CACHE/build" \
        -DCMAKE_BUILD_TYPE=Release \
        -DBUILD_SHARED_LIBS=ON \
        -DWHISPER_BUILD_EXAMPLES=OFF \
        -DWHISPER_BUILD_TESTS=OFF \
        -DWHISPER_BUILD_SERVER=OFF \
        -DGGML_METAL=ON \
        -DGGML_METAL_EMBED_LIBRARY=ON \
        -DCMAKE_OSX_DEPLOYMENT_TARGET=14.2
    cmake --build "$CACHE/build" --config Release --parallel
fi

find -L "$CACHE/build" -type f -name '*.dylib' -exec cp -fL {} "$OUT"/ \;
test -f "$OUT/libwhisper.dylib"

# CMake records build-directory paths or @rpath references. Make every local
# dependency resolve beside the top-level dylib, regardless of where Electron
# launches the core from. `@rpath` remains the public install identity.
for lib in "$OUT"/*.dylib; do
    base=$(basename "$lib")
    install_name_tool -id "@rpath/$base" "$lib"
    while IFS= read -r rpath; do
        [ -z "$rpath" ] || install_name_tool -delete_rpath "$rpath" "$lib"
    done < <(otool -l "$lib" | awk '/cmd LC_RPATH/{getline; getline; print $2}')
    while IFS= read -r dep; do
        depbase=$(basename "$dep")
        case "$depbase" in
            libggml*.dylib|libwhisper*.dylib)
                install_name_tool -change "$dep" "@loader_path/$depbase" "$lib"
                ;;
        esac
    done < <(otool -L "$lib" | tail -n +2 | awk '{print $1}')
    codesign --force --sign - "$lib"
done

if [ "$SKIP_MODEL" = false ]; then
    MODEL_FILE="$OUT/ggml-$MODEL.bin"
    MODEL_URL="https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-$MODEL.bin"
    if [ ! -s "$MODEL_FILE" ]; then
        curl -fL --retry 5 --continue-at - -o "$MODEL_FILE.part" "$MODEL_URL"
        mv "$MODEL_FILE.part" "$MODEL_FILE"
    fi
fi

echo "Built whisper.cpp $VERSION for $(uname -m):"
find "$OUT" -maxdepth 1 -type f \( -name '*.dylib' -o -name "ggml-$MODEL.bin" \) -exec basename {} \; | sort
