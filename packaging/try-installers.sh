#!/usr/bin/env bash
# Installs what installers.sh made, opens the window from where it lands, takes a picture of the
# screen for dist/, and removes it again.
# Only for a throwaway machine such as the one in CI: it changes the installed programs.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
seconds_open=15

# try_window <picture> <command...>: the window has to stay open. `take_picture` differs for each system.
try_window() {
    local picture=$1 window log
    shift
    SWALE_DATA_DIR=$(mktemp -d)
    export SWALE_DATA_DIR
    log=$(mktemp)
    "$@" > "$log" 2>&1 &
    window=$!
    sleep "$seconds_open"
    cat "$log"
    if ! kill -0 "$window"; then
        echo "error: the program ended by itself" >&2
        exit 1
    fi
    take_picture "$picture"
    kill "$window"
    wait "$window" || true
}

case "$(uname)" in
    Darwin)
        take_picture() { screencapture -x "$1"; }
        volume=$(mktemp -d)
        hdiutil attach -quiet -nobrowse -readonly -mountpoint "$volume" "dist/swale-$version-universal-apple-darwin.dmg"
        test "$(readlink "$volume/Applications")" = /Applications
        program="$volume/Swale.app/Contents/MacOS/swale"
        codesign --verify --strict "$volume/Swale.app"
        # The runner is an Apple silicon Mac, and Rosetta runs the half for Intel there.
        for processor in arm64 x86_64; do
            arch "-$processor" "$program" --version | grep -F "$version"
            try_window "dist/window-macos-$processor.png" arch "-$processor" "$program"
        done
        hdiutil detach -quiet "$volume"
        ;;
    Linux)
        sudo apt-get update -qq
        sudo apt-get install -y -qq xvfb imagemagick xdotool sway grim "./dist/swale_${version}_amd64.deb" > /dev/null
        /usr/bin/swale --version | grep -F "$version"
        # An empty window has one colour.
        check_picture() {
            local colours
            colours=$(identify -format %k "$1")
            echo "$1 has $colours colours"
            test "$colours" -gt 100
        }

        # Not of the whole screen: X11 leaves out windows with another colour depth, which this one has.
        take_picture() {
            import -window "$(xdotool search --onlyvisible --class swale | head -1)" "$1"
        }
        Xvfb :99 -screen 0 1280x800x24 &
        screen=$!
        sleep 2
        # OpenGL, because the Vulkan of Mesa 23.2 draws nothing in Xvfb, not even its own vkcube.
        DISPLAY=:99 VK_ICD_FILENAMES=/nowhere try_window dist/window-linux-x11.png /usr/bin/swale
        kill "$screen"
        check_picture dist/window-linux-x11.png

        XDG_RUNTIME_DIR=$(mktemp -d)
        export XDG_RUNTIME_DIR
        printf 'xwayland disable\noutput HEADLESS-1 resolution 1280x800\n' > "$XDG_RUNTIME_DIR/sway.conf"
        WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=1 WLR_RENDERER=pixman \
            sway -c "$XDG_RUNTIME_DIR/sway.conf" 2> /dev/null &
        screen=$!
        sleep 4
        export WAYLAND_DISPLAY=wayland-1
        take_picture() { grim "$1"; }
        try_window dist/window-linux-wayland.png /usr/bin/swale
        kill "$screen"
        check_picture dist/window-linux-wayland.png
        sudo apt-get remove -y -qq swale > /dev/null
        test ! -e /usr/bin/swale
        ;;
    *)
        take_picture() { powershell -NoProfile -File packaging/windows/take-picture.ps1 "$1"; }
        installed="$(cygpath "$LOCALAPPDATA")/Programs/Swale"
        # Twice, because the second time is an update.
        for _ in 1 2; do
            MSYS2_ARG_CONV_EXCL='*' "dist/swale-$version-x86_64-pc-windows-msvc-setup.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
        done
        "$installed/swale.exe" --version | grep -F "$version"
        test -e "$(cygpath "$APPDATA")/Microsoft/Windows/Start Menu/Programs/Swale.lnk"
        try_window dist/window-windows.png "$installed/swale.exe"
        MSYS2_ARG_CONV_EXCL='*' "$installed/unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
        # The uninstaller goes on in a copy of itself after it returns.
        for _ in $(seq 30); do
            [ -e "$installed/swale.exe" ] || break
            sleep 1
        done
        test ! -e "$installed/swale.exe"
        ;;
esac
echo "installed, opened and removed Swale $version"
