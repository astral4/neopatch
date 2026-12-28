#!/bin/sh

set -eu

repo=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
wine=${WINE:-wine}
graphics=${NEOPATCH_WINE_GRAPHICS:-null}

export WINEPREFIX="$repo/target/wine-unit-$graphics"
export WINEDEBUG=-all
export WINEDLLOVERRIDES="mscoree=;mshtml=;winemenubuilder.exe=d"

if [ "$graphics" = null ]; then
    export EGL_LOG_LEVEL=fatal
    export MESA_LOADER_DRIVER_OVERRIDE=llvmpipe
    export __EGL_VENDOR_LIBRARY_FILENAMES="${__EGL_VENDOR_LIBRARY_FILENAMES:-$repo/tools/mesa-egl.json}"
    export WAYLAND_DISPLAY=/nonexistent
    unset DISPLAY WAYLAND_SOCKET
fi

if ! grep -qs "^\"Graphics\"=\"$graphics\"" "$WINEPREFIX/user.reg"; then
    mkdir -p "$WINEPREFIX"
    "$wine" reg add 'HKCU\Software\Wine\Drivers' /v Graphics /d "$graphics" /f >/dev/null
    "${WINESERVER:-wineserver}" -w
fi

exec "$wine" "$@"
