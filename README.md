# Velox

Velox — открытая Linux-first платформа виртуализации на Rust, ориентированная на бесшовное использование Windows-приложений в Linux.

**Статус: ранняя разработка.** Автоматический запуск виртуальных машин, KVM, GPUI и Wayland пока не подключены.

## Быстрый старт (Windows или Linux)

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run -p velox-cli -- demo
cargo run -p velox-cli -- plan
```

- `demo` проверяет регистрацию конфигурации и переходы состояний **в памяти**.
- `plan` строит набор аргументов QEMU, но **не запускает процесс**. Диски, загрузка Windows, TPM и UEFI ещё не реализованы.
- `qmp-status 127.0.0.1:4444` подключается к **уже запущенному** QEMU через QMP, выполняет handshake и команду `query-status`. Нужен локальный QMP TCP endpoint. Не открывайте QMP в сеть.

## Архитектура

- `velox-domain`: независимые от платформы типы виртуальных машин.
- `velox-config`: проверка инвариантов конфигурации.
- `velox-core`: жизненный цикл и реестр конфигураций в памяти.
- `velox-qemu`: генератор аргументов и начальный QMP-клиент (TCP loopback).
- `velox-cli`: демонстрационные команды и QMP status.
- Планируемые компоненты: QEMU process supervisor, Unix socket, отдельный daemon, GPUI, viewer, guest tools.

Читайте [план разработки](docs/ROADMAP.md), [описание архитектуры](docs/architecture/overview.md), [стандарты](CODING_STANDARDS.md) и [AGENTS.md](AGENTS.md).

Лицензия исходного кода: GPL-3.0-or-later.
