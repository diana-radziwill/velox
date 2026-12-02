# Дорожная карта Velox

## Foundation — выполнено
- [x] Cargo Workspace, модели ВМ, валидация, реестр, CLI и правила разработки
- [x] QMP handshake / commands и локальные mock-тесты
- [x] Создание QCOW2 и персонального OVMF_VARS
- [x] Экспериментальная загрузка UEFI/Windows через QEMU, изменение RAM
- [x] Linux-only host target, KVM по умолчанию, исключение WHPX и Windows CI
- [x] Диагностика Linux-хоста: /dev/kvm, QEMU, qemu-img, OVMF

## Следующий этап — Linux Runtime
- [x] Реальный headless smoke-тест QEMU с KVM
- [ ] Проверка загрузки Windows-гостя с KVM на Omarchy
- [x] QMP через приватный Unix socket с каталогом 0700
- [ ] Фоновая асинхронная обработка событий QMP и ограниченные очереди
- [x] Постоянный реестр конфигураций ВМ (JSON/XDG state)
- [ ] Хранилище образов дисков и полные VM bundles
- [ ] Управляемый процесс swtpm, TPM 2.0, Secure Boot / OVMF
- [x] Пользовательский демон systemd и минимальный Unix Socket IPC
- [x] Базовый supervisor тестовых headless KVM-сессий в пользовательском демоне
- [x] Хранение путей носителей и headless KVM-запуск Windows через демон
- [x] Запрос ACPI-выключения и отдельная опасная команда force-stop
- [x] Локальный SPICE-сокет и временное подключение через remote-viewer
- [ ] Собственный GPUI Viewer, встроенный ввод и отображение кадров
- [ ] Восстановление активных процессов после рестарта демона

## Desktop
- [ ] GPUI интерфейс управления, тестирование под Hyprland/Wayland
- [ ] Viewer, ввод, изменение разрешения, PipeWire
- [ ] Guest-agent и бесшовные окна Windows
- [ ] Измерение задержки и оптимизация видеобуферов

## Исследования
- [ ] VirtIO, zero-copy DMA-BUF, собственный vGPU и гостевые драйверы

**Важно:** законченный CI не подтверждает работу KVM, Wayland или Secure Boot на реальном железе. Не отмечать такие функции как готовые без практических проверок.
