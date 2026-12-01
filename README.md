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
```

Команда demo только демонстрирует переходы состояний в памяти; она не запускает Windows.

## Архитектура

- `velox-domain`: типы виртуальных машин, без платформенных зависимостей.
- `velox-core`: правила жизненного цикла виртуальной машины.
- `velox-cli`: начальный тестовый интерфейс.
- Планируемые компоненты: QEMU/QMP, отдельный daemon, GPUI, viewer, guest tools и собственный графический путь.

См. [архитектуру и план](docs/ROADMAP.md), [правила](CODING_STANDARDS.md) и [AGENTS.md](AGENTS.md).

Лицензия: GPL-3.0-or-later.
