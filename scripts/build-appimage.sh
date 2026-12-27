#!/bin/bash
# Builds dist/stoop_<version>_x86_64.AppImage and updates dist/SHA256SUMS. Needs no root and publishes nothing.
#
#   scripts/build-appimage.sh              builds everything first, stoop-ui with Vulkan
#   scripts/build-appimage.sh --packed     rebuilds JS agent and packs what is already in target/release
#   FEATURES= scripts/build-appimage.sh    without Vulkan
#
# Always uses the SHA-256-verified AppImage/type2-runtime binary (cached under
# ${XDG_CACHE_HOME:-$HOME/.cache}/stoop-build/ or provided via APPIMAGE_RUNTIME),
# passing it to APPIMAGETOOL / appimagetool (--runtime-file) when available or
# concatenating it with mksquashfs directly.
set -euo pipefail
umask 022
cd "$(dirname "$0")/.."

# Release from https://github.com/AppImage/type2-runtime/releases/tag/20251108;
# integrity is enforced by the pinned SHA-256 checksum below (release tags are mutable).
RUNTIME_TAG=20251108
RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/${RUNTIME_TAG}/runtime-x86_64"
RUNTIME_SHA256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

fail() { echo "build-appimage: $*" >&2; exit 1; }
packed=
case "${1:-}" in
    "") ;;
    --packed) packed=1 ;;
    *) fail "unknown option $1" ;;
esac

for tool in strip npm node sha256sum gzip; do
    command -v "$tool" > /dev/null || fail "$tool is missing"
done
[ "$(uname -s) $(uname -m)" = "Linux x86_64" ] || fail "only Linux x86_64 so far"

appimagetool=${APPIMAGETOOL:-$(command -v appimagetool || true)}
if [ -n "$appimagetool" ]; then
    [ -x "$appimagetool" ] || fail "APPIMAGETOOL is not executable: $appimagetool"
else
    command -v mksquashfs > /dev/null || fail "neither appimagetool nor mksquashfs is available"
fi

version=$(node -p 'require("./package.json").version')
pkg_name=$(node -p 'require("./package.json").name')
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
[ -f dist/main.js ] || fail "dist/main.js is missing"

stage=$(mktemp -d)
trap 'rm -rf "${stage:?}"' EXIT
appdir=$stage/stoop.AppDir
mkdir -m 755 "$appdir"
put() { install -D -m "$1" "$2" "$appdir/$3"; }

# Top-level AppDir entry point, desktop launcher and icon.
put 755 packaging/AppRun AppRun
put 644 packaging/io.github.kingpinisroot.stoop.desktop io.github.kingpinisroot.stoop.desktop
put 644 ui/assets/icon-512.png io.github.kingpinisroot.stoop.png
ln -s io.github.kingpinisroot.stoop.png "$appdir/.DirIcon"

# Bundled binaries and JS agent payload.
put 755 packaging/stoop usr/bin/stoop
for program in stoopd stoop-ui; do
    put 755 "target/release/$program" "usr/bin/$program"
    strip --strip-unneeded "$appdir/usr/bin/$program"
