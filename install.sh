#!/bin/sh
# Installs stoop for you alone, without root. Everything it brings is in ~/.local/lib/stoop, with links in
# ~/.local/bin and an entry in the app grid.
#
#   sh install.sh                 download the release and install it
#   sh install.sh --from DIR      install from a folder with the .deb and its SHA256SUMS
#   sh install.sh --uninstall     remove all of it. Settings, keys, logs and speech models stay
#
# On Debian and Ubuntu, the .deb itself does the same for all users: sudo apt install ./stoop_*_amd64.deb
set -eu
umask 022

VERSION=0.4.0
RELEASES=https://github.com/kingpinisroot/stoop/releases/download
ID=io.github.kingpinisroot.stoop
: "${HOME:?HOME is not set}"
LIB=$HOME/.local/lib/stoop
BIN=$HOME/.local/bin
DATA=${XDG_DATA_HOME:-$HOME/.local/share}
PROGRAMS="stoop stoopd stoop-ui"

fail() {
    echo "install.sh: $*" >&2
    exit 1
}

# Whether this file belongs to this installation
is_ours() {
    [ -f "$1" ] && grep -qF "$LIB/" "$1"
}

is_our_link() {
    [ -L "$1" ] && case $(readlink "$1") in "$LIB"/*) true ;; *) false ;; esac
}

uninstall() {
    for program in $PROGRAMS; do
        if is_our_link "$BIN/$program"; then rm "${BIN:?}/${program:?}"; fi
    done
    if is_ours "$DATA/applications/$ID.desktop"; then
        rm "${DATA:?}/applications/${ID:?}.desktop"
        for size in 48 64 96 128 512; do
            rm -f "${DATA:?}/icons/hicolor/${size:?}x${size:?}/apps/${ID:?}.png"
        done
    fi
    if is_ours "$DATA/applications/${ID}d.desktop"; then rm "${DATA:?}/applications/${ID:?}d.desktop"; fi
    if [ -e "$LIB/.stoop" ]; then rm -r "${HOME:?}/.local/lib/stoop"; fi
    echo "stoop is removed. Your settings, keys, logs and speech models are still there:"
    echo "  ${XDG_CONFIG_HOME:-$HOME/.config}/stoop  ${XDG_STATE_HOME:-$HOME/.local/state}/stoop  $DATA/stoop"
}

# One argument for Exec. GNOME decodes the line twice: first as a string, then as a command line.
quoted() {
    printf '"%s"' "$(printf %s "$1" | sed 's/\\/\\\\\\\\/g; s/["`$]/\\\\&/g; s/%/%%/g')"
}

launcher() {
    sed '/^Exec=/d' "$LIB/usr/share/applications/$1.desktop"
    printf 'Exec=%s\n' "$(quoted "$LIB/usr/bin/$2")"
}

unpack() {
    if command -v dpkg-deb > /dev/null; then
        dpkg-deb -x "$1" "$2"
    else
        command -v ar > /dev/null || fail "neither dpkg-deb nor ar is there to unpack the package"
        ar p "$1" data.tar.xz | tar -xJ -C "$2"
    fi
}

from=
case "${1:-}" in
    "") ;;
    --uninstall) uninstall; exit 0 ;;
    --from) from=${2:?--from needs a folder} ;;
    --help | -h) sed -n '2,/^set/{/^set/d;s/^# \{0,1\}//;p;}' "$0"; exit 0 ;;
    *) fail "unknown option $1, see --help" ;;
esac

[ "$(id -u)" != 0 ] || fail "this installs for one user. Run it without root, or install the .deb with apt"
[ "$(uname -s) $(uname -m)" = "Linux x86_64" ] || fail "there is only a build for Linux on x86_64. See the README to build it yourself"
command -v sha256sum > /dev/null || fail "sha256sum is missing"

# Nothing that belongs to someone else is replaced.
if [ -e "$LIB" ] && [ ! -e "$LIB/.stoop" ]; then fail "$LIB is not from this script. Move it away first"; fi
for program in $PROGRAMS; do
    if [ -e "$BIN/$program" ] || [ -L "$BIN/$program" ]; then
        is_our_link "$BIN/$program" || fail "$BIN/$program is not from this script. Remove it first"
    fi
done

mkdir -p "$HOME/.local/lib" "$BIN" "$DATA/applications"
work=$(mktemp -d "$HOME/.local/lib/.stoop-XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
trap 'exit 1' INT TERM HUP

deb=stoop_${VERSION}_amd64.deb
if [ -n "$from" ]; then
    cp "$from/$deb" "$from/SHA256SUMS" "$work/" || fail "$from needs $deb and SHA256SUMS"
else
    command -v curl > /dev/null || fail "curl is missing"
    for file in "$deb" SHA256SUMS; do
        curl --fail --location --proto '=https' --silent --show-error --output "$work/$file" "$RELEASES/v$VERSION/$file" || fail "cannot download $file"
    done
fi
# Only the line for exactly this file counts. Without one, nothing is installed.
awk -v file="$deb" '$2 == file || $2 == "*" file' "$work/SHA256SUMS" > "$work/sum"
[ "$(wc -l < "$work/sum")" -eq 1 ] || fail "SHA256SUMS does not name $deb exactly once"
(cd "$work" && sha256sum --check --strict --status sum) || fail "the checksum of $deb is wrong. Nothing was installed"

mkdir "$work/new"
unpack "$work/$deb" "$work/new"
touch "$work/new/.stoop"
for program in stoopd stoop-ui; do
    "$work/new/usr/bin/$program" --version > /dev/null || fail "$program does not run here, see the message above. Nothing was installed"
done

# Whatever runs right now keeps its old files until it ends.
if [ -e "$LIB" ]; then mv "$LIB" "$work/old"; fi
mv "$work/new" "$LIB"
for program in $PROGRAMS; do ln -sfn "$LIB/usr/bin/$program" "$BIN/$program"; done
launcher "$ID" stoop-ui > "$DATA/applications/$ID.desktop"
# GNOME ties its permission for stoopd to this hidden file. An existing one may belong to a permission that works.
if [ ! -e "$DATA/applications/${ID}d.desktop" ]; then launcher "${ID}d" stoopd > "$DATA/applications/${ID}d.desktop"; fi
(cd "$LIB/usr/share/icons/hicolor" && for icon in */apps/"$ID.png"; do
    mkdir -p "$DATA/icons/hicolor/${icon%/*}"
    cp "$icon" "$DATA/icons/hicolor/$icon"
done)

echo "stoop $VERSION is installed for $(id -un)."
case ":$PATH:" in
    *":$BIN:"*) ;;
    *) echo "$BIN is not in your PATH yet. Log in again, or add it in your shell." ;;
esac
echo "Next: stoop doctor    checks what is still missing"
echo "      stoop --demo    a dry run without a key"
