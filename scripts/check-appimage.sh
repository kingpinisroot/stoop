#!/bin/bash
# Checks what scripts/build-appimage.sh built: checksums, permissions, extracted AppDir layout and runtime behavior.
# Everything runs in a temporary folder with its own HOME and XDG_RUNTIME_DIR, nothing touches the host user data.
set -euo pipefail
cd "$(dirname "$0")/.."

fail() { echo "check-appimage: $*" >&2; exit 1; }
say() { echo "ok  $*"; }

version=$(node -p 'require("./package.json").version')
name=stoop_${version}_x86_64.AppImage
appimage=$PWD/dist/$name
[ -f "$appimage" ] || fail "$appimage is missing"

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT

# Checksums: verify SHA256SUMS names this AppImage once and every listed package matches.
[ -f dist/SHA256SUMS ] || fail "dist/SHA256SUMS is missing"
awk -v file="$name" '$2 == file || $2 == "*" file' dist/SHA256SUMS > "$work/sum"
[ "$(wc -l < "$work/sum")" -eq 1 ] || fail "dist/SHA256SUMS does not name $name exactly once"
(cd dist && sha256sum --check --strict --quiet SHA256SUMS)
say "checksums"

# File permissions and Type-2 AppImage ELF magic ("AI\x02" at offset 8).
perm=$(stat -c '%A' "$appimage")
[ -x "$appimage" ] || fail "AppImage is not executable: $perm"
if [ "${perm:8:1}" = "w" ] || [[ "$perm" == *[sS]* ]]; then
    fail "unsafe AppImage permissions: $perm"
fi
magic=$(od -An -tx1 -j 8 -N 3 "$appimage" | tr -d ' \n')
[ "$magic" = "414902" ] || fail "unexpected Type-2 AppImage magic: $magic"
say "permissions and type-2 header"

# Isolated HOME, XDG_RUNTIME_DIR and TMPDIR with desktop and API environment variables cleared.
export HOME=$work/home XDG_RUNTIME_DIR=$work/run TMPDIR=$work/tmp
unset XDG_CONFIG_HOME XDG_STATE_HOME XDG_DATA_HOME XDG_CACHE_HOME WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS
unset DEEPSEEK_API_KEY GEMINI_API_KEY GROQ_API_KEY "${!STOOP_@}"
unset APPIMAGE APPDIR ARGV0 OWD APPIMAGE_EXTRACT_AND_RUN
mkdir -m 700 "$HOME" "$XDG_RUNTIME_DIR" "$TMPDIR"

# Extract AppDir with --appimage-extract and inspect contents.
mkdir "$work/extract"
(cd "$work/extract" && "$appimage" --appimage-extract > /dev/null)
root=$work/extract/squashfs-root
[ -d "$root" ] || fail "--appimage-extract did not create squashfs-root"

for exe in AppRun usr/bin/stoop usr/bin/stoopd usr/bin/stoop-ui; do
    [ -x "$root/$exe" ] || fail "missing executable $exe in AppDir"
done
for file in \
    io.github.kingpinisroot.stoop.desktop \
    io.github.kingpinisroot.stoop.png \
    .DirIcon \
    usr/lib/stoop/package.json \
    usr/lib/stoop/dist/main.js \
    usr/share/applications/io.github.kingpinisroot.stoop.desktop \
    usr/share/applications/io.github.kingpinisroot.stoopd.desktop \
    usr/share/doc/stoop/copyright \
    usr/share/doc/stoop/README.md \
    usr/share/doc/stoop/THIRD_PARTY_LICENSES.gz; do
    [ -s "$root/$file" ] || fail "missing or empty $file in AppDir"
done
desktop_count=$(find "$root" -maxdepth 1 -name '*.desktop' | wc -l)
[ "$desktop_count" -eq 1 ] || fail "expected 1 top-level .desktop file in AppDir, found $desktop_count"
for size in 48 64 96 128 512; do
    [ -s "$root/usr/share/icons/hicolor/${size}x${size}/apps/io.github.kingpinisroot.stoop.png" ] \
        || fail "missing ${size}x${size} icon in AppDir"
done
gzip -t "$root/usr/share/doc/stoop/THIRD_PARTY_LICENSES.gz" || fail "corrupt THIRD_PARTY_LICENSES.gz"
if find "$root" -type f \( -perm /002 -o -perm /6000 \) | grep .; then
    fail "unsafe file permissions inside AppDir"
