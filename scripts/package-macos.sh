#!/bin/bash
set -euo pipefail

if [[ $# -gt 0 ]]; then
    echo "Usage: ./scripts/package-macos.sh" >&2
    [[ $# -eq 1 && ( $1 == --help || $1 == -h ) ]] && exit 0
    exit 2
fi
if [[ $(uname -s) != Darwin ]]; then
    echo "Building Retag.app and DMG requires macOS." >&2
    exit 1
fi

export PATH="$HOME/.cargo/bin:$PATH"
export MACOSX_DEPLOYMENT_TARGET="13.0"

cd "$(dirname "$0")/.."
output="$PWD/dist/macos"
mkdir -p "$output"
work=$(mktemp -d "$output/.package.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
volume="$work/volume"
app="$volume/Retag.app"
iconset="$work/Retag.iconset"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$iconset"

installed_targets=$(rustup target list --installed)
want_arm64="aarch64-apple-darwin"
want_x86="x86_64-apple-darwin"

build_target() {
    local target="$1"
    local log="$2"
    cargo build --locked --release --target "$target" -p retag-gui --bin Retag \
        --message-format=json-render-diagnostics > "$log"
}

if grep -qx "$want_arm64" <<<"$installed_targets" && grep -qx "$want_x86" <<<"$installed_targets"; then
    echo "Building Universal 2 (arm64 + x86_64) for macOS $MACOSX_DEPLOYMENT_TARGET+..."
    build_target "$want_arm64" "$work/build-arm64.jsonl"
    build_target "$want_x86" "$work/build-x86_64.jsonl"
    build_mode="universal2"
else
    echo "NOTE: Both $want_arm64 and $want_x86 targets are required for Universal 2." >&2
    echo "Run: rustup target add aarch64-apple-darwin x86_64-apple-darwin" >&2
    echo "Building native host architecture only for now..." >&2
    cargo build --locked --release -p retag-gui --bin Retag \
        --message-format=json-render-diagnostics > "$work/build-host.jsonl"
    build_mode="host"
fi

package_id=$(cargo pkgid --locked -p retag-gui)
python3 - "$work" "$app" "$package_id" "$build_mode" <<'PY'
import json
import plistlib
import shutil
import subprocess
import sys
from pathlib import Path

work, app = map(Path, sys.argv[1:3])
package_id = sys.argv[3]
build_mode = sys.argv[4]

def parse_build(jsonl_path: Path):
    with jsonl_path.open() as log:
        messages = [m for line in log if (m := json.loads(line)).get("package_id") == package_id]
    binary = next(m["executable"] for m in messages if m.get("executable") and m["target"]["name"] == "Retag")
    resources = next(Path(m["out_dir"]) for m in messages if m["reason"] == "build-script-executed")
    return Path(binary), resources

out_bin = app / "Contents/MacOS/Retag"
if build_mode == "universal2":
    arm_bin, resources = parse_build(work / "build-arm64.jsonl")
    x86_bin, _ = parse_build(work / "build-x86_64.jsonl")
    subprocess.check_call(["lipo", "-create", str(arm_bin), str(x86_bin), "-output", str(out_bin)])
else:
    host_bin, resources = parse_build(work / "build-host.jsonl")
    shutil.copyfile(host_bin, out_bin)

out_bin.chmod(0o755)
version = package_id.rsplit("#", 1)[-1].rsplit("@", 1)[-1]
shutil.copyfile(resources / "macos-icon.png", work / "icon.png")

with (app / "Contents/Info.plist").open("wb") as f:
    plistlib.dump({
        "CFBundleInfoDictionaryVersion": "6.0",
        "CFBundleIdentifier": "com.retag.app",
        "CFBundleName": "Retag",
        "CFBundleDisplayName": "Retag",
        "CFBundleExecutable": "Retag",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": version,
        "CFBundleIconFile": "Retag.icns",
        "LSMinimumSystemVersion": "13.0",
        "NSHighResolutionCapable": True,
        "LSApplicationCategoryType": "public.app-category.music",
    }, f)
PY

for points in 16 32 128 256 512; do
    sips -z "$points" "$points" "$work/icon.png" \
        --out "$iconset/icon_${points}x${points}.png" >/dev/null
    retina=$((points * 2))
    sips -z "$retina" "$retina" "$work/icon.png" \
        --out "$iconset/icon_${points}x${points}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/Retag.icns"
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict "$app"

echo "Architectures: $(lipo -archs "$app/Contents/MacOS/Retag")"

ln -s /Applications "$volume/Applications"
if diskutil image create from --help >/dev/null 2>&1; then
    diskutil image create from --volumeName Retag --format UDZO "$volume" "$work/Retag.dmg"
else
    # Older macOS releases use hdiutil for folder-based images.
    hdiutil create -volname Retag -srcfolder "$volume" -fs HFS+ -format UDZO "$work/Retag.dmg"
fi
hdiutil verify "$work/Retag.dmg"

python3 - "$work" <<'PUBLISH'
import fcntl
import os
import sys
from pathlib import Path

work = Path(sys.argv[1])
output = work.parent
lock = os.open(output, os.O_RDONLY)
fcntl.flock(lock, fcntl.LOCK_EX)
app = output / "Retag.app"
staged = work / "volume/Retag.app"
previous = work / "previous.app"
if os.path.lexists(app):
    app.rename(previous)
try:
    staged.rename(app)
    (work / "Retag.dmg").replace(output / "Retag.dmg")
except OSError:
    if not staged.exists():
        app.rename(staged)
    if os.path.lexists(previous):
        previous.rename(app)
    raise
PUBLISH

printf 'App: %s\nDMG: %s\n' "$output/Retag.app" "$output/Retag.dmg"
