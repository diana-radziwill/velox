# Проверка Guest Agent v0.1

1. Штатно выключить Windows перед обновлением демона. Перезапуск демона
   завершает принадлежащие ему процессы QEMU.
2. Из корня репозитория:

```bash
git pull --ff-only origin main
cargo install --path apps/velox-daemon --locked
systemctl --user restart velox-daemon
cargo run --manifest-path apps/velox-desktop/Cargo.toml
```

3. Запустить существующую Windows. Для порта требуется vioser из
   официального VirtIO Windows driver ISO. Скачать stable ISO из
   https://github.com/virtio-win/virtio-win-pkg-scripts/blob/master/README.md ,
   смонтировать его в Windows, установить подписанный драйвер
   vioserial/w11/amd64 через диспетчер устройств или pnputil. Не отключать
   Secure Boot и проверку подписей. Драйвер нужен только если ещё не установлен.
4. На Linux скачать артефакт velox-guest-tools-iso из GitHub Actions (Rust CI),
   распаковать ISO. В выключенной ВМ через отдельный раздел CD/DVD выбрать
   этот ISO, запустить Windows и скопировать velox-guest-agent.exe с привода
   на диск Windows, затем запустить в PowerShell. Если драйвер уже есть,
   не нужно сначала подключать VirtIO ISO. Если архив агента уже скачан,
   можно создать единый ISO скриптом ниже. Если драйвер ограничивает доступ к
   порту, запускать диагностический агент с повышением прав в Windows.
   Не запускать вторую копию одновременно. Консоль должна оставаться открыта.
5. На Linux:

```bash
cargo run -p velox-cli -- vm-list
read -r -p "ID Windows VM: " VM_ID
cargo run -p velox-cli -- vm-guest-status "$VM_ID"
```

Ожидается status=connected, protocol=1, agent_version=0.1.0 и rtt_ms.
Без агента status=waiting; без запущенной сессии offline.
Закрыть агент, проверить waiting, снова открыть и проверить connected.
Clipboard, Layout Sync и Display Sync ещё не включены.

## Экспериментальная системная служба

Новый ISO содержит guest-tools.ps1. Закройте ранее запущенный консольный
агент и откройте PowerShell от администратора. Перейдите на DVD Guest Tools
(замените D: на фактическую букву) и выполните:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File D:\guest-tools.ps1
Get-Service VeloxGuestAgent
Get-CimInstance Win32_Service -Filter "Name='VeloxGuestAgent'" | Select-Object Name, StartName, State, StartMode
```

Транспортная служба работает под LocalSystem, запускает собственный VGP worker и
автоматически стартует с Windows. Обработка Stop не зависит от блокирующего
VirtIO чтения: SCM supervisor завершает и ожидает дочерний процесс. Сам worker
повторяет открытие порта каждые две секунды после ошибки. Версия VGP не менялась.
Статус Running означает, что SCM запустил службу, а не что VGP подключён.
Проверяйте connected в Velox Desktop или CLI. LocalService возвращал
ERROR_ACCESS_DENIED (5) на Windows 11; новый установщик переводит только
транспортную службу на LocalSystem. ACL драйвера не изменяется. Каталог
установки защищён для SYSTEM и Administrators. Не запускайте второй агент
одновременно. Подключение после изменения требуется подтвердить.

```powershell
Stop-Service VeloxGuestAgent
Start-Service VeloxGuestAgent
Restart-Service VeloxGuestAgent
```

Проверьте waiting/connected в Velox после остановки/старта, затем перезагрузите
Windows и убедитесь, что подключение восстановилось без запуска консоли.
Повторный запуск скрипта обновляет установленный агент после остановки службы.
Удаление (с того же DVD):

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File D:\guest-tools.ps1 -Uninstall
```

Практическая проверка SCM, прав на vioser и автозапуска ещё требуется.
Session Agent, Named Pipes и capabilities остаются следующим этапом.

## ISO из скачанного ZIP

На Linux нужны unzip и xorriso (Arch: sudo pacman -S --needed unzip libisoburn).
Из корня репозитория:

```bash
bash scripts/make-guest-tools-iso.sh /absolute/path/agent.zip /absolute/path/velox-tools.iso
```

