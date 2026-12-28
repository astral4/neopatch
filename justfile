triple := "i686-pc-windows-gnu"

unexport RUSTFLAGS
unexport CARGO_ENCODED_RUSTFLAGS

test: test-policy test-platform

test-policy:
    cargo test -p neopatch_policy

# The tests run headless by default. On macOS, Direct3D 9 devices cannot be created headless because Wine is missing EGL support.
# `NEOPATCH_WINE_GRAPHICS=mac just test-platform` uses the macOS display driver instead, which shows windows on the screen.
test-platform:
    cargo xtest

clippy:
    cargo clippy -p neopatch_policy --all-targets -- -D warnings
    cargo xclippy -- -D warnings

fmt:
    cargo fmt --all

doc:
    cargo doc --no-deps --workspace --document-private-items --target {{triple}}

build: && (_check-imports "target" / triple / "release/dinput8.dll")
    cargo xbuild --release

_check-imports dll:
    #!/usr/bin/env bash
    set -euo pipefail
    imports="$(i686-w64-mingw32-objdump -p "{{dll}}")"
    if grep -wiE 'memcpy|memmove|memset|memcmp|strlen|oleaut32\.dll' <<< "${imports}"; then
        echo "error: {{dll}} must not import the above" >&2
        exit 1
    fi

build-ship:
    #!/usr/bin/env bash
    set -euo pipefail
    build="$(git describe --always --dirty --abbrev=12)"
    NEOPATCH_BUILD="${build}" cargo xbuild --profile ship --locked
    built="target/{{triple}}/ship/dinput8.dll"
    just _check-imports "${built}"
    stage="target/{{triple}}/ship/stage"
    rm -rf "${stage}"
    mkdir -p "${stage}"
    symbol_form() { printf '%s' "$1" | tr -c 'A-Za-z0-9' '_'; }
    i686-w64-mingw32-nm "${built}" | awk '{print $NF}' | { grep -F "$(symbol_form "$(pwd -P)")" || true; } \
        > "${stage}/build-path-symbols"
    i686-w64-mingw32-objcopy --only-keep-debug --strip-symbols="${stage}/build-path-symbols" "${built}" \
        "${stage}/dinput8.debug"
    i686-w64-mingw32-objcopy --strip-all "${built}" "${stage}/dinput8.dll"
    for dir in "${HOME}" "$(pwd -P)" "${PWD}" "${CARGO_HOME:-}" "${RUSTUP_HOME:-}"; do
        [ "${#dir}" -gt 1 ] || continue
        forms=(-e "${dir}")
        # The symbol form of a top-level directory (e.g. `_root`) also occurs in ordinary symbol names.
        if [[ "${dir#/}" == */* ]]; then forms+=(-e "$(symbol_form "${dir}")"); fi
        if grep -qaF "${forms[@]}" "${stage}/dinput8.dll" "${stage}/dinput8.debug"; then
            echo "error: the ship build mentions ${dir}" >&2
            exit 1
        fi
    done
    mkdir -p target/dist
    mv "${stage}/dinput8.debug" "${stage}/dinput8.dll" target/dist/
    echo "${build}" > target/dist/build.txt
    echo "target/dist: dinput8.dll and dinput8.debug (${build})"

symbolize offset debug="target/dist/dinput8.debug":
    #!/usr/bin/env bash
    set -euo pipefail
    base="$(i686-w64-mingw32-objdump -p "{{debug}}" | awk '/^ImageBase/ {print $2}')"
    addr="$(printf '0x%x' $((0x${base} + {{offset}})))"
    gdb -batch -nx -ex "info symbol ${addr}" -ex "info line *${addr}" "{{debug}}"

release: _require-clean-tree build-ship
    #!/usr/bin/env bash
    set -euo pipefail
    out="target/release-packages"
    build="$(cat target/dist/build.txt)"
    rm -rf "${out}/neopatch" "${out}/neopatch.zip" "${out}"/dinput8*.debug
    mkdir -p "${out}/neopatch"
    cp target/dist/dinput8.dll "${out}/neopatch/dinput8.dll"
    cp target/dist/dinput8.debug "${out}/dinput8-${build}.debug"
    cp neopatch.ini.example "${out}/neopatch/neopatch.ini"
    (cd "${out}" && zip -qr "neopatch.zip" "neopatch/")
    echo "${out}: neopatch.zip and dinput8-${build}.debug"

_require-clean-tree:
    #!/usr/bin/env bash
    set -euo pipefail
    status="$(git status --porcelain)"
    if [ -n "${status}" ]; then
        echo "release needs a clean tree; commit or stash first:" >&2
        echo "${status}" >&2
        exit 1
    fi

gen-forwarders:
    python3 tools/gen_com_forwarders.py

gen-shaders:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p target/gen_shaders
    i686-w64-mingw32-gcc -O2 -Wall -Wextra -o target/gen_shaders/gen_shaders.exe tools/gen_shaders.c -static-libgcc -ld3dcompiler_47
    tools/wine-runner.sh target/gen_shaders/gen_shaders.exe target/gen_shaders/shaders.rs < /dev/null
    mv target/gen_shaders/shaders.rs platform/src/d3d9/shaders.rs
    cargo xtest -- ps_2_0

check-forwarders:
    python3 tools/gen_com_forwarders.py --check
