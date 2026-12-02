# Разработка Velox на Omarchy (Arch Linux)

## Установка зависимостей

На Omarchy используется Arch Linux. Для разработки нужны Rust stable, C toolchain, QEMU, qemu-img и OVMF; swtpm понадобится для будущего полноценного Windows 11 профиля.

```bash
sudo pacman -S --needed rustup base-devel qemu-desktop qemu-img edk2-ovmf swtpm
rustup default stable
```

Проверь, что используемый rustc/cargo получены из одного toolchain. Если Rust уже установлен другим способом, не устанавливай второй без необходимости.

## Проверка аппаратного ускорения

```bash
ls -l /dev/kvm
id
lsmod | grep -E '^kvm'
qemu-system-x86_64 --version
cargo run -p velox-cli -- host-check
cargo run -p velox-cli -- kvm-smoke qemu-system-x86_64
```

`host-check` пробует открыть /dev/kvm на чтение и запись; если получено Permission denied, проверь права устройства и группы текущего пользователя. Не меняй права через `chmod 666 /dev/kvm`. Если /dev/kvm отсутствует, проверь включение VT-x/AMD-V в UEFI/BIOS и загруженные модули ядра.

## Экспериментальный запуск

```bash
cargo run -p velox-cli -- qemu-smoke qemu-system-x86_64
```

Обычный `qemu-smoke` использует TCG, а `kvm-smoke` проверяет реальный KVM с `-accel kvm`. Оба используют приватный QMP Unix socket вместо TCP. Для реального Windows-гостя `windows-boot` на Linux использует KVM по умолчанию.

Пример подготовки носителей:

```bash
mkdir -p "$HOME/VMs/Windows11"
cargo run -p velox-cli -- disk-create qemu-img "$HOME/VMs/Windows11/system.qcow2" 80
cargo run -p velox-cli -- uefi-vars-init /usr/share/edk2/x64/OVMF_VARS.4m.fd "$HOME/VMs/Windows11/OVMF_VARS.fd"
```

Пути к прошивкам могут отличаться по версии пакета. Используйте `pacman -Ql edk2-ovmf` и пару CODE/VARS одной сборки; не перезаписывайте уже созданную NVRAM.

```bash
cargo run -p velox-cli -- windows-boot \
  qemu-system-x86_64 \
  "$HOME/VMs/Windows11/system.qcow2" \
  "$HOME/Downloads/Windows11.iso" \
  /usr/share/edk2/x64/OVMF_CODE.4m.fd \
  "$HOME/VMs/Windows11/OVMF_VARS.fd" \
  --memory-mib 6144
```

ISO-путь — пример. Подготовленный в CLI Windows профиль всё ещё не имеет автоматического TPM 2.0 и Secure Boot; официальная установка Windows 11 может отказать. Не используйте его для важных данных.

## CI

GitHub Actions запускает fmt, check, clippy и tests **только на Ubuntu**. Поскольку там не гарантирован /dev/kvm, тесты проверяют обработку статусов и протокол, а не реальный запуск Windows или GPU.
