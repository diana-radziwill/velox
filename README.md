# Velox

**Velox** — открытая платформа виртуализации для Linux, нацеленная на максимально бесшовную интеграцию Windows-приложений в рабочий стол. Основной хост — Linux/Wayland (в первую очередь Hyprland); X11 предусмотрен позднее. Проект на Rust, интерфейс планируется на GPUI. Лицензия: GPL-3.0-or-later.

> **Статус:** ранний прототип, не готовый менеджер виртуальных машин. Добавлен пользовательский демон с сохранением конфигураций. Доступны QMP, создание QCOW2, SATA/UEFI-профиль Windows и экспериментальный запуск QEMU. Нет готового GPUI Viewer, автоматического TPM или полной установки Windows 11.

## Linux / Omarchy

Разработка Windows-host прекращена. Windows остаётся **гостевой системой**, а не целевой ОС для запуска Velox. Основной ускоритель — KVM; TCG сохранён как медленный диагностический режим.

На Arch/Omarchy:

```bash
sudo pacman -S --needed rustup base-devel qemu-desktop qemu-img edk2-ovmf swtpm
# Если rustup уже установлен и настроен, повторно настраивать его не нужно.
rustup default stable

cargo run -p velox-cli -- host-check
cargo run -p velox-cli -- qemu-smoke "$(command -v qemu-system-x86_64)"
cargo run -p velox-cli -- kvm-smoke "$(command -v qemu-system-x86_64)"
```

Команда `host-check` проверяет открытие /dev/kvm текущим пользователем, QEMU, qemu-img и типовые пути OVMF, но не гарантирует корректную загрузку гостя. `kvm-smoke` запускает QEMU с реальным ускорителем KVM и проверяет QMP через приватный Unix socket. Она не устанавливает пакеты и не меняет системные настройки.

```bash
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

`windows-boot <qemu> <qcow2> <iso> <ovmf-code> <ovmf-vars> [tpm-socket] [--tcg] [--memory-mib N]` запускает тестовую ВМ. Без `--tcg` используется KVM. Параметры прошивки должны соответствовать одной сборке; OVMF_VARS — индивидуальная копия. Не используйте важные данные: процесс пока принадлежит CLI и может принудительно завершиться при закрытии.

См. [разработку на Omarchy](docs/development/linux-omarchy.md), [профиль Windows](docs/development/windows-profile.md), [архитектуру](docs/architecture/overview.md), [дорожную карту](docs/ROADMAP.md), [правила](CODING_STANDARDS.md) и [AGENTS.md](AGENTS.md).

## Пользовательский демон (экспериментально)

```bash
cargo install --path apps/velox-daemon --locked
mkdir -p ~/.config/systemd/user
cp packaging/systemd/velox-daemon.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now velox-daemon.service
cargo run -p velox-cli -- daemon-ping
cargo run -p velox-cli -- vm-create windows11 "Windows 11" 4 6144
cargo run -p velox-cli -- vm-list
```

Демон управляет пока **только конфигурациями**, а не работой QEMU. Описание [протокола и хранилища](docs/architecture/daemon.md).

## Supervisor диагностических KVM-сессий

После обновления `velox-daemon` можно запустить тестовый QEMU **из демона**, а затем закрыть CLI:

```bash
cargo run -p velox-cli -- vm-smoke-start windows11
cargo run -p velox-cli -- vm-smoke-status windows11
cargo run -p velox-cli -- vm-smoke-stop windows11
```

Команда `vm-smoke-start` не запускает Windows: она создаёт headless KVM-сессию без диска с 256 МиБ RAM. Процесс принадлежит демону, поэтому выход из CLI его не завершает. **Перезапуск или остановка самого демона завершат его дочерние QEMU-процессы**; возобновление после рестарта демона ещё не реализовано. Не используй эти команды для важных гостевых систем.

## Экспериментальная Windows через демон

После обновления бинарника демона и перезапуска пользовательского сервиса зарегистрируй носители для существующей Windows-ВМ:

```bash
cargo run -p velox-cli -- vm-media-set windows11 \
  "$HOME/VMs/Windows11/system.qcow2" \
  "$HOME/Downloads/Windows11.iso" \
  /usr/share/edk2/x64/OVMF_CODE.4m.fd \
  "$HOME/VMs/Windows11/OVMF_VARS.fd"

