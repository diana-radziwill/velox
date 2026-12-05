# Проверка Guest Agent v0.1

1. Штатно выключить Windows перед обновлением демона. Перезапуск демона
   завершает принадлежащие ему процессы QEMU.
2. Из корня репозитория:

```bash
git pull --ff-only origin main
cargo install --path apps/velox-daemon --locked
systemctl --user restart velox-daemon
cargo run --manifest-path apps/velox-desktop/Cargo.toml
```

3. Запустить существующую Windows. Для порта требуется vioser из
   официального VirtIO Windows driver ISO. Скачать stable ISO из
   https://github.com/virtio-win/virtio-win-pkg-scripts/blob/master/README.md ,
   смонтировать его в Windows, установить подписанный драйвер
   vioserial/w11/amd64 через диспетчер устройств или pnputil. Не отключать
   Secure Boot и проверку подписей. Драйвер нужен только если ещё не установлен.
4. На Linux скачать артефакт velox-guest-tools-iso из GitHub Actions (Rust CI),
   распаковать ISO. В выключенной ВМ через отдельный раздел CD/DVD выбрать
   этот ISO, запустить Windows и скопировать velox-guest-agent.exe с привода
   на диск Windows, затем запустить в PowerShell. Если драйвер уже есть,
   не нужно сначала подключать VirtIO ISO. Если архив агента уже скачан,
   можно создать единый ISO скриптом ниже. Если драйвер ограничивает доступ к
   порту, запускать диагностический агент с повышением прав в Windows.
   Не запускать вторую копию одновременно. Консоль должна оставаться открыта.
5. На Linux:

```bash
cargo run -p velox-cli -- vm-list
read -r -p "ID Windows VM: " VM_ID
cargo run -p velox-cli -- vm-guest-status "$VM_ID"
```

Ожидается status=connected, protocol=1, agent_version=0.1.0 и rtt_ms.
Без агента status=waiting; без запущенной сессии offline.
Закрыть агент, проверить waiting, снова открыть и проверить connected.
Системная служба, Clipboard, Layout Sync и Display Sync ещё не включены.

## ISO из скачанного ZIP

На Linux нужны unzip и xorriso (Arch: sudo pacman -S --needed unzip libisoburn).
Из корня репозитория:

```bash
bash scripts/make-guest-tools-iso.sh /absolute/path/agent.zip /absolute/path/velox-tools.iso
```

Необязательный третий аргумент — путь к официальному virtio-win.iso.
При его указании скрипт копирует только каталог vioserial/w11/amd64
в ISO Guest Tools, чтобы установить драйвер и запустить агент с одного
носителя. Никаких драйверов скрипт сам не скачивает и не устанавливает.

После установки можно извлечь ISO в разделе CD/DVD выключенной ВМ.
Secure Boot и обе UEFI NVRAM сохраняются. ISO меняется только при остановленной
ВМ; горячая смена носителя через QMP пока не реализована.
