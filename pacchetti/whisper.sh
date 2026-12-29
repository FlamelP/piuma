#!/bin/bash
# Compila whisper-cli, il programma che trascrive i vocali: va accanto a Piuma, così non c'è niente da installare.
# Uso: pacchetti/whisper.sh [aarch64-apple-darwin|x86_64-apple-darwin]. Il risultato è in target/whisper/[bersaglio].
set -e
cd "$(dirname "$0")/.."
VERSIONE=v1.9.6
COMMIT=96ec4d9823e9d0211944172da35f9f29134af990
FUORI=target/whisper/${1:-qui}
# Si ricompila solo se cambia la versione di Whisper o questo file.
FATTO="$COMMIT $(git hash-object pacchetti/whisper.sh)"
if [ "$(cat "$FUORI/versione" 2>/dev/null)" = "$FATTO" ]; then exit 0; fi

LAVORO=target/whisper-cpp
if [ "$(git -C "$LAVORO" rev-parse HEAD 2>/dev/null)" != "$COMMIT" ]; then
  rm -rf "$LAVORO"
  git -c advice.detachedHead=false clone -q --depth 1 -b $VERSIONE https://github.com/ggml-org/whisper.cpp "$LAVORO"
  # L'etichetta potrebbe essere spostata: conta il contenuto.
  test "$(git -C "$LAVORO" rev-parse HEAD)" = "$COMMIT"
fi

# Un file solo, che va anche su computer diversi da quello che lo compila.
OPZIONI=(-DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF
  -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_SERVER=OFF)
case "$(uname -s)" in
  Darwin)
    OPZIONI+=(-DCMAKE_OSX_DEPLOYMENT_TARGET=11.0 -DGGML_METAL_EMBED_LIBRARY=ON)
    case "$1" in
      aarch64-*) OPZIONI+=(-DCMAKE_OSX_ARCHITECTURES=arm64 -DCMAKE_SYSTEM_NAME=Darwin -DCMAKE_SYSTEM_PROCESSOR=arm64) ;;
      x86_64-*) OPZIONI+=(-DCMAKE_OSX_ARCHITECTURES=x86_64 -DCMAKE_SYSTEM_NAME=Darwin -DCMAKE_SYSTEM_PROCESSOR=x86_64
        # Compilando per un altro computer le lascerebbe spente, e sarebbe molto più lento.
        -DGGML_SSE42=ON -DGGML_AVX=ON -DGGML_AVX2=ON -DGGML_FMA=ON -DGGML_F16C=ON -DGGML_BMI2=ON) ;;
    esac ;;
  Linux) OPZIONI+=("-DCMAKE_EXE_LINKER_FLAGS=-static-libgcc -static-libstdc++") ;;
  *) OPZIONI+=(-DCMAKE_POLICY_DEFAULT_CMP0091=NEW -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded) ;;
esac
CASA=$LAVORO/build-${1:-qui}
cmake -S "$LAVORO" -B "$CASA" "${OPZIONI[@]}" > "$LAVORO/cmake.log" || { tail -40 "$LAVORO/cmake.log"; exit 1; }
cmake --build "$CASA" --config Release --target whisper-cli --parallel 4 > "$LAVORO/build.log" 2>&1 || { tail -60 "$LAVORO/build.log"; exit 1; }

mkdir -p "$FUORI"
cp "$(find "$CASA/bin" -name whisper-cli -o -name whisper-cli.exe | head -1)" "$FUORI/"
cp "$LAVORO/LICENSE" "$FUORI/LICENSE.whisper.cpp"
echo "$FATTO" > "$FUORI/versione"
# Su GitHub finirebbe nella cache, senza servire più.
if [ -n "$CI" ]; then rm -rf "$LAVORO"; fi