cargo run -p velox-cli -- vm-start windows11
cargo run -p velox-cli -- vm-status windows11
cargo run -p velox-cli -- vm-shutdown windows11
```

**Важно:** QEMU работает без собственного окна, но теперь выдаёт локальный SPICE-сокет, к которому можно подключить внешний Viewer. TPM пока не настроен. Для установки Windows 11 пока нельзя рассчитывать на интерактивность этого режима. `vm-shutdown` лишь запрашивает ACPI-выключение; повторяй `vm-status`, чтобы проверить завершение. `vm-force-stop` немедленно завершает процесс и может привести к потере данных. Не останавливай сервис systemd, пока Windows не выключена.

Для установки Windows через графическое окно по-прежнему доступен экспериментальный `windows-boot` из CLI. Подробности — в [документации демона](docs/architecture/daemon.md).

## Первый Viewer: SPICE перед интеграцией GPUI

Для просмотра работающей Windows пока используется внешний `remote-viewer`. Поддерживается локальный Unix-сокет в приватном каталоге с правами 0700. Сеть и TCP-порт не открываются.

```bash
sudo pacman -S --needed virt-viewer
cargo run -p velox-cli -- vm-start windows11
cargo run -p velox-cli -- vm-view windows11
# После появления окна Viewer, в отдельном терминале:
cargo run -p velox-cli -- vm-resume windows11
```

Команда `vm-view` открывает окно с экраном и вводом гостя, при этом QEMU продолжает работать под управлением демона после закрытия Viewer. GPUI **ещё не подключён**: его встроенный интерфейс станет следующим этапом. Отсутствие поддержки TPM и Secure Boot по-прежнему может помешать установке Windows 11. Для выключения запрашивай `vm-shutdown`, дождись `stopped`; `vm-force-stop` опасен для данных.

## Управление паузой при первой установке

`vm-start` теперь создаёт Windows-сессию с `-S`: QEMU и видеоканал SPICE доступны, но гостевые vCPU **не выполняют код**, пока не отправлена команда `vm-resume`. Это исключает пропуск короткого приглашения загрузки с DVD до подключения Viewer.

1. `vm-start windows11` — результат `prelaunch`.
2. `vm-view windows11` — подключись к SPICE Viewer.
3. `vm-resume windows11` — только после появления экрана начни загрузку.
4. В работающей гостевой ОС можно использовать `vm-pause` и `vm-resume` (временная пауза vCPU, **не** сохранение ВМ).

Закрытие окна Viewer не приостанавливает ВМ автоматически, чтобы Windows продолжала работать независимо от UI. Во время записи на диск `vm-force-stop` остаётся опасной командой.

## Velox Desktop (GPUI, первый прототип)

В `apps/velox-desktop` добавлено **настоящее окно GPUI** с тёмным интерфейсом менеджера ВМ, списком зарегистрированных конфигураций, состояниями QMP и кнопками `Запустить`, `Пауза`, `Продолжить`, `Выключить`, `Открыть экран Windows`, `Обновить`.

На Omarchy:

```bash
sudo pacman -S --needed base-devel pkgconf fontconfig libxkbcommon wayland vulkan-icd-loader
cargo run --manifest-path apps/velox-desktop/Cargo.toml
```

Демон должен уже работать: `systemctl --user status velox-daemon`. Графический клиент подключается через `$XDG_RUNTIME_DIR/velox/daemon.sock`. Он не создаёт виртуальные диски и не изменяет настройки Linux.

**Предел прототипа:** список обновляется вручную, IPC пока синхронный и при недоступности демона кнопка может ненадолго задержаться. `Открыть экран Windows` пока вызывает существующий `remote-viewer`, а не встраивает видеокадры в GPUI. Перед работой с экраном установи `virt-viewer`. GPUI-пакет временно изолирован от основного Cargo Workspace и проверяется **отдельным workflow GPUI Desktop (experimental)**: rustfmt, cargo check и cargo test. Сборка прошла на Ubuntu Linux, но отображение окна на реальном Hyprland ещё предстоит проверить.

См. [план GPUI](docs/development/gpui-desktop.md).

### Безопасная аварийная остановка из GPUI

В окне менеджера ВМ появилась красная кнопка **Принудительно выключить**. Первый клик показывает предупреждение о риске потери данных, второй — отправляет `vm-force-stop` демону. Можно отменить операцию; смена выбранной машины сбрасывает подтверждение. Это не замена штатному выключению Windows. Предупреждения `proc-macro-error2` (будущая совместимость Rust) и `GSpice-WARNING` (внешний SPICE-клиент) не означают ошибку запуска GUI.

### Асинхронные команды и автообновление GPUI

`velox-desktop` теперь выполняет запросы Unix IPC и запуск внешнего Viewer вне основного UI-потока. Состояния машин обновляются каждые две секунды с защитой от перекрывающихся запросов; после команды управления список перечитывается. Для проверки достаточно пересобрать Desktop: `cargo run --manifest-path apps/velox-desktop/Cargo.toml`. Демон обновлять не нужно.

### Состояния и безопасность GPUI-команд

Кнопки Velox Desktop теперь доступны только при подходящем состоянии ВМ. Неизвестный статус блокирует команды жизненного цикла; во время обработки операции управление временно отключается. В карточках появились цветные индикаторы, локализованные названия статусов и отдельная строка ресурсов. Аварийная остановка по-прежнему требует подтверждения. Проверки UI не заменяют проверки в демоне.

## Встроенный GPUI Viewer — экспериментальный RFB transport

Запущенная через Velox Windows теперь предоставляет **два независимых локальных** видеоканала: SPICE для совместимого `remote-viewer` и VNC/RFB для встроенного GPUI Viewer. В панели выбранной ВМ нажми **Открыть в GPUI Viewer**. Откроется собственное окно Velox, а не внешний процесс. Нажми мышью на экран для передачи клавиатуры. Установщик Windows можно запускать по уже проверенной схеме `Запустить` → `Открыть в GPUI Viewer` → `Продолжить`.

После обновления кода **необходимо переустановить и перезапустить демон**, предварительно штатно выключив все работающие Windows-гости:

```bash
cargo install --path apps/velox-daemon --locked
systemctl --user restart velox-daemon
cargo run --manifest-path apps/velox-desktop/Cargo.toml
```

Это первый полноэкранный программный RFB viewer: поддерживаются raw 32-bit RGB кадры, базовый клавиатурный ввод и мышь. Он пока ограничен разрешением 2560×1600, не обеспечивает полноценную поддержку IME, clipboard, аудио или оптимизированную задержку; каждый кадр временно кодируется в PNG. Если VNC-клиент не может подключиться, используй ссылку **Открыть через SPICE (резервный Viewer)**. ВМ продолжает работать при закрытии любого окна Viewer. Нативный Viewer находится в отдельном GPUI-окне, но принадлежит тому же приложению.

### Исправление цветов и мерцания GPUI Viewer

RFB-клиент теперь запрашивает у QEMU **little-endian BGRX** (в предыдущем варианте неверно был установлен флаг big-endian). Поэтому корректно преобразуются красный, зелёный, синий и белый пиксели. Вместо очереди кадров используется слот только последнего готового кадра: интерфейс не будет последовательно показывать устаревшие снимки. PNG-кадры ограничены примерно 30 FPS, чтобы уменьшить нагрузку от частых перерисовок курсора. Это промежуточное решение, не финальный GPU-просмотр. Для обновления достаточно `git pull origin main` и перезапуска `velox-desktop`; **демон менять и Windows выключать не требуется**.
