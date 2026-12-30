#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Run from the repository root. No USB, Bluetooth or hardware access.
set -eu
case "$#:${1:-}" in
    1:build|1:check|3:pack) ;;
    *) echo "usage: $0 build | check | pack GP-180.bin OUTPUT.bin" >&2; exit 2 ;;
esac
# Cargo's default revision discovery watches .git/HEAD. A worktree can
# instead have a .git file, and a branch tip can advance without changing HEAD.
if [ -z "${OPENGP150_GIT_HASH:-}" ]; then
    if [ -e .git ]; then
        OPENGP150_GIT_HASH=$(git rev-parse --short=8 HEAD)
    else
        OPENGP150_GIT_HASH=00000000
    fi
    export OPENGP150_GIT_HASH
fi
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
fw=crates/opengp180-fw
target=thumbv7em-none-eabihf
release="$CARGO_TARGET_DIR/$target/release"
out="$CARGO_TARGET_DIR/gp180"
pack="$CARGO_TARGET_DIR/release/gp180-pack"
python="${PYTHON:-python3}"
mkdir -p "$out"
cargo build --release --locked --target "$target" --manifest-path "$fw/Cargo.toml"
cargo build --release --locked --manifest-path tools/gp180-pack/Cargo.toml
"$pack" --check-elf "$release/opengp180-fw"
elf="$out/OpenGP180.elf"
cp "$release/opengp180-fw" "$elf"
echo "$elf"
case "$1" in
    build) exit 0 ;;
    pack)
        "$pack" "$2" "$elf" "$3"
        "$pack" --check "$2" "$elf" "$3"
        exit 0 ;;
esac

unset OPENGP_STOCK_DIR
cargo build --release --locked --target "$target" -p opengp150-fw
test -s "$release/opengp150-fw"
if "$pack" --check-elf "$release/opengp150-fw" 2>"$out/rejected-gp150.log"; then
    echo "GP-180 packer accepted GP-150 firmware" >&2
    exit 1
fi
echo "PASS GP-150 ELF rejected by GP-180 packer"
cargo test --release --locked -p opengp150-core
cargo test --release --locked -p opengp150-core --features gp180-board
cargo test --release --locked --manifest-path "$fw/Cargo.toml"
cargo test --release --locked --manifest-path tools/gp180-pack/Cargo.toml
if [ -n "${GP150_REFERENCE:-}" ]; then
    "$python" -B "$fw/emulator/check_gp150_lcd.py" "$GP150_REFERENCE"
fi
tmp=$(mktemp -d "$out/verify.XXXXXXXX")
trap 'if [ -f "$tmp/app.raw" ]; then unlink "$tmp/app.raw"; fi; rmdir "$tmp"' EXIT
"$pack" --app "$elf" "$tmp/app.raw"
"$python" -B "$fw/emulator/verify.py" "$elf" "$tmp/app.raw" --lcd-dir "$out/lcd"
"$python" -B "$fw/emulator/bank.py" "$elf" "$tmp/app.raw"
"$python" -B "$fw/emulator/suite.py" "$elf" "$tmp/app.raw"
"$python" -B "$fw/emulator/library.py" "$elf" "$tmp/app.raw"
"$python" -B "$fw/emulator/midi_assignments.py" "$elf" "$tmp/app.raw"
"$python" -B "$fw/emulator/battery.py" "$elf" "$tmp/app.raw"
"$python" -B "$fw/emulator/mute.py" "$elf" "$tmp/app.raw"
"$python" -B "$fw/emulator/trs.py" "$elf"
"$python" -B "$fw/emulator/trs_controls.py" "$elf"
"$python" -B "$fw/emulator/autosave.py" "$elf" "$tmp/app.raw"
