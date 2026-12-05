# ADR 0015 — точный режим VirtIO GPU

Развивает ADR 0013/0014. На Windows 11 с viogpudo пользователь подтвердил
1200×700 через viogpures.exe от администратора. Нативный путь под обычным
пользователем пока не подтверждён.

- Используем интерфейс из [viogpum.h](https://github.com/virtio-win/kvm-guest-drivers-windows/blob/master/viogpu/shared/viogpum.h)
  и последовательность [GpuAdapter.cpp](https://github.com/virtio-win/kvm-guest-drivers-windows/blob/master/viogpu/viogpures/GpuAdapter.cpp):
  D3DKMT open, SET_CUSTOM_RESOLUTION, GET_CUSTOM_RESOLUTION, CCD SetDisplayConfig.
- Разрешены только валидные размеры VGP и активный основной PCI VEN_1AF4/DEV_1050;
  один активный выход, проверка LUID и source ID, ограниченные массивы CCD.
  FFI в velox-winipc; RAII освобождает DC и адаптер. Нет запуска сторонних
  процессов, новых протоколов, привилегий или ослабления политик подписей.
- При отказе или неподтверждённом размере — прежний перечисленный режим
  (nearest только для Dynamic). Windows ACK требует фактического размера.
  Desktop отдельно проверяет кадр RFB. Сохраняем debounce 700 мс и один
  pending request. Secure Boot, TPM, USB, Clipboard и VGP не изменяются.
- Не используем SDC_SAVE_TO_DATABASE, но сам драйвер может сохранять custom
  mode при SET. Windows DPI и многомониторность не входят в этот этап.
- Проверка: несколько нестандартных размеров, изменение окна и fullscreen,
  права обычного пользователя, диагностика отказа, VGA fallback, Clipboard
  и координаты USB-мыши. CI не подтверждает работу на реальном госте.
