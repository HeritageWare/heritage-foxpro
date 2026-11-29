#!/bin/sh
set -eu

usage() {
    echo "Usage: $0 /absolute/path/Heritage FoxPro.app [--binary /absolute/path/heritage-foxpro]" >&2
    exit 2
}

fail() {
    echo "$1" >&2
    exit 1
}

case ${1-} in
    /*.app) output=$1 ;;
    *) usage ;;
esac
shift

binary=
if [ "$#" -ne 0 ]; then
    [ "$#" -eq 2 ] && [ "$1" = "--binary" ] || usage
    case $2 in
        /*) binary=$2 ;;
        *) usage ;;
    esac
fi

[ "$(uname -s)" = Darwin ] || fail "Building the macOS app requires macOS."
source_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
repo_dir=$(CDPATH= cd -- "$source_dir/../.." && pwd -P)
output_parent=$(CDPATH= cd -- "$(dirname -- "$output")" && pwd -P)
app_name=$(basename -- "$output")
output="$output_parent/$app_name"

case "$output" in
    "$repo_dir"/*) fail "Choose an output path outside the repository." ;;
esac
[ ! -e "$output" ] && [ ! -L "$output" ] || fail "The output already exists: $output"

if [ -z "$binary" ]; then
    (
        cd -- "$repo_dir"
        cargo build --release --locked --bin heritage-foxpro --target-dir "$repo_dir/target"
    )
    binary="$repo_dir/target/release/heritage-foxpro"
fi
[ -f "$binary" ] && [ -x "$binary" ] || fail "Executable not found: $binary"

stage=$(mktemp -d "$output_parent/.heritage-foxpro.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
trap 'exit 1' HUP INT TERM
app="$stage/$app_name"
macos="$app/Contents/MacOS"
resources="$app/Contents/Resources"
mkdir -p -- "$macos" "$resources"
cp -- "$source_dir/Info.plist" "$app/Contents/Info.plist"
install -m 755 -- "$binary" "$macos/heritage-foxpro"

iconset="$stage/AppIcon.iconset"
mkdir -- "$iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$source_dir/AppIcon.png" \
        --out "$iconset/icon_${size}x${size}.png" >/dev/null
    doubled=$((size * 2))
    sips -z "$doubled" "$doubled" "$source_dir/AppIcon.png" \
        --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$resources/AppIcon.icns"

target="$(uname -m)-apple-macos12.0"
xcrun swiftc -O -parse-as-library -target "$target" "$source_dir/main.swift" -o "$macos/HeritageFoxPro"
codesign --force --sign - "$macos/heritage-foxpro"
codesign --force --sign - "$app"
mv -n -- "$app" "$output_parent"
[ ! -e "$app" ] || fail "The output already exists: $output"
printf '%s\n' "$output"
