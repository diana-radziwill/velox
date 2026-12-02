# Первый Velox Desktop на GPUI

## Цель

Перенести управление уже работающим `velox-daemon` в нативное Linux-приложение на GPUI. Приоритет — Wayland/Hyprland. X11 сохранён для совместимости.

## Структура

- `apps/velox-desktop/src/main.rs`: корневая GPUI view, список виртуальных машин, выделение строки и управляющие кнопки.
- `apps/velox-desktop/src/ipc.rs`: отдельный клиент JSON IPC (v1), не зависящий от GPUI.
- `apps/velox-desktop/Cargo.toml`: версия GPUI 0.2.2, Wayland + X11; отдельный Cargo workspace до стабилизации зависимостей. Для совместимости с новым libc закреплён проверенный фикс xattr по commit SHA.

## Установка на Omarchy

```bash
sudo pacman -S --needed base-devel pkgconf fontconfig libxkbcommon wayland vulkan-icd-loader virt-viewer
systemctl --user status velox-daemon
cargo run --manifest-path apps/velox-desktop/Cargo.toml
```

Для отдельной проверки:

```bash
cargo fmt --manifest-path apps/velox-desktop/Cargo.toml -- --check
cargo check --manifest-path apps/velox-desktop/Cargo.toml
cargo test --manifest-path apps/velox-desktop/Cargo.toml
```

Команда `cargo run -p velox-desktop` из корня пока **не поддерживается**: GUI намеренно не входит в основной Cargo workspace и не изменяет его Cargo.lock. Эта изоляция временная; код Desktop проверяется отдельным workflow GPUI Desktop (experimental), где прошли rustfmt, cargo check и cargo test на Linux. Запуск настоящего окна на Omarchy/Hyprland необходимо проверить вручную.

## Действия

1. **Обновить** — перечитать `list` и `vm-status` из демона.
2. **Выбор ВМ** — показать текущее состояние, vCPU и выделенную RAM.
3. **Запустить** — `vm-start`, QEMU создаётся на паузе (`prelaunch`).
4. **Пауза** / **Продолжить** — `vm-pause` / `vm-resume` через демон.
5. **Выключить** — штатный ACPI `vm-shutdown`.
6. **Принудительно выключить** — опасный `vm-force-stop` только после второго нажатия с явным предупреждением; доступна отмена. Подтверждение сбрасывается при выборе другой ВМ, обновлении статуса остановленной ВМ и потере связи с демоном.
7. **Открыть экран Windows** — получить `vm-viewer` и открыть `remote-viewer` через SPICE Unix socket. Закрытие окна не останавливает гостя.

## Текущие ограничения

Клиент выполняет короткие синхронные запросы (timeout 2 секунды), поэтому может временно задерживать GUI при недоступности демона. Не вызывается polling без необходимости; автоматическое обновление, многопоточность и раздельная обработка событий будут добавлены позже. Экран Windows отображается пока во внешнем SPICE Viewer. Код UI компилируется в отдельной Linux CI, но реальное отображение окна на Omarchy и связь с активным демоном необходимо проверить вручную.

### Дальнейшие задачи

- Вынести IPC в общую библиотеку `velox-client` и сделать фоновые запросы с ограниченной очередью.
- Подключить события состояния демона и автоматическое обновление.
- Перейти на собственный GPUI экран с отделённым видеотранспортом (SPICE сейчас, low-latency транспорт позже).
- Добавить полноценный мастер установки Windows, управление носителями и графические настройки.

## Предупреждения во время сборки и запуска

- `proc-macro-error2 v2.0.1` — предупреждение компилятора о **будущей** несовместимости транзитивной зависимости GPUI. В настоящий момент это не ошибка сборки Velox; точный отчёт можно посмотреть через `cargo report future-incompatibilities --id 1` в workspace Desktop. Не отключаем эти предупреждения: при обновлении GPUI необходимо проверить совместимость снова.
- `GSpice-WARNING: no automount-inhibiting implementation available` появляется из стороннего `remote-viewer`, а не из GPUI или Velox IPC. Оно означает отсутствие доступного GSpice механизма предотвращения автоматического монтирования устройств в этой сессии, не проблему декодирования кадров. Пока не добавляем неподтверждённые системные права или обходные решения.
