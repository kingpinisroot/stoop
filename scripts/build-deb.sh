#!/bin/bash
# Builds dist/stoop_<version>_amd64.deb, dist/stoop-cli-<version>.tgz and dist/SHA256SUMS. Needs no root and publishes
# nothing.
#
#   scripts/build-deb.sh              builds everything first, stoop-ui with Vulkan
#   scripts/build-deb.sh --packed     only packs what is already in target/release
#   FEATURES= scripts/build-deb.sh    without Vulkan
set -euo pipefail
umask 022
cd "$(dirname "$0")/.."

fail() { echo "build-deb: $*" >&2; exit 1; }
packed=
case "${1:-}" in
    "") ;;
    --packed) packed=1 ;;
    *) fail "unknown option $1" ;;
esac
for tool in dpkg-deb dpkg-shlibdeps strip npm node sha256sum; do
    command -v "$tool" > /dev/null || fail "$tool is missing"
done
[ "$(dpkg --print-architecture)" = amd64 ] || fail "only x86_64 so far"

version=$(node -p 'require("./package.json").version')
grep -qx "version = \"$version\"" Cargo.toml || fail "package.json says $version, Cargo.toml something else"
grep -qx "VERSION=$version" install.sh || fail "install.sh is for another version than $version"
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}

if [ -z "$packed" ]; then
    # On its own, so that it does not get features that only stoop-ui needs.
    cargo build --release --locked -p stoopd
    cargo build --release --locked -p stoop-ui --features "${FEATURES-vulkan}"
fi
for program in stoopd stoop-ui; do
    found=$("target/release/$program" --version 2> /dev/null) || fail "target/release/$program does not run"
    [ "$found" = "$program $version" ] || fail "target/release/$program is \"$found\", not $version"
done
npm run --silent build

stage=$(mktemp -d)
trap 'rm -rf "${stage:?}"' EXIT
root=$stage/stoop
put() { install -D -m "$1" "$2" "$root/$3"; }

put 755 packaging/stoop usr/bin/stoop
for program in stoopd stoop-ui; do
    put 755 "target/release/$program" "usr/bin/$program"
    strip --strip-unneeded "$root/usr/bin/$program"
done
put 644 package.json usr/lib/stoop/package.json
for file in dist/*.js; do put 644 "$file" "usr/lib/stoop/$file"; done
for id in stoop stoopd; do
    put 644 "packaging/io.github.kingpinisroot.$id.desktop" "usr/share/applications/io.github.kingpinisroot.$id.desktop"
done
for size in 48 64 96 128 512; do
    put 644 "ui/assets/icon-$size.png" "usr/share/icons/hicolor/${size}x$size/apps/io.github.kingpinisroot.stoop.png"
done
put 644 LICENSE usr/share/doc/stoop/copyright
put 644 README.md usr/share/doc/stoop/README.md
deb=stoop_${version}_amd64.deb
# In --packed mode, reuse THIRD_PARTY_LICENSES.gz from the matching .deb if present to avoid invoking cargo.
if [ -n "$packed" ] && [ -f "dist/$deb" ] \
    && dpkg-deb --fsys-tarfile "dist/$deb" | tar -xO ./usr/share/doc/stoop/THIRD_PARTY_LICENSES.gz > "$stage/THIRD_PARTY_LICENSES.gz" 2> /dev/null \
    && [ -s "$stage/THIRD_PARTY_LICENSES.gz" ] && gzip -t "$stage/THIRD_PARTY_LICENSES.gz" 2> /dev/null; then
    put 644 "$stage/THIRD_PARTY_LICENSES.gz" usr/share/doc/stoop/THIRD_PARTY_LICENSES.gz
else
    node scripts/licenses.ts > "$stage/licenses"
    put 644 "$stage/licenses" usr/share/doc/stoop/THIRD_PARTY_LICENSES
    gzip -9n "$root/usr/share/doc/stoop/THIRD_PARTY_LICENSES"
fi

# What the programs link to, with the versions of this computer. The rest is what iced loads by itself while running.
mkdir "$stage/debian"
printf 'Source: stoop\n\nPackage: stoop\nArchitecture: amd64\n' > "$stage/debian/control"
linked=$(cd "$stage" && dpkg-shlibdeps -O -e stoop/usr/bin/stoopd -e stoop/usr/bin/stoop-ui 2> /dev/null | sed -n 's/^shlibs:Depends=//p')
[ -n "$linked" ] || fail "dpkg-shlibdeps found no dependencies"
mkdir "$root/DEBIAN"
cat > "$root/DEBIAN/control" << END
Package: stoop
Version: $version
Architecture: amd64
Maintainer: kingpinisroot <344552217+kingpinisroot@users.noreply.github.com>
Installed-Size: $(du -sk --apparent-size "$root/usr" | cut -f1)
Depends: $linked, libwayland-client0, libwayland-egl1, libegl1, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon-x11-0
Recommends: nodejs (>= 24), xdg-desktop-portal-gnome, xwayland, mesa-vulkan-drivers, speech-dispatcher
Section: utils
Priority: optional
Homepage: https://github.com/kingpinisroot/stoop
Description: computer-use agent for GNOME Wayland
 Give it a task. It looks at your screen, moves the mouse, types, and asks you
 before anything critical. Contains the daemon stoopd, the agent stoop and the
 control center stoop-ui with voice and a kill switch.
 .
 The agent needs Node.js 24 or newer, for example from nodejs.org or nvm.
END
(cd "$root" && find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums)

dpkg-deb --root-owner-group -Zxz --build "$root" "dist/$deb" > /dev/null
tarball=$(npm pack --silent --ignore-scripts --pack-destination dist)
packages=()
for candidate in "$deb" "$tarball" "stoop_${version}_x86_64.AppImage"; do
    if [ -f "dist/$candidate" ]; then
        packages+=("$candidate")
    fi
done
(cd dist && sha256sum "${packages[@]}" > SHA256SUMS.tmp && mv -f SHA256SUMS.tmp SHA256SUMS)
echo "dist/$deb"
echo "dist/$tarball"
echo "dist/SHA256SUMS"
