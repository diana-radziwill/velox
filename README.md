# Velox

Velox — открытая Linux-first платформа виртуализации на Rust, ориентированная на бесшовное использование Windows-приложений в Linux.

**Статус: ранняя разработка.** Реальный запуск виртуальных машин, QEMU/KVM, GPUI и Wayland пока не подключены.

## Быстрый старт (Windows или Linux)

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p velox-cli -- demo
cargo run -p velox-cli -- plan
```

- `demo` проверяет регистрацию конфигурации и переходы состояний **в памяти**.
- `plan` строит набор аргументов QEMU, но **не запускает процесс**. Диски, загрузка Windows, TPM, UEFI и QMP ещё не реализованы.

## Архитектура

- `velox-domain`: независимые от платформы типы виртуальных машин.
- `velox-config`: проверка инвариантов конфигурации.
- `velox-core`: жизненный цикл и реестр конфигураций в памяти.
- `velox-qemu`: построение аргументов без запуска гипервизора.
- `velox-cli`: демонстрационные команды.
- Планируемые компоненты: QEMU/QMP runtime, отдельный daemon, GPUI, viewer, guest tools и собственный графический путь.

Читайте [план разработки](docs/ROADMAP.md), [описание архитектуры](docs/architecture/overview.md), [стандарты](CODING_STANDARDS.md) и [AGENTS.md](AGENTS.md).

Лицензия исходного кода: GPL-3.0-or-later.
