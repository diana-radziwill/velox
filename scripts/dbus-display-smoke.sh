#!/usr/bin/env bash
# Изолированный QEMU TCG без дисков, сети, KVM, демона и пользовательских ВМ.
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
qemu-system-x86_64 -machine q35 -accel tcg -m 128 -smp 1 \
    -nodefaults -device VGA -nic none -no-reboot \
    -display dbus,gl=off -monitor none -serial none &
pid=$!
cleanup() {
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
}
trap cleanup EXIT
if [[ -n "${2:-}" ]]; then
    timeout 40s "$binary" "$2"
else
    timeout 40s "$binary"
fi
