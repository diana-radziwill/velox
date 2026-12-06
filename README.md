# Velox

**Velox — менеджер виртуальных машин и платформа интеграции Windows в Linux.**

Проект написан на Rust и использует QEMU/KVM и нативный интерфейс GPUI.
Основная цель — не просто запускать Windows в виртуальной машине, а постепенно
сделать её приложения частью рабочего окружения Linux.

**Linux · Wayland / Hyprland · Rust · GPUI · QEMU/KVM · GPL-3.0-or-later**

> **Статус проекта:** ранняя рабочая версия (0.1.0), активная разработка.
> Установка и запуск Windows 11, встроенный Viewer, физический ввод и базовое
> соединение Guest Agent уже проверены на Omarchy. Coherence, полноценная
> гостевая интеграция и аппаратное ускорение графики пока в разработке.
> Не рекомендуется использовать Velox как единственное хранилище важных данных.

## Возможности

| Подсистема | Текущее состояние |
|---|---|
| Виртуализация | QEMU/KVM, Windows 11 x86-64, пользовательский демон Linux |
| Управление ВМ | Создание и удаление конфигураций, CPU/RAM, запуск, пауза, продолжение, штатная и аварийная остановка |
| Хранилище | QCOW2, индивидуальная UEFI NVRAM, постоянные аппаратные идентификаторы |
| CD/DVD | Независимое подключение и извлечение ISO выключенной ВМ, выбор известных образов |
| Безопасность | Управляемый swtpm 2.0 и подготовка Secure Boot OVMF — экспериментально; полная проверка внутри гостя остаётся задачей |
| Desktop | Компактный тёмный GPUI-интерфейс, список ВМ, Overview, Viewer, Settings, Diagnostics |
| Viewer | Встроенный локальный RFB, BGRA-кадры без PNG-кодирования, сохранение пропорций и диагностика |
| Ввод | Физические scancode Wayland, захват системных сочетаний, мышь, колесо и боковые кнопки |
| Guest Agent | VGP v1 через VirtIO Serial, Hello/Ping/Pong, статус и RTT, повторные попытки подключения |
| Guest Tools | Кросс-сборка Windows-агента и ISO в GitHub Actions |

Хост — **только Linux**. Основная тестовая среда — Arch Linux / Omarchy / Hyprland.
X11 имеет ограниченный резервный путь ввода и не является основной проверенной
средой. Windows поддерживается как гостевая ОС. TCG используется для диагностики,
не как основной режим виртуализации.

## Velox Desktop

Интерфейс построен вокруг компактной панели команд и единой рабочей области.

```text
┌───────────────────────────────────────────────────────────────┐
│ VELOX / VMs                                       Linux · KVM │
├───────────────────────────────────────────────────────────────┤
│ create  start/stop  pause/resume  force stop  iso ▾  viewer   │
├───────────────┬───────────────────────────────────────────────┤
│ Windows 11    │ overview  viewer  settings  diagnostics       │
│ Windows 11 #2 ├───────────────────────────────────────────────┤
│               │                                               │
│               │       Экран Windows / настройки / обзор      │
│               │                                               │
├───────────────┴───────────────────────────────────────────────┤
│ Последняя операция                         Состояние ввода   │
└───────────────────────────────────────────────────────────────┘
```

- **Overview:** состояние ВМ, ресурсы, носители, безопасность и Guest Agent.
- **Viewer:** экран Windows непосредственно в главном окне. При наведении
  на изображение активного Viewer ввод передаётся гостю; при выходе из области
  или потере фокуса захват освобождается. Полный захват хоткеев зависит от
  подтверждения Wayland compositor.
- **Settings:** независимые настройки ресурсов, диска, UEFI, TPM и Secure Boot.
- **Diagnostics:** проверка готовности Windows, ошибки и резервный GPUI/SPICE Viewer.

Кнопки меняют действие и семантический цвет в зависимости от состояния ВМ.
Стиль: JetBrains Mono, основной фон `#181818`, прозрачные кнопки с тонкими
цветными рамками. Подробности и обязательные правила — в
[документации Desktop UI](docs/development/desktop-ui.md) и
[UI_STANDARDS.md](UI_STANDARDS.md).

