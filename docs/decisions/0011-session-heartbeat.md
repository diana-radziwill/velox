# ADR 0011 — локальный heartbeat пользовательской сессии

- Отдельный Rust Session Agent работает в токене пользователя, не LocalSystem.
  HKLM Run устанавливается администратором в защищённый Program Files;
  Users получают ReadAndExecute, только SYSTEM/Administrators могут писать.
- VGP worker создаёт один локальный Named Pipe с явной DACL, запретом удалённых
  клиентов и FILE_FLAG_FIRST_PIPE_INSTANCE. Клиенту доступны запись данных, атрибуты, READ_CONTROL и SYNCHRONIZE,
  но не FILE_CREATE_PIPE_INSTANCE. Явная метка Medium integrity применяется
  только к pipe. Клиент использует CreateFileW с точной маской доступа и
  SECURITY_IDENTIFICATION, не разрешающим impersonation. Сервер не выполняет команды клиента и не получает секреты.
- Windows kernel сообщает session ID. Принимается только heartbeat из текущей
  консольной сессии, не session 0. Состояние истекает через 8 секунд; это
  индикатор присутствия, не аутентификация конкретного приложения или
  доказательство разблокировки. Локальный пользователь может имитировать
  heartbeat своей сессии; никакие привилегированные действия не зависят от него.
- Узкая FFI-граница crates/velox-winipc/src/pipe.rs — исключение из общего
  запрета unsafe: указатели валидны в пределах вызовов, SD освобождается
  LocalFree, OwnedHandle владеет handle, нет async raw-buffer lifetimes.
  Остальной workspace сохраняет forbid unsafe. ConnectNamedPipe работает в PIPE_WAIT только в выделенном потоке, не блокируя VGP;
  PeekNamedPipe ограничивает ожидание данных клиента одной секундой. PIPE_NOWAIT
  удалён после обнаружения неоднозначного успеха ConnectNamedPipe без клиента.
- VGP v1 HelloAck содержит build marker +session1; старые хосты продолжают
  Hello/Ping. Новый хост запрашивает SessionStatus только при этом маркере.
  Фиксированный payload 5 байт: состояние и u32 session ID. Это первый
  extension, не универсальная схема capabilities. Не меняем транспорт QEMU.
- GPUI показывает статус, без ложных переключателей ещё не реализованных
  возможностей. Следующий шаг: двусторонний протокол, consent и Clipboard.

После проверки на Windows 11 клиент получал ERROR_ACCESS_DENIED (5) ещё при
CreateFile. Уточнены маска доступа, метка целостности и параметры открытия;
проверка в реальной ВМ требуется. Не повышаем права Session Agent.