fi
if command -v desktop-file-validate > /dev/null; then
    desktop-file-validate "$root/io.github.kingpinisroot.stoop.desktop" "$root"/usr/share/applications/*.desktop
fi
# Fake Node.js 24 shim used with STOOP_NODE to inspect APPDIR, ARGV0 and the resolved main.js path.
cat > "$work/node-shim.sh" << 'EOF'
#!/bin/sh
if [ "${1:-}" = "--version" ]; then
    echo "v24.0.0"
    exit 0
fi
printf 'APPDIR=%s\n' "${APPDIR:-}"
printf 'ARGV0_SET=%s\n' "${ARGV0+yes}"
printf 'SCRIPT=%s\n' "${1:-}"
shift || true
printf 'ARGS=%s\n' "$*"
EOF
chmod 755 "$work/node-shim.sh"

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
    if PATH=/nonexistent STOOP_NODE='' /bin/sh "$root/usr/bin/stoop" --version 2> /dev/null; then
        fail "stoop runs without Node.js"
    fi
else
    [ "$(PATH=/nonexistent STOOP_NODE='' /bin/sh "$root/usr/bin/stoop" --version)" = "stoop $version" ] \
        || fail "stoop did not fall back to system Node.js"
fi

# Even without readlink in PATH, packaging/stoop must resolve the bundled main.js, never /lib/stoop/dist/main.js.
real_root=$(readlink -f "$root")
shim_no_path=$(PATH=/nonexistent STOOP_NODE="$work/node-shim.sh" /bin/sh "$root/usr/bin/stoop" --version)
printf '%s\n' "$shim_no_path" | grep -Fx "SCRIPT=$real_root/usr/lib/stoop/dist/main.js" > /dev/null \
    || fail "stoop without readlink in PATH did not resolve bundled main.js"
say "extracted AppDir layout, desktop files, icons and licenses"

# Prepare multicall symlinks to test ARGV0 dispatch.
mkdir "$work/links"
for program in stoop stoopd stoop-ui; do
    ln -s "$appimage" "$work/links/$program"
done

# Helper that verifies CLI routing, bundled stoopd discovery and MCP initialize handshake.
# No "grep -q" on command pipelines: it closes stdout early and causes SIGPIPE under pipefail.
smoke_run() {
    local mode=$1
    local -a run_cmd=("$appimage")
    local -a link_args=()
    if [ "$mode" = extract ]; then
        run_cmd+=("--appimage-extract-and-run")
        link_args=("--appimage-extract-and-run")
    fi

    # Default CLI routing (stoop).
    [ "$("${run_cmd[@]}" --version)" = "stoop $version" ] || fail "[$mode] --version"
    "${run_cmd[@]}" --help | grep "^Usage: stoop" > /dev/null || fail "[$mode] --help"
    "${run_cmd[@]}" --demo | grep "Blocked by the hard guard" > /dev/null || fail "[$mode] --demo"
    if "${run_cmd[@]}" --nope 2> /dev/null; then fail "[$mode] accepts unknown option"; fi

    # doctor --json must resolve the bundled stoopd and stoop-ui inside the AppImage mount/extraction root.
    local doctor_out
    doctor_out=$("${run_cmd[@]}" doctor --json || true)
    VERSION="$version" REPO_ROOT="$PWD" node -e '
        const data = JSON.parse(require("fs").readFileSync(0, "utf8"));
        if (data.version !== process.env.VERSION) process.exit(1);
        const byName = new Map(data.checks.map((c) => [c.name, c]));
        for (const [label, suffix] of [["stoopd", "/usr/bin/stoopd"], ["Control center", "/usr/bin/stoop-ui"]]) {
            const item = byName.get(label);
            if (!item || item.result !== "ok") process.exit(2);
            if (!item.detail.endsWith(suffix) || item.detail === suffix || item.detail === "/usr/local" + suffix.slice(4)) process.exit(3);
            if (item.detail.startsWith(process.env.REPO_ROOT + "/")) process.exit(4);
        }
    ' <<< "$doctor_out" || fail "[$mode] stoop doctor --json did not find bundled stoopd/stoop-ui"

    # Explicit program selectors: stoop, stoopd, stoop-ui.
    for program in stoop stoopd stoop-ui; do
        [ "$("${run_cmd[@]}" "$program" --version)" = "$program $version" ] || fail "[$mode] $program --version"
        "${run_cmd[@]}" "$program" --help | grep "^Usage: $program" > /dev/null || fail "[$mode] $program --help"
        if "${run_cmd[@]}" "$program" --nope 2> /dev/null; then fail "[$mode] $program accepts unknown option"; fi
    done

    # ARGV0 symlink dispatch.
    for program in stoop stoopd stoop-ui; do
        [ "$("$work/links/$program" "${link_args[@]}" --version)" = "$program $version" ] || fail "[$mode] ARGV0 $program --version"
    done

    # MCP stdio initialize handshake.
    local mcp_req mcp_res
    mcp_req='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"check-appimage","version":"1.0"}}}'
    mcp_res=$(printf '%s\n' "$mcp_req" | "${run_cmd[@]}" mcp)
    VERSION="$version" node -e '
        const msg = JSON.parse(require("fs").readFileSync(0, "utf8").trim());
        if (msg.jsonrpc !== "2.0" || msg.id !== 1) process.exit(1);
        if (!msg.result || !msg.result.serverInfo) process.exit(2);
        if (msg.result.serverInfo.name !== "stoop" || msg.result.serverInfo.version !== process.env.VERSION) process.exit(3);
    ' <<< "$mcp_res" || fail "[$mode] stoop mcp initialize handshake failed"

    # Verify via STOOP_NODE shim that stoop executes $APPDIR/usr/lib/stoop/dist/main.js (never host /usr/lib)
    # and that AppRun unsets ARGV0 before exec'ing child processes.
    local shim_out
    shim_out=$(STOOP_NODE="$work/node-shim.sh" "${run_cmd[@]}" --version)
    REPO_ROOT="$PWD" node -e '
        const lines = Object.fromEntries(
            require("fs").readFileSync(0, "utf8").trim().split("\n").map((line) => {
                const idx = line.indexOf("=");
                return [line.slice(0, idx), line.slice(idx + 1)];
            })
        );
        if (!lines.APPDIR || lines.APPDIR === "/") process.exit(1);
        if (lines.ARGV0_SET !== "") process.exit(2);
        if (lines.SCRIPT !== lines.APPDIR + "/usr/lib/stoop/dist/main.js") process.exit(3);
        if (lines.SCRIPT === "/usr/lib/stoop/dist/main.js" || lines.SCRIPT === "/usr/local/lib/stoop/dist/main.js") process.exit(4);
        if (lines.SCRIPT.startsWith(process.env.REPO_ROOT + "/")) process.exit(5);
        if (lines.ARGS !== "--version") process.exit(6);
    ' <<< "$shim_out" || fail "[$mode] stoop did not invoke bundled APPDIR/usr/lib/stoop/dist/main.js (or leaked ARGV0)"

    # Also verify ARGV0 symlink dispatch unsets ARGV0 and invokes bundled main.js.
    shim_out=$(STOOP_NODE="$work/node-shim.sh" "$work/links/stoop" "${link_args[@]}" --version)
    node -e '
        const lines = Object.fromEntries(
            require("fs").readFileSync(0, "utf8").trim().split("\n").map((line) => {
                const idx = line.indexOf("=");
                return [line.slice(0, idx), line.slice(idx + 1)];
            })
        );
        if (!lines.APPDIR || lines.ARGV0_SET !== "") process.exit(1);
        if (lines.SCRIPT !== lines.APPDIR + "/usr/lib/stoop/dist/main.js") process.exit(2);
        if (lines.ARGS !== "--version") process.exit(3);
    ' <<< "$shim_out" || fail "[$mode] ARGV0 stoop did not invoke bundled main.js cleanly"

    # install and uninstall must be rejected inside the AppImage and must never create .desktop files.
    local err_file=$work/install-$mode.err
    local subcmd
    for subcmd in install uninstall; do
        if "${run_cmd[@]}" "$subcmd" > /dev/null 2> "$err_file"; then
            fail "[$mode] $subcmd unexpectedly succeeded in AppImage"
        fi
        grep -qi "appimage" "$err_file" || fail "[$mode] $subcmd did not explain AppImage rejection"

        if "${run_cmd[@]}" stoop-ui "$subcmd" > /dev/null 2> "$err_file"; then
            fail "[$mode] stoop-ui $subcmd unexpectedly succeeded in AppImage"
        fi
        grep -qi "appimage" "$err_file" || fail "[$mode] stoop-ui $subcmd did not explain AppImage rejection"

        if "$work/links/stoop-ui" "${link_args[@]}" "$subcmd" > /dev/null 2> "$err_file"; then
            fail "[$mode] ARGV0 stoop-ui $subcmd unexpectedly succeeded in AppImage"
        fi
        grep -qi "appimage" "$err_file" || fail "[$mode] ARGV0 stoop-ui $subcmd did not explain AppImage rejection"
    done
    if [ -d "$HOME/.local/share/applications" ] && find "$HOME/.local/share/applications" -name '*.desktop' | grep .; then
        fail "[$mode] rejected install/uninstall created .desktop files"
    fi

    # Unquoted multi-word tasks starting with install/uninstall (and top-level orb) must route to stoop,
    # never to launcher install or stoop-ui.
    local task_out
    task_out=$(STOOP_NODE="$work/node-shim.sh" "${run_cmd[@]}" install chrome) \
        || fail "[$mode] unquoted 'install chrome' was rejected instead of routed to stoop"
    node -e '
        const lines = Object.fromEntries(
            require("fs").readFileSync(0, "utf8").trim().split("\n").map((line) => {
                const idx = line.indexOf("=");
                return [line.slice(0, idx), line.slice(idx + 1)];
            })
        );
        if (lines.SCRIPT !== lines.APPDIR + "/usr/lib/stoop/dist/main.js") process.exit(1);
        if (lines.ARGS !== "install chrome") process.exit(2);
    ' <<< "$task_out" || fail "[$mode] unquoted 'install chrome' was not routed to bundled stoop"

    task_out=$(STOOP_NODE="$work/node-shim.sh" "${run_cmd[@]}" uninstall firefox) \
        || fail "[$mode] unquoted 'uninstall firefox' was rejected instead of routed to stoop"
    node -e '
        const lines = Object.fromEntries(
            require("fs").readFileSync(0, "utf8").trim().split("\n").map((line) => {
                const idx = line.indexOf("=");
                return [line.slice(0, idx), line.slice(idx + 1)];
            })
        );
        if (lines.SCRIPT !== lines.APPDIR + "/usr/lib/stoop/dist/main.js") process.exit(1);
        if (lines.ARGS !== "uninstall firefox") process.exit(2);
    ' <<< "$task_out" || fail "[$mode] unquoted 'uninstall firefox' was not routed to bundled stoop"

    task_out=$(STOOP_NODE="$work/node-shim.sh" "${run_cmd[@]}" orb test) \
        || fail "[$mode] top-level 'orb' was not routed to stoop"
    node -e '
        const lines = Object.fromEntries(
            require("fs").readFileSync(0, "utf8").trim().split("\n").map((line) => {
                const idx = line.indexOf("=");
                return [line.slice(0, idx), line.slice(idx + 1)];
            })
        );
        if (lines.SCRIPT !== lines.APPDIR + "/usr/lib/stoop/dist/main.js") process.exit(1);
        if (lines.ARGS !== "orb test") process.exit(2);
    ' <<< "$task_out" || fail "[$mode] top-level 'orb' was not routed to bundled stoop"
}

smoke_run extract
say "runs via --appimage-extract-and-run"

# Test direct FUSE execution when the environment permits FUSE mounts.
fuse_out=""
if fuse_out=$("$appimage" --version 2> "$work/fuse.err"); then
    [ "$fuse_out" = "stoop $version" ] || fail "direct FUSE --version returned unexpected output: $fuse_out"
    smoke_run fuse
    say "runs directly via FUSE"
else
    if grep -iqE "fuse|fusermount|cannot mount appimage|operation not permitted|permission denied" "$work/fuse.err"; then
        echo "skip direct FUSE run (FUSE mount unavailable in this environment; --appimage-extract-and-run passed)"
    else
        cat "$work/fuse.err" >&2
        fail "direct AppImage launch failed for a non-FUSE reason"
    fi
fi
