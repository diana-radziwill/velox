#!/usr/bin/env bash
# Создаёт read-only ISO с диагностическим агентом из артефакта GitHub.
set -euo pipefail

if (( $# < 2 || $# > 3 )); then
    echo "Usage: $0 agent.zip output.iso [virtio-win.iso]" >&2
    exit 2
fi
command -v unzip >/dev/null
command -v xorriso >/dev/null
archive="$(realpath -e -- "$1")"
output="$(realpath -m -- "$2")"
if [[ ! -f "$archive" || -e "$output" || -L "$output" ]]; then
    echo "Archive must exist and output must not exist" >&2
    exit 1
fi
stage="$(mktemp -d)"
trap 'rm -rf -- "$stage"' EXIT
mkdir "$stage/files"
unzip -p "$archive" velox-guest-agent.exe > "$stage/files/velox-guest-agent.exe"
test -s "$stage/files/velox-guest-agent.exe"
unzip -p "$archive" velox-session-agent.exe > "$stage/files/velox-session-agent.exe"
test -s "$stage/files/velox-session-agent.exe"
script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cp "$script_dir/../apps/velox-guest-agent/"{guest-tools.ps1,diagnostics.ps1,Install.cmd,Diagnostics.cmd} "$stage/files/"
if (( $# == 3 )); then
    driver="$(realpath -e -- "$3")"
    xorriso -osirrox on -indev "$driver" \
        -extract /vioserial/w11/amd64 "$stage/files/vioserial"
fi
xorriso -as mkisofs -J -R -V VELOX_TOOLS -o "$stage/tools.iso" "$stage/files"
# Не перезаписываем существующий образ даже при конкурентном запуске.
(set -o noclobber; cat "$stage/tools.iso" > "$output")
printf 'Guest Tools ISO: %s\n' "$output"
