#!/bin/bash
# Checks what scripts/build-deb.sh built: contents, checksums, and whether it runs after unpacking and after
# install.sh. All of it happens in a temporary folder with a home of its own, nothing is installed on this computer.
set -euo pipefail
cd "$(dirname "$0")/.."

fail() { echo "check-deb: $*" >&2; exit 1; }
version=$(node -p 'require("./package.json").version')
deb=$PWD/dist/stoop_${version}_amd64.deb
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
say() { echo "ok  $*"; }

(cd dist && sha256sum --check --strict --quiet SHA256SUMS)
say "checksums"
[ "$(dpkg-deb --field "$deb" Version)" = "$version" ] || fail "wrong version in the package"
# Everything belongs to root, nothing is writable for others and nothing runs while it is installed.
dpkg-deb --contents "$deb" > "$work/contents"
if awk '$2 != "root/root" || substr($1, 9, 1) == "w" || $1 ~ /s/' "$work/contents" | grep .; then fail "wrong owner or permissions"; fi
[ "$(dpkg-deb --ctrl-tarfile "$deb" | tar -t | sort | xargs)" = "./ ./control ./md5sums" ] || fail "unexpected control files"
say "contents"

# A home and a session folder of its own. Without a desktop session, nothing can reach the real one.
export HOME=$work/home XDG_RUNTIME_DIR=$work/run
unset XDG_CONFIG_HOME XDG_STATE_HOME XDG_DATA_HOME XDG_CACHE_HOME WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS
unset DEEPSEEK_API_KEY GEMINI_API_KEY GROQ_API_KEY "${!STOOP_@}"
mkdir -m 700 "$HOME" "$XDG_RUNTIME_DIR"

# No "grep -q" here: it stops reading early, and the program before it fails with a broken pipe.
smoke() {
    local bin=$1
    for program in stoop stoopd stoop-ui; do
        [ "$("$bin/$program" --version)" = "$program $version" ] || fail "$program --version"
        "$bin/$program" --help | grep "^Usage: $program" > /dev/null || fail "$program --help"
        if "$bin/$program" --nope 2> /dev/null; then fail "$program accepts an unknown option"; fi
    done
    "$bin/stoop" --demo | grep "Blocked by the hard guard" > /dev/null || fail "stoop --demo"
    # Not ready without a desktop, but it finds the stoopd that came with it.
    { "$bin/stoop" doctor --json || true; } | grep "$(readlink -f "$bin/stoopd")\|$bin/stoopd" > /dev/null || fail "stoop doctor finds another stoopd"
}

dpkg-deb -x "$deb" "$work/root"
(cd "$work/root" && dpkg-deb --ctrl-tarfile "$deb" | tar -xO ./md5sums | md5sum --check --strict --quiet)
if command -v desktop-file-validate > /dev/null; then desktop-file-validate "$work"/root/usr/share/applications/*.desktop; fi
smoke "$work/root/usr/bin"
# packaging/stoop intentionally falls back to /usr/local/bin/node and /usr/bin/node when PATH has no node (or readlink).
# Verify it fails cleanly when no system Node >= 24 exists, and falls back to it cleanly when one does.
has_system_node=
for sys_node in /usr/local/bin/node /usr/bin/node; do
    if [ -x "$sys_node" ] && node_ver=$("$sys_node" --version 2> /dev/null); then
        node_major=${node_ver#v}
        if [ "${node_major%%.*}" -ge 24 ] 2> /dev/null; then
            has_system_node=1
            break
        fi
    fi
done
if [ -z "$has_system_node" ]; then
    if PATH=/nonexistent STOOP_NODE='' /bin/sh "$work/root/usr/bin/stoop" --version 2> /dev/null; then fail "runs without Node.js"; fi
else
    [ "$(PATH=/nonexistent STOOP_NODE='' /bin/sh "$work/root/usr/bin/stoop" --version)" = "stoop $version" ] \
        || fail "stoop did not fall back to system Node.js"
fi
say "runs after unpacking"

install() { sh install.sh "$@"; }
installed=$HOME/.local/lib/stoop
mkdir -p "$HOME/.config/stoop" "$HOME/.local/bin"
echo mine > "$HOME/.config/stoop/.env"
install --from dist > /dev/null
smoke "$HOME/.local/bin"
grep -qF "Exec=\"$installed/usr/bin/stoop-ui\"" "$HOME/.local/share/applications/io.github.kingpinisroot.stoop.desktop" || fail "launcher"
[ -f "$HOME/.local/share/icons/hicolor/128x128/apps/io.github.kingpinisroot.stoop.png" ] || fail "icon"
install --from dist > /dev/null # Again, over itself
say "install.sh"

# A changed package or list leaves what is there untouched.
mkdir "$work/bad"
cp "$deb" dist/SHA256SUMS "$work/bad/"
printf x >> "$work/bad/${deb##*/}"
if install --from "$work/bad" 2> /dev/null; then fail "install.sh takes a changed package"; fi
cp "$deb" "$work/bad/"
: > "$work/bad/SHA256SUMS"
if install --from "$work/bad" 2> /dev/null; then fail "install.sh takes a package without a checksum"; fi
"$HOME/.local/bin/stoop" --version > /dev/null
[ -z "$(find "$HOME/.local/lib" -maxdepth 1 -name '.stoop-*')" ] || fail "install.sh leaves something behind"
say "install.sh refuses what does not fit its checksum"

install --uninstall > /dev/null
left=$(cd "$HOME" && find . \( -type f -o -type l \) -print0 | xargs -0)
[ "$left" = "./.config/stoop/.env" ] || fail "uninstall leaves: $left"
# Files of others stay, and nothing is installed over them.
echo theirs > "$HOME/.local/bin/stoop"
if install --from dist 2> /dev/null; then fail "install.sh replaces a foreign file"; fi
install --uninstall > /dev/null
[ "$(cat "$HOME/.local/bin/stoop")" = theirs ] || fail "a foreign file is gone"
say "uninstall"