Необязательный третий аргумент — путь к официальному virtio-win.iso.
При его указании скрипт копирует только каталог vioserial/w11/amd64
в ISO Guest Tools, чтобы установить драйвер и запустить агент с одного
носителя. Никаких драйверов скрипт сам не скачивает и не устанавливает.

После установки можно извлечь ISO в разделе CD/DVD выключенной ВМ.
Secure Boot и обе UEFI NVRAM сохраняются. ISO меняется только при остановленной
ВМ; горячая смена носителя через QMP пока не реализована.

## Установка и диагностика без ручного ввода

В актуальном Guest Tools ISO откройте `Install.cmd` двойным кликом и
подтвердите UAC. Для проверки запустите `Diagnostics.cmd`: он показывает
учётную запись службы, PID процессов и последний результат открытия VirtIO
или VGP handshake, включая ошибку Windows. Снимок состояния перезаписывается
в защищённом каталоге Program Files, не содержит содержимого протокола и не растёт со
временем. Старый снимок после остановки службы не подтверждает подключение.
Права службы не меняются автоматически. Если в госте нет общего буфера обмена,
ввод команд PowerShell вручную не требуется.

## Session Agent (экспериментальный)

Обновите демон Linux и Desktop после штатного выключения всех ВМ. Подключите
новый ISO, запустите Install.cmd, затем перезагрузите Windows или выйдите и
войдите в учётную запись. Установка регистрирует отдельный velox-session-agent.exe
в HKLM Run, запускаемый обычным пользователем. На экране входа Guest Service
может быть connected, Session Agent — waiting. После входа ожидается connected
с ID текущей консольной сессии (не гарантия разблокировки). При выходе состояние
истекает не позднее 8 секунд плюс интервал опроса хоста. Diagnostics.cmd
показывает процессы и автозапуск. Старые агенты показывают unsupported.

Служба LocalSystem подтверждена реальным VGP подключением. Session Agent,
проверка автозапуска и Named Pipe на Windows остаются ручной проверкой.

При waiting и запущенном Session Agent обновите Guest Tools. Diagnostics.cmd
показывает NAMED PIPE SERVER и SESSION AGENT CLIENT отдельно. Запись heartbeat
на стороне клиента не является ACK; connected подтверждает приём сервером.

## Clipboard MVP

На Linux установите wl-clipboard. После обновления демона/Desktop и Guest Tools
перезагрузите Windows. В Settings / Integration включите enable clipboard.
Скопируйте новый текст в одной ОС и вставьте в другой. При включении начальное
содержимое не отправляется. Допустим непустой UTF-8 до 8192 байт, без NUL;
изображения, файлы и пустой clipboard не пересылаются. При закрытии Desktop,
смене ВМ и потере связи обмен прекращается (lease до 8 с на каждом канале).
Не включайте обмен для недоверенной ВМ: гость может менять clipboard Linux.
MVP использует опрос, возможны задержки и потеря промежуточных изменений;
применение на другом конце пока не имеет сквозного ACK.

## Dynamic Display MVP

После обновления демона, Desktop и Guest Tools запустите Viewer. Fit (по умолчанию) не меняет режим Windows. Dynamic после 700 мс стабильного размера рабочей области просит ближайший поддерживаемый драйвером режим с учётом host DPI. Fixed запрашивает точный preset, повторный клик перебирает presets. Pixel отображает физический пиксель в пиксель, при недостатке места обрезает изображение по центру; fullscreen переключает полноэкранный Viewer.

Windows API EnumDisplaySettingsW / ChangeDisplaySettingsW вызывается только интерактивным Session Agent. Выбираем перечисленные драйвером режимы 640×480 — 2560×1600, проверяем CDS_TEST, меняем текущий режим без сохранения в реестр. VGP serial связывает запрос и ответ, один pending request на VM. Статус applied появляется только при совпадении Windows ACK и фактического размера RFB. Стандартный VGA не предоставляет произвольные режимы. Для основного VirtIO GPU агент сначала пробует private escape D3DKMT SET/GET_CUSTOM_RESOLUTION и применяет точный режим через SetDisplayConfig. При отказе сохраняется прежний путь CDS_TEST; обычный пользователь, без внешнего exe и ISO. Диагностика содержит NTSTATUS/Win32 status и этап fallback. Драйвер может сохранять свой custom mode в реестре; Velox не задаёт SDC_SAVE_TO_DATABASE. unsupported означает, что драйвер не принял точное разрешение. Ранее отправленный запрос может завершиться после переключения режима. Windows DPI не изменяется. Clipboard остаётся независимым.

