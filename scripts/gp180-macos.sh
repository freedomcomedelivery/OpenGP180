#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Package the R5 Mac tools with an existing official R5 release BIN.
# Run at the repository root after building the two desktop binaries.
set -eu
test "$(uname -sm)" = "Darwin arm64"
test "$#" = 2 || { echo "usage: $0 OpenGP180-R5.bin OUTDIR" >&2; exit 2; }
digest=02a6c9e05f8e776ef58d615467b340c9bdfb1ca72c41d14c21edc05cbaa8ee38
target="${CARGO_TARGET_DIR:-$PWD/target}/release"
name=OpenGP180-R5
zipfile="$name-macOS-arm64.zip"
mkdir -p "$2"
out=$(cd "$2" && pwd)
test ! -e "$out/$zipfile" || { echo "choose a new output path" >&2; exit 1; }
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT
root="$temp/$name"
app="$root/OpenGP180 Suite.app"
export COPYFILE_DISABLE=1
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target/gp150-suite" "$app/Contents/MacOS/"
cp scripts/gp180-macos.plist "$app/Contents/Info.plist"
cp assets/AppIcon.icns "$app/Contents/Resources/"
cp "$1" "$root/$name.bin"
cp "$target/gp180-update" LICENSE CREDITS.md "$root/"
for doc in INSTALL INSTALL.ru; do
    sed -e 's|](INSTALL|](https://github.com/freedomcomedelivery/OpenGP180/blob/gp180-r5/docs/gp180/INSTALL|g' \
        -e 's|](PLAY.md)|](https://github.com/freedomcomedelivery/OpenGP180/blob/gp180-r5/docs/gp180/PLAY.md)|g' \
        -e 's|](../GP180.ru.md)|](https://github.com/freedomcomedelivery/OpenGP180/blob/gp180-r5/docs/GP180.ru.md)|g' \
        "docs/gp180/$doc.md" > "$root/$doc.md"
done
for exe in "$app/Contents/MacOS/gp150-suite" "$root/gp180-update"; do
    lipo -verify_arch arm64 "$exe"
    if LC_ALL=C grep -aq /Users/ "$exe"; then
        echo "Rebuild with --remap-path-prefix before packaging" >&2
        exit 1
    fi
done
codesign --force --sign - "$app"
codesign --force --sign - "$root/gp180-update"
codesign --verify --strict "$app"
codesign --verify --strict "$root/gp180-update"
"$root/gp180-update" --dry-run "$root/$name.bin" --sha256 "$digest"
(cd "$temp" && zip -Xqr "$out/$zipfile" "$name")
