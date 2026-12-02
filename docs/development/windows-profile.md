# Экспериментальный Windows-гость на Linux

Windows 11 — основная гостевая ОС Velox. **Windows как хост не поддерживается.** Команды ниже предназначены для Arch Linux/Omarchy. Официальная установка Windows 11 требует TPM 2.0, Secure Boot и поддерживаемую аппаратную конфигурацию; Velox пока не автоматизировал их настройку.

## Подготовка носителей

Установи необходимые инструменты:

```bash
sudo pacman -S --needed qemu-desktop qemu-img edk2-ovmf swtpm
cargo run -p velox-cli -- host-check
```

Создание диска и персональной копии UEFI NVRAM:

```bash
mkdir -p "$HOME/VMs/Windows11"
cargo run -p velox-cli -- disk-create qemu-img "$HOME/VMs/Windows11/system.qcow2" 80
cargo run -p velox-cli -- uefi-vars-init /usr/share/edk2/x64/OVMF_VARS.4m.fd "$HOME/VMs/Windows11/OVMF_VARS.fd"
```

Проверь действительные пути через `pacman -Ql edk2-ovmf`. CODE и VARS должны принадлежать одной совместимой сборке. Команды не перезаписывают существующие файлы.

## Запуск тестового гостя с KVM

```bash
cargo run -p velox-cli -- windows-boot \
  qemu-system-x86_64 \
  "$HOME/VMs/Windows11/system.qcow2" \
  "$HOME/Downloads/Windows11.iso" \
  /usr/share/edk2/x64/OVMF_CODE.4m.fd \
  "$HOME/VMs/Windows11/OVMF_VARS.fd" \
  --memory-mib 6144
```

Укажи реальный ISO Windows. Velox выбирает `-accel kvm` и `-cpu host` на Linux; для диагностики можно явно указать `--tcg`, но он значительно медленнее. Настройка гостевой RAM возможна в диапазоне от 4096 до 65536 МиБ.

Экспериментальный CLI остаётся владельцем QEMU-процесса и при закрытии может завершить его принудительно. Не используй важные виртуальные диски.

## TPM и Secure Boot

`windows-secure-plan` создаёт параметры QEMU для внешнего `swtpm` через Unix socket, но не запускает эмулятор TPM и не проверяет прошивку или ключи Secure Boot. На Arch прошивки OVMF могут поставляться без зарегистрированных ключей Microsoft. Нельзя считать такой план готовой установкой Windows 11.

## Следующие задачи

Автоматическое обнаружение и согласование OVMF, управление `swtpm`, правильное завершение гостя, приватный QMP Unix Socket, интеграция с Wayland/Hyprland и GPUI.