## Быстрый старт

### 1. Зависимости (Arch Linux / Omarchy)

```bash
sudo pacman -S --needed rustup base-devel pkgconf git \
  qemu-desktop qemu-img edk2-ovmf swtpm \
  fontconfig libxkbcommon wayland vulkan-icd-loader ttf-jetbrains-mono

rustup default stable
```

Если Rust уже установлен, не устанавливайте второй toolchain.
Для GPUI требуется Rust не ниже 1.90. Для резервного SPICE Viewer нужен
`virt-viewer`, для подготовки Secure Boot — утилита `virt-fw-vars` из
`virt-firmware`. Наличие совместимой прошивки и необходимых инструментов
проверяется отдельно.

```bash
git clone https://github.com/diana-radziwill/velox.git
cd velox

cargo run -p velox-cli -- host-check
cargo run -p velox-cli -- kvm-smoke "$(command -v qemu-system-x86_64)"
```

При отсутствии доступа к `/dev/kvm` проверьте настройки виртуализации UEFI/BIOS,
модули ядра и права текущего пользователя. Не запускайте Velox от root и
не ослабляйте права устройства для всех пользователей.

### 2. Установка пользовательского демона

```bash
cargo install --path apps/velox-daemon --locked
mkdir -p ~/.config/systemd/user
cp packaging/systemd/velox-daemon.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now velox-daemon.service

cargo run -p velox-cli -- daemon-ping
```

### 3. Запуск Desktop

```bash
cargo run --manifest-path apps/velox-desktop/Cargo.toml
```

Создайте ВМ через `create`, выберите CPU/RAM и настройте диск, UEFI и
установочный ISO через `settings`. Можно создать QCOW2 и персональную NVRAM
из интерфейса либо выбрать существующие файлы. OVMF_CODE и шаблон VARS должны
принадлежать совместимой сборке; не перезаписывайте уже используемую NVRAM.

Проверьте настройки безопасности и готовность ВМ через Diagnostics. Запустите
ВМ кнопкой `start`. Если начальное состояние — `prelaunch`, дождитесь
появления Viewer и нажмите `resume`, чтобы начать выполнение гостя.
После установки ISO можно извлечь через `iso` → `none / eject` при
выключенной ВМ, не меняя диск, TPM или UEFI.

### Обновление

Для изменений только Desktop:

```bash
git pull --ff-only origin main
cargo run --manifest-path apps/velox-desktop/Cargo.toml
```

Если изменился демон или QEMU backend, **сначала штатно выключите все ВМ**,
дождитесь состояния `stopped` и закройте Desktop. Затем:

```bash
git pull --ff-only origin main
cargo install --path apps/velox-daemon --locked
systemctl --user restart velox-daemon
cargo run --manifest-path apps/velox-desktop/Cargo.toml
```

> Закрытие Desktop или Viewer не завершает Windows. Остановка или перезапуск
> демона могут завершить его дочерние QEMU-процессы; восстановление работающих
> сессий после перезапуска пока не реализовано. Force stop — аварийная операция
> с риском потери данных, а не обычный способ выключения.

## Velox Guest Agent

Guest Agent — независимый управляющий канал между Linux и Windows, не
требующий сетевого подключения гостя. Использует собственный протокол VGP
и именованный порт `org.velox.guest_agent.0` поверх VirtIO Serial.

Консольный режим сохранён; реальный handshake и heartbeat подтверждены на
Windows 11 / Omarchy. Добавлен экспериментальный режим системной службы SCM
и PowerShell-установщик в Guest Tools ISO (см. инструкцию ниже). Работа под
LocalService возвращал отказ в доступе к vioser; транспорт переведён на
LocalSystem, подключение подтверждено на Windows 11. Автозапуск после reboot
ещё проверить. Экспериментальный Session Agent запускается при входе пользователя,
отправляет локальный heartbeat через Named Pipe; хост показывает состояние и ID
консольной сессии. Текстовый Clipboard, точный Dynamic Display и экспериментальный автоматический Language Sync US/RU подтверждены на Windows 11 / Omarchy.

Для проверки:

