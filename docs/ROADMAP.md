# Roadmap Velox

## Этап 1 — Foundation
- [x] Cargo Workspace, domain/core, демонстрационное CLI
- [x] Тесты жизненного цикла
- [x] Правила кодирования и для ИИ-агентов
- [x] GitHub Actions для Windows и Linux
- [x] Валидация конфигураций ВМ
- [x] Реестр ВМ в памяти
- [x] Построение минимальной команды QEMU
- [x] QMP handshake и команды через loopback TCP с mock-тестами
- [ ] Полная конфигурация оборудования: диск, OVMF, TPM, сеть
- [ ] Unix Socket transport и фоновая обработка QMP-событий
- [ ] Запуск и остановка реального QEMU-процесса

## Этап 2 — Runtime
- [ ] Демон, IPC, акторы ВМ, постоянное хранилище конфигураций

## Этап 3 — Desktop
- [ ] GPUI и менеджер ВМ
- [ ] Viewer для установщика и рабочего стола

## Этап 4 — Linux Native
- [ ] KVM, Wayland, X11, системная интеграция

## Долгосрочная цель
- [ ] Guest-agent, seamless windows и низколатентный graphics pipeline
- [ ] Исследование собственного vGPU и Windows WDDM-драйверов

Плановые функции не считаются реализованными.