### Диагностика Dynamic Display

Diagnostics.cmd показывает адаптер Windows и последний запрос в профиле Session Agent, включая перечисленные режимы, CDS_TEST, код ChangeDisplaySettings и фактический режим. Если доступен только текущий режим, запрос другого размера возвращает unsupported. Viewer показывает целевой размер, а при совпадении ближайшего режима с исходным — unchanged. На QEMU std VGA с UEFI Microsoft Basic Display Adapter может предоставлять только фиксированный режим GOP; см. https://github.com/virtio-win/kvm-guest-drivers-windows/tree/master/stdvga . Для смены режима нужен совместимый подписанный драйвер; Secure Boot и проверку подписей не отключать.

### Экспериментальный VirtIO GPU

Если Basic Display Adapter предоставляет один режим, используйте только доверенный
пакет viogpudo для Windows 11 amd64 из официального virtio-win ISO. При необходимости
заранее добавьте INF через pnputil в elevated PowerShell, пока работает VGA.
В выключенной ВМ: `cargo run -p velox-cli -- vm-video-set windows-1 virtio`.
Демон должен быть обновлён. Обычный Viewer остаётся RFB; QEMU -vga virtio (2D).
При проблемах штатно выключите ВМ и выполните `cargo run -p velox-cli -- vm-video-set windows-1 std`.
Старые конфигурации сохраняют std. Не отключайте Secure Boot и не устанавливайте
неподписанные драйверы. При BitLocker заранее сохраните recovery key. Проверка
работы GPU, доступных режимов и Viewer выполняется на реальном госте. Это не vGPU
и не аппаратное ускорение DirectX. Произвольные режимы пока не гарантируются.

## Language Sync: read-only MVP

`+layout1` передаёт HKL активного foreground-потока Windows и ограниченный
список загруженных HKL (до 32) из непривилегированного Session Agent. Это
не постоянный KLID/TIP и не гарантированный порядок переключения пользователя.
Демон показывает `layout.active_hkl` и `layout.loaded_hkl` в
`cargo run -p velox-cli -- vm-guest-status windows-1`; null означает отсутствие
свежего снимка. Никаких переключений, текста, нажатий и названий окон.
Heartbeat 4 добавляет снимок перед существующим Clipboard/Display обменом;
новый сервер принимает старые heartbeat 1–3. Обновляйте оба Windows-агента вместе.

### Явное переключение раскладки

`vm-layout-sync <id> <to-guest|to-host> <keyboard>` использует только стандартные US/RU. Указывается конкретная клавиатура из `hyprctl -j devices`. Для to-guest результат queued означает только принятие команды демоном: фактический HKL проверяется через vm-guest-status. Windows получает WM_INPUTLANGCHANGEREQUEST от обычного Session Agent; приложение вправе отказать. Для to-host подтверждается индекс указанной клавиатуры после hyprctl. Остальные устройства не изменяются. +layout2 и heartbeat 5 добавляют одноразовый запрос; heartbeat 1–4 принимаются новым сервисом. Обновляйте оба агента вместе. Нет фоновой синхронизации, перехвата хоткеев или установки новых языков.

### Диагностика переключения

После испытания на Windows 11 агент читает HKL реального фокусного потока
через GetGUIThreadInfo(0), отдельно от foreground. Запрос проверяется по
фактическому HKL до 240 мс; если фокус не сменился, допускается одна попытка
на foreground HWND. CLI ждёт подтверждённый снимок до 10 секунд, иначе
возвращает ошибку. `vm-layout-set windows-1 ru` и `us` исключают XKB из теста.
`layout_delivery.service_accepted` означает принятие службой, не применение.
В %LOCALAPPDATA% файлы VeloxLayout-observe.txt и VeloxLayout-request.txt
содержат последний HKL фокуса/foreground и итог последнего запроса без текста
и заголовков окон. Протокол и политика привилегий не изменены.