1. Установите подписанный драйвер VirtIO Serial (vioser) из официального
   VirtIO Windows ISO, если он ещё отсутствует.
2. Скачайте артефакт `velox-guest-tools-iso` из успешного [Rust CI](https://github.com/diana-radziwill/velox/actions/workflows/ci.yml).
   Распакуйте ISO на Linux и подключите его через меню `iso` выключенной ВМ.
3. Запустите Windows, скопируйте `velox-guest-agent.exe` с виртуального
   DVD и запустите его. Консоль пока должна оставаться открытой.
4. Проверьте состояние в Overview / Diagnostics либо через CLI.

```bash
cargo run -p velox-cli -- vm-list
cargo run -p velox-cli -- vm-guest-status windows-1
```

Замените `windows-1` на ID своей ВМ. Пример успешного ответа:

```json
{"agent_version":"0.1.0","protocol":1,"rtt_ms":0,"status":"connected"}
```

Готовый Guest Tools ISO содержит агент, но не включает драйвер vioser.
Для объединения агента и официального драйвера в один ISO есть скрипт
`scripts/make-guest-tools-iso.sh`. Подробнее —
[инструкция Guest Agent](docs/development/guest-agent.md).

## Архитектура

```text
Linux host
  velox-desktop (GPUI) ──┐
  velox-cli ─────────────┴── Unix IPC ── velox-daemon
                                          ├── registry / supervisor
                                          ├── QMP ── QEMU/KVM
                                          └── VGP ── VirtIO Serial ── Guest Agent
  Native Viewer ── локальный RFB ─────────────── QEMU / Windows
  Боковые кнопки ── IPC / QMP ───────────────── QEMU / Windows
  SPICE Viewer (резерв) ── локальный SPICE ────── QEMU / Windows
```

Демон владеет процессами QEMU и сохраняет конфигурации в XDG state directory.
UI и CLI используют локальный Unix IPC. Сокеты управления и видеоканалов
разделены; гость не получает произвольного доступа к QMP, shell или файлам хоста.

```text
apps/
  velox-cli/           CLI и диагностика
  velox-daemon/        Реестр ВМ, supervisor, IPC, Guest Connection
  velox-desktop/       Нативный GPUI UI, Viewer и платформенный ввод
  velox-guest-agent/   Windows x64, VGP
crates/
  velox-domain/        Модели и состояния
  velox-config/        Валидация
  velox-core/          Логика виртуальных машин
  velox-protocol/      Платформонезависимый VGP codec
backends/
  velox-qemu/          QEMU, QMP, QCOW2, Windows-профиль
packaging/            systemd user service
scripts/              Вспомогательные инструменты
docs/                 Документация, ADR и дорожная карта
```

## Команды CLI

```bash
cargo run -p velox-cli -- daemon-ping
cargo run -p velox-cli -- vm-list
cargo run -p velox-cli -- vm-status windows-1
cargo run -p velox-cli -- vm-guest-status windows-1
```

Также доступны `vm-create`, `vm-start`, `vm-pause`, `vm-resume`,
`vm-shutdown`, `vm-force-stop` и `vm-view` (внешний SPICE).
Список команд: `cargo run -p velox-cli -- --help`.
Логи демона: `journalctl --user -u velox-daemon -n 50`.

## Дальнейшее развитие

- Guest Service и Session Agent: автозапуск, IPC Windows, жизненный цикл
  пользовательской сессии, установщик Guest Tools.
- Input Language Controller: двусторонняя синхронизация активной раскладки,
  полного списка, вариантов и порядка переключения по точным идентификаторам.
- Dynamic Display: фактическое разрешение Windows вслед за размером Viewer,
  поддерживаемые видеорежимы, DPI и сохранение пропорций.
- Общий буфер обмена, передача файлов, запуск приложений, звук и микрофон.
- Улучшение управления ВМ, восстановление сессий, горячая замена ISO,
  постоянная библиотека образов.
- Отдельный высокопроизводительный графический транспорт, исследование
  shared memory, vGPU и гостевых видеодрайверов.
- **Velox Coherence** — отдельные окна Windows-приложений непосредственно
  в рабочем окружении Linux без отображения всего рабочего стола гостя.

VGP/VirtIO Serial предназначен прежде всего для управления. Поток графических
кадров Coherence будет развиваться отдельно. Dynamic Display использует VGP
и Session Agent, а RFB подтверждает фактический размер кадра.

Полный план, подтверждённые возможности и критерии проверки —
[ROADMAP.md](docs/ROADMAP.md).

## Разработка и тесты

Основной workspace и GPUI Desktop проверяются отдельно.

```bash
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

cargo fmt --manifest-path apps/velox-desktop/Cargo.toml -- --check
cargo check --manifest-path apps/velox-desktop/Cargo.toml
cargo test --manifest-path apps/velox-desktop/Cargo.toml
```

GitHub Actions: Linux Rust CI, отдельный Desktop CI и кросс-сборка
Windows x64 Guest Agent с упаковкой Guest Tools ISO. Успешный CI не заменяет
проверку реальной Windows, KVM, Wayland и Secure Boot.

Правила и документация:

- [Дорожная карта](docs/ROADMAP.md)
- [Архитектурные решения (ADR)](docs/decisions/)
- [Guest Integration / VGP](docs/decisions/0008-guest-integration-vgp.md)
- [Независимый CD/DVD](docs/decisions/0009-independent-optical-media.md)
- [Desktop UI](docs/development/desktop-ui.md)
- [Guest Agent](docs/development/guest-agent.md)
- [Стандарты интерфейса](UI_STANDARDS.md)
- [Стандарты кодирования](CODING_STANDARDS.md)
- [Правила для участников и агентов](AGENTS.md)

## Лицензия

GPL-3.0-or-later.

### Экспериментальный Clipboard

`sudo pacman -S --needed wl-clipboard` — для Wayland. После обновления Guest
Tools в Windows включите `enable clipboard` в Settings / Integration.
Передаётся новый непустой Unicode-текст до 8 KiB, без файлов/изображений.
Обмен временный и выключен по умолчанию; необходимо проверить на реальной ВМ.

### Экспериментальный Dynamic Display

После обновления Guest Tools (+display1) в Viewer доступны fit, dynamic, pixel, fixed и fullscreen. Dynamic сначала запрашивает точный режим у основного VirtIO GPU через D3DKMT/CCD, затем выбирает ближайший перечисленный режим при отказе. Fixed требует точный размер. Произвольный 1200×700 подтверждён внешней утилитой viogpures; нативный путь без повышения прав подтверждён пользователем на 1094×654 и 1474×650. DPI не изменяется.

Экспериментальный выбор видео выключенной ВМ: `cargo run -p velox-cli -- vm-video-set windows-1 virtio` (VirtIO GPU 2D с совместимым драйвером viogpudo) или `std` для возврата к VGA. По умолчанию std; требуется практическая проверка.

### Настройки графики

В Settings / Graphics отображается модель GPU и можно выбрать Standard VGA
или VirtIO GPU для выключенной ВМ. До переключения на VirtIO установите
подписанный viogpudo. VirtIO 2D не ускоряет гостевой DirectX. GPUI отображает
BGRA-кадры через свой графический backend хоста. Raw-прямоугольники читаются
непосредственно в CPU framebuffer; диагностические интервалы показывают
p50/p95/p99 очереди, p95 клонирования, Rx/clone и замены кадров. Это не GPU-present.
См. [аудит графики](docs/development/graphics-pipeline.md).
Viewer запоминает режим и Fixed preset отдельно для каждой ВМ в
`$XDG_CONFIG_HOME/velox/viewer` (обычно `~/.config/velox/viewer`).
Fixed открывает список пресетов, Dynamic использует debounce 350 мс.

### Language Sync (исследовательский этап)

Guest Tools с `+layout1` передают HKL активного окна и загруженных раскладок
Windows. Проверка: `cargo run -p velox-cli -- vm-guest-status windows-1`.
Автоматический двусторонний US/RU sync, включая переключение через индикатор Windows и быстрый выход из Viewer, подтверждён пользователем. Другие раскладки и варианты не проверены.

Экспериментальный Language Sync включается запуском Desktop с
`VELOX_LAYOUT_KEYBOARD=<имя из hyprctl -j devices>`. Поддерживаются стандартные
US/RU, подтверждённый Wayland capture и Guest Tools +layout2. Без переменной
функция выключена; пользовательская конфигурация Hyprland не изменяется.

### Событийная доставка видео (эксперимент)

Viewer получает последние RFB-кадры через однопозиционный async mailbox без
16-мс опроса видео. Таймер ввода и Dynamic Display сохранён. Полное CPU clone
и GPU atlas upload остаются; требуется проверка задержек на реальном Viewer.

### Гостевой сон Windows

Для QMP `suspended` Desktop показывает `Спит` и кнопку `wake`. Новый демон
обрабатывает `vm-resume` через `system_wakeup`, а обычную паузу через `cont`.
Проверить реальное пробуждение отдельно; старый демон нельзя перезапускать
при работающей или спящей ВМ. При необходимости открыть резервный SPICE:
`cargo run -p velox-cli -- vm-view windows-1`.

### Экспериментальный плиточный Viewer

`VELOX_VIDEO_TILES=1` при запуске Desktop включает копирование только изменившихся
плиток 256×256 и повторное использование неизменившихся RenderImage. Без переменной
сохраняется полноэкранный путь. Сравнить `Rx/clone`, C95, FPS и RSS/VRAM;
проверить масштабирование и швы. Постоянная GPU-текстура и DMA-BUF ещё не реализованы.

### Canvas для плиток (эксперимент)

`VELOX_VIDEO_TILES=1 VELOX_VIDEO_CANVAS=1` использует один GPUI Canvas вместо
отдельных элементов плиток. В статусе `canvas`, P95 CPU paint и paint/с.
Это подготовка к постоянной GPU-поверхности, не mutable texture.

### Экспериментальная сборка mutable atlas

`VELOX_VIDEO_TILES=1 VELOX_VIDEO_CANVAS=1 VELOX_VIDEO_MUTABLE=1 python3 scripts/gpui-mutable-atlas.py run --release`
использует GPUI 0.2.2 с отдельным проверяемым патчем; обычный Cargo build
не изменяется. Показатели A/U/R — операции областей атласа, не GPU present.

### Единая GPU-поверхность (эксперимент)

К запуску mutable build добавить `VELOX_VIDEO_SURFACE=1`. Отдельная BGRA
texture на весь framebuffer, частичные uploads и один sprite. CPU копии и
RFB сохраняются. S/U/R — allocation/update/reuse, не GPU present.

### Глобальные настройки Desktop

Кнопка `preferences` открывает выбор full/tiles/canvas/mutable/surface и
клавиатуры Hyprland (off или явное устройство). Save сохраняет в
`$XDG_CONFIG_HOME/velox/desktop.json` (по умолчанию `~/.config/velox/desktop.json`).
Настройки применяются при следующем открытии Viewer; гость продолжает работать.
Старые env учитываются только при отсутствии файла, после Save файл приоритетен.
Обычная сборка использует canvas fallback для mutable/surface. Сборка с патчем:
`python3 scripts/gpui-mutable-atlas.py build --release`, затем напрямую
`./apps/velox-desktop/target/release/velox-desktop` (Python при запуске не нужен).

### A4.1 — QEMU D-Bus Display smoke

`bash scripts/dbus-display-smoke.sh /tmp/velox-dbus.ppm` запускает отдельный
QEMU TCG без дисков и сети в приватной D-Bus-сессии, получает Scanout/Update
через Rust zbus и сохраняет последний кадр. Рабочие ВМ и демон не меняются.
Нужны qemu-system-x86_64 с display dbus, dbus-run-session и timeout.
CI компилирует пример и проверяет stride/границы/формат; реальный QEMU
проверяется отдельно. SHM, DMA-BUF и интеграция Viewer ещё не реализованы.

Для D-Bus smoke теперь требуются GNU binutils (`as`, `ld`): тестовый
boot sector генерирует три горизонтальные RGB-полосы. Временный диск
подключается read-only и удаляется после теста. Успех: `VGA RGB pattern: PASS`.
