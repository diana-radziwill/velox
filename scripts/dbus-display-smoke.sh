#!/usr/bin/env bash
# Изолированный QEMU TCG с временным тестовым диском, без сети, KVM и пользовательских ВМ.
set -euo pipefail

root="$(cd -- "$(dirname -- "$0")/.." && pwd)"
binary="$root/apps/velox-desktop/target/debug/examples/dbus_probe"

if [[ "${1:-}" != "--private" ]]; then
    cd "$root"
    CARGO_TARGET_DIR="$root/apps/velox-desktop/target" cargo build --locked \
        --manifest-path apps/velox-desktop/Cargo.toml --example dbus_probe
    exec dbus-run-session -- bash "$root/scripts/dbus-display-smoke.sh" --private "${1:-}"
fi

if ! qemu-system-x86_64 -display help | grep -qw dbus; then
    echo "QEMU D-Bus display backend unavailable" >&2
    exit 1
fi

qemu-system-x86_64 --version
tmp="$(mktemp -d)"
pid=""
cleanup() {
    if [[ -n "$pid" ]]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    rm -rf -- "$tmp"
}
trap cleanup EXIT

# GNU binutils: тестовый boot sector, без скачивания гостевой ОС.
as --32 -o "$tmp/pattern.o" "$root/scripts/dbus-vga-pattern.S"
ld -m elf_i386 -Ttext 0x7c00 --oformat binary \
    -o "$tmp/pattern.img" "$tmp/pattern.o"
test "$(wc -c < "$tmp/pattern.img")" -eq 512
truncate -s 1M "$tmp/pattern.img"

qemu-system-x86_64 -machine q35 -accel tcg -m 128 -smp 1 \
    -nodefaults -device VGA -nic none -no-reboot \
    -drive "file=$tmp/pattern.img,format=raw,if=none,id=pattern,readonly=on" \
    -device virtio-blk-pci,drive=pattern,bootindex=1 \
    -display dbus,gl=off -monitor none -serial none &
pid=$!
if [[ -n "${2:-}" ]]; then
    timeout 45s "$binary" --pattern "$2"
else
    timeout 45s "$binary" --pattern
fi
