#!/usr/bin/env bash
# Install nih-notifyd from its GitHub release.
#
#   curl -fsSL https://raw.githubusercontent.com/KaliemSB/nih-notifyd/main/install.sh | bash
#
# Environment:
#   NIH_NOTIFYD_VERSION      release tag to install, such as v0.1.0 (default: the latest)
#   NIH_NOTIFYD_INSTALL_DIR  where the binaries go (default: ~/.local/bin)
#
# Pass --uninstall to remove the binaries again. The configuration is left alone.

set -euo pipefail

repo="KaliemSB/nih-notifyd"
asset="nih-notifyd-x86_64-linux.tar.gz"
install_dir="${NIH_NOTIFYD_INSTALL_DIR:-$HOME/.local/bin}"
config_dir="${XDG_CONFIG_HOME:-$HOME/.config}/nih/notifyd"

if [ -t 1 ]; then
    bold=$'\033[1m' dim=$'\033[2m' red=$'\033[31m' green=$'\033[32m' yellow=$'\033[33m' reset=$'\033[0m'
else
    bold="" dim="" red="" green="" yellow="" reset=""
fi
info() { printf '%s\n' "$*"; }
warn() { printf '%swarning:%s %s\n' "$yellow" "$reset" "$*" >&2; }
fail() { printf '%serror:%s %s\n' "$red" "$reset" "$*" >&2; exit 1; }

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$install_dir/nih-notifyd" "$install_dir/nih-notifyctl"
    info "Removed nih-notifyd and nih-notifyctl from $install_dir."
    info "${dim}Your configuration in $config_dir was left in place.${reset}"
    exit 0
fi

# Prebuilt binaries exist for one platform only.
[ "$(uname -s)" = "Linux" ] || fail "nih-notifyd runs on Linux only (X11)."
[ "$(uname -m)" = "x86_64" ] || fail "There is no prebuilt binary for $(uname -m). Build from source: https://github.com/$repo#build"

for tool in curl tar sha256sum; do
    command -v "$tool" >/dev/null || fail "$tool is required."
done

if [ -n "${NIH_NOTIFYD_VERSION:-}" ]; then
    base="https://github.com/$repo/releases/download/$NIH_NOTIFYD_VERSION"
else
    base="https://github.com/$repo/releases/latest/download"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

info "Downloading ${bold}nih-notifyd${reset} ${NIH_NOTIFYD_VERSION:-(latest)}..."
curl -fsSL "$base/$asset" -o "$tmp/$asset" || fail "Could not download $base/$asset"
curl -fsSL "$base/$asset.sha256" -o "$tmp/$asset.sha256" || fail "Could not download the checksum."
(cd "$tmp" && sha256sum --check --status "$asset.sha256") || fail "Checksum mismatch: the download is corrupt."

tar -xzf "$tmp/$asset" -C "$tmp"

# Before anything is replaced: a version that works stays when the new one could not start.
missing="$({ LC_ALL=C ldd "$tmp/nih-notifyd/nih-notifyd" 2>&1 || true; } | sed -n "s/.*version \`\(GLIBC_[0-9.]*\)' not found.*/\1/p; s/^[[:space:]]*\([^[:space:]]*\) => not found.*/\1/p" | LC_ALL=C sort -u | paste -sd ' ')"
case "$missing" in
    "") ;;
    *GLIBC_*) fail "The prebuilt binary needs a newer C library than this system has (${missing%% lib*}). Build from source instead: https://github.com/$repo#build" ;;
    *) fail "These libraries are missing: $missing
  Arch:           pacman -S libxcb xcb-util-cursor dbus freetype2 harfbuzz fribidi fontconfig
  Debian, Ubuntu: apt install libxcb-shape0 libxcb-randr0 libxcb-screensaver0 libxcb-cursor0 libdbus-1-3 libfreetype6 libharfbuzz0b libfribidi0 libfontconfig1
  Fedora:         dnf install libxcb xcb-util-cursor dbus-libs freetype harfbuzz fribidi fontconfig
Install them and run this again." ;;
esac

mkdir -p "$install_dir"
install -m 755 "$tmp/nih-notifyd/nih-notifyd" "$tmp/nih-notifyd/nih-notifyctl" "$install_dir/"

# A reference copy of every option; the real config file is never touched.
mkdir -p "$config_dir"
install -m 644 "$tmp/nih-notifyd/config.example.toml" "$config_dir/config.example.toml"

info "${green}Installed${reset} nih-notifyd and nih-notifyctl to $install_dir"
info "${dim}Every option is documented in $config_dir/config.example.toml${reset}"

case ":$PATH:" in
    *":$install_dir:"*) ;;
    *) warn "$install_dir is not in your PATH. Add it, for example in ~/.bashrc:
    export PATH=\"$install_dir:\$PATH\"" ;;
esac

# What the binary cannot check before it starts.
if ! pgrep -x picom >/dev/null && ! pgrep -x compton >/dev/null && ! pgrep -x xcompmgr >/dev/null; then
    warn "No compositor seems to be running. Toasts need one, such as picom."
fi
if command -v busctl >/dev/null; then
    owner="$(busctl --user status org.freedesktop.Notifications 2>/dev/null | awk -F= '/^Comm=/{print $2}')"
    if [ -n "$owner" ] && [ "$owner" != "nih-notifyd" ]; then
        warn "$owner is already the notification daemon. Stop it before starting nih-notifyd."
    fi
fi

cat <<EOF

${bold}Next steps${reset}
  Start it now:        nih-notifyd &
  Try it:              notify-send "Hello" "from nih-notifyd"
  Start it with i3, before other apps, in ~/.config/i3/config:
                       exec --no-startup-id $install_dir/nih-notifyd
EOF
