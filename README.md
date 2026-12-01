# Velox

Velox — открытая Linux-first платформа виртуализации на Rust, ориентированная на бесшовное использование Windows-приложений в Linux.

**Статус: ранняя разработка.** Есть QMP, запуск QEMU, QCOW2, экспериментальная UEFI-загрузка с графическим окном и генерация параметров swtpm/Secure Boot. Полная автоматическая установка Windows 11 и проверка готовности TPM/OVMF ещё не реализованы.

## Быстрый старт (Windows или Linux)

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run -p velox-cli -- demo
cargo run -p velox-cli -- plan
# При установленном QEMU:
cargo run -p velox-cli -- qemu-smoke qemu-system-x86_64
```

- `demo` проверяет регистрацию конфигурации и переходы состояний **в памяти**.
- `plan` строит набор аргументов QEMU, но **не запускает процесс**. Диски, загрузка Windows, TPM и UEFI ещё не реализованы.
- `qmp-status 127.0.0.1:4444` подключается к **уже запущенному** QEMU через QMP.
- `qemu-smoke <путь к QEMU>` запускает **пустой** headless-процесс QEMU в TCG, запрашивает статус и завершает через QMP. Он не создаёт диск и не загружает Windows. Путь в Windows может быть `C:\\Program Files\\qemu\\qemu-system-x86_64.exe` (возьмите фактический путь установки). QMP временно использует loopback TCP; не открывайте его в сеть.

## Архитектура

- `velox-domain`: независимые от платформы типы виртуальных машин.
- `velox-config`: проверка инвариантов конфигурации.
- `velox-core`: жизненный цикл и реестр конфигураций в памяти.
- `velox-qemu`: генератор аргументов, QMP-клиент и временный контроллер headless-процесса.
- `velox-cli`: демонстрационные команды и QMP status.
- Планируемые компоненты: полный QEMU process supervisor, Unix socket, отдельный daemon, GPUI, viewer, guest tools.

Новые команды: `windows-boot <qemu> <disk> <iso> <code> <vars> [tpm-socket] [--tcg] [--memory-mib N]` и `windows-secure-plan <disk> <iso> <code> <vars> <tpm-socket>`. Первая запускает экспериментальный QEMU с графическим окном. На Windows можно добавить `--tcg`, если WHPX недоступен; TCG намного медленнее аппаратного ускорения.  вторая только печатает параметры. Для Windows 11 нужны корректные внешние swtpm и OVMF с ключами. Не используйте экспериментальный режим для важных данных.

Подробнее о дисках и UEFI: [подготовка Windows-профиля](docs/development/windows-profile.md).

Читайте [план разработки](docs/ROADMAP.md), [описание архитектуры](docs/architecture/overview.md), [стандарты](CODING_STANDARDS.md) и [AGENTS.md](AGENTS.md).

Лицензия исходного кода: GPL-3.0-or-later.

### Диагностика цикла загрузки Windows 11

Для Windows 11 24H2 и более новых версий требуются современные инструкции CPU, включая SSE4.2 и POPCNT. Windows-профиль Velox теперь задаёт `-cpu max` с TCG/WHPX и `-cpu host` с KVM. Если после подтверждения `Press any key to boot from CD or DVD` ВМ перезапускается, сначала проверьте модель CPU и ISO. Это не гарантирует исправление всех вариантов загрузочных циклов.

### Управление оперативной памятью

Экспериментальный профиль Windows по умолчанию выделяет **6144 МиБ (6 ГиБ)** вместо прежних 8192 МиБ. Для ручной настройки укажи `--memory-mib 4096` или другой объём от 4096 до 65536 МиБ. Это объём RAM гостя, фактическое потребление процесса QEMU обычно будет выше из-за накладных расходов. После изменения параметра виртуальную машину необходимо перезапустить. Пример для Windows/TCG: `windows-boot ... --tcg --memory-mib 4096`.