done
put 644 package.json usr/lib/stoop/package.json
for file in dist/*.js; do
    [ -f "$file" ] || fail "dist/*.js is missing"
    put 644 "$file" "usr/lib/stoop/$file"
done

# Desktop files, hicolor icons and license documentation.
for id in stoop stoopd; do
    put 644 "packaging/io.github.kingpinisroot.$id.desktop" "usr/share/applications/io.github.kingpinisroot.$id.desktop"
done
for size in 48 64 96 128 512; do
    put 644 "ui/assets/icon-$size.png" "usr/share/icons/hicolor/${size}x$size/apps/io.github.kingpinisroot.stoop.png"
done
put 644 LICENSE usr/share/doc/stoop/copyright
put 644 README.md usr/share/doc/stoop/README.md

# In --packed mode, reuse THIRD_PARTY_LICENSES.gz from the matching .deb if present to avoid invoking cargo.
deb_path=dist/stoop_${version}_amd64.deb
if [ -n "$packed" ] && [ -f "$deb_path" ] && command -v dpkg-deb > /dev/null \
    && dpkg-deb --fsys-tarfile "$deb_path" | tar -xO ./usr/share/doc/stoop/THIRD_PARTY_LICENSES.gz > "$stage/THIRD_PARTY_LICENSES.gz" 2> /dev/null \
    && [ -s "$stage/THIRD_PARTY_LICENSES.gz" ] && gzip -t "$stage/THIRD_PARTY_LICENSES.gz" 2> /dev/null; then
    put 644 "$stage/THIRD_PARTY_LICENSES.gz" usr/share/doc/stoop/THIRD_PARTY_LICENSES.gz
else
    node scripts/licenses.ts > "$stage/licenses"
    put 644 "$stage/licenses" usr/share/doc/stoop/THIRD_PARTY_LICENSES
    gzip -9n "$appdir/usr/share/doc/stoop/THIRD_PARTY_LICENSES"
fi

# Normalize timestamps for reproducible SquashFS archives.
find "$appdir" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +

verify_sha256() {
    local file=$1 expected=$2 actual
    [ -n "$expected" ] && [ -f "$file" ] || return 1
    actual=$(sha256sum "$file" 2> /dev/null | cut -d' ' -f1) || return 1
    [ "$actual" = "$expected" ]
}

cache_runtime_best_effort() {
    local src=$1 cache_dir=$2 cached=$3 cache_tmp=""
    mkdir -p "$cache_dir" 2> /dev/null || return 0
    cache_tmp=$(mktemp "$cache_dir/.runtime-XXXXXX" 2> /dev/null) || return 0
    if cp "$src" "$cache_tmp" 2> /dev/null \
        && chmod 644 "$cache_tmp" 2> /dev/null \
        && mv -fT "$cache_tmp" "$cached" 2> /dev/null; then
        return 0
    fi
    rm -f "$cache_tmp" 2> /dev/null || true
    return 0
}

runtime=""
fetch_runtime() {
    local expected=${APPIMAGE_RUNTIME_SHA256:-$RUNTIME_SHA256}
    local verified=$stage/runtime-x86_64

    if [ -n "${APPIMAGE_RUNTIME:-}" ]; then
        [ -f "$APPIMAGE_RUNTIME" ] || fail "APPIMAGE_RUNTIME does not exist: $APPIMAGE_RUNTIME"
        verify_sha256 "$APPIMAGE_RUNTIME" "$expected" || fail "SHA-256 mismatch for APPIMAGE_RUNTIME: $APPIMAGE_RUNTIME"
        cp "$APPIMAGE_RUNTIME" "$verified" || fail "failed to stage APPIMAGE_RUNTIME"
        verify_sha256 "$verified" "$expected" || fail "SHA-256 mismatch after staging APPIMAGE_RUNTIME"
        runtime=$verified
        return 0
    fi

    local cache_dir=${XDG_CACHE_HOME:-$HOME/.cache}/stoop-build
    local cached=$cache_dir/type2-runtime-${RUNTIME_TAG}-x86_64
    if [ -f "$cached" ] && verify_sha256 "$cached" "$expected"; then
        cp "$cached" "$verified" || fail "failed to stage cached runtime"
        verify_sha256 "$verified" "$expected" || fail "SHA-256 mismatch after staging cached runtime"
        runtime=$verified
        return 0
    fi

    command -v curl > /dev/null || fail "curl is missing and no cached type2-runtime was found at $cached"
    curl --fail --location --proto '=https' --silent --show-error --output "$verified" "$RUNTIME_URL" \
        || fail "failed to download type2-runtime from $RUNTIME_URL"
    verify_sha256 "$verified" "$expected" || fail "SHA-256 mismatch for downloaded $RUNTIME_URL"

    # Populate the cache on a best-effort basis; always use the verified file in $stage.
    cache_runtime_best_effort "$verified" "$cache_dir" "$cached"
    runtime=$verified
}

fetch_runtime
[ -f "$runtime" ] || fail "verified runtime was not prepared"

appimage=stoop_${version}_x86_64.AppImage
if [ -n "$appimagetool" ]; then
    APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$appimagetool" --no-appstream --runtime-file "$runtime" "$appdir" "$stage/$appimage" > /dev/null
else
    mksquashfs "$appdir" "$stage/app.squashfs" -root-owned -noappend -no-xattrs -comp zstd -b 262144 > /dev/null
    cat "$runtime" "$stage/app.squashfs" > "$stage/$appimage"
fi

mkdir -p dist
chmod 755 "$stage/$appimage"
mv -f "$stage/$appimage" "dist/$appimage"

# Refresh dist/SHA256SUMS deterministically across all present release packages for this version.
packages=()
for candidate in "stoop_${version}_amd64.deb" "${pkg_name}-${version}.tgz" "$appimage"; do
    if [ -f "dist/$candidate" ]; then
        packages+=("$candidate")
    fi
done
(cd dist && sha256sum "${packages[@]}" > SHA256SUMS.tmp && mv -f SHA256SUMS.tmp SHA256SUMS)

echo "dist/$appimage"
echo "dist/SHA256SUMS"
