# ADR: физический ввод Viewer в Wayland

## Контекст

GPUI Keystroke представляет интерпретированные символы и агрегированные
модификаторы. Этого недостаточно для точной эмуляции клавиатуры Windows.
По образцу аппаратного пути SPICE передаём физические коды; видеоканал RFB
остаётся прежним.

## Решение

- Используем существующие raw-window-handle GPUI и guest backend
  wayland-client, не форкаем GPUI и не открываем /dev/input.
- Дополнительный wl_keyboard и отдельная очередь событий живут в UI-потоке.
  GPUI продолжает читать Wayland-сокет; мы вызываем только dispatch_pending.
- Передаём evdev -> QEMU key number, без XKB offset и keysym-эвристик.
  Запрашиваем RFB LED state (-261), чтобы QEMU не менял lock state за гостя.
- Захват запрашивается только для активного Viewer над изображением гостя.
  При потере фокуса или наведении вне изображения отпускаем нажатые клавиши,
  уничтожаем inhibitor. Статус Active получаем от compositor.
- X11 пока использует прежний GPUI fallback. Поддержка нескольких seats,
  восстановление уже удерживаемых при входе клавиш и расширенные multimedia
  keycodes остаются отдельными задачами.
- Память событий ограничена, ввод вне захвата не сохраняется.
- Wayland может оставить зарезервированные системные комбинации; QEMU RFB
  также может интерпретировать Ctrl+Alt+цифра как переключение консоли.
- Единственные unsafe операции в новом низкоуровневом модуле заимствуют
  wl_display и wl_surface от живого окна. Backend в guest mode не уничтожает
  соединение GPUI. Нет передачи указателей в фоновые потоки.

## Проверка

CI проверяет преобразование кодов, последовательности Shift, независимые
модификаторы, повтор и отпускание. Реальная проверка требует Hyprland и
Windows: Shift+1..0, Alt+Tab, Alt+Shift, Win+Space, Ctrl+Alt+Del, фокус,
выход мыши и повтор. Статус Wayland raw / захват активен означает полученный
Active от compositor, а не гарантию прохождения всех системных хоткеев.

Ссылки: https://wayland.app/protocols/keyboard-shortcuts-inhibit-unstable-v1 ;
https://github.com/qemu/keycodemapdb ;
https://www.qemu.org/docs/master/interop/vnc-ledstate-pseudo-encoding.html .
