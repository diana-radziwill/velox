# Аудит графического тракта Velox

База: `04274b2ebd3a0c6dd0e8b492d3ca909e3f43f614`. Статический аудит,
не профиль реального GPU. Desktop закрепляет GPUI 0.2.2.

## Текущий путь

Windows / viogpudo → QEMU VirtIO 2D → VNC Raw BGRX через приватный Unix socket →
RFB reader → BGRA framebuffer → однопозиционный слот Event → GPUI RenderImage →
атлас → композитор. Ввод использует отдельный writer и QMP для боковых кнопок;
VGP, Dynamic Display и Language Sync остаются независимыми.

- До изменения: промежуточный Vec на rectangle; read_exact для каждой строки,
  копирование каждого пикселя с нормализацией X в A=255. Теперь чтение сразу в
  нужную строку framebuffer и отдельный проход только по alpha.
- Полный clone BGRA остаётся на каждый изменившийся FramebufferUpdate, даже
  когда изменился небольшой регион; при Full HD это 7.91 МиБ на кадр,
  около 475 МиБ/с при 60 обновлениях/с. Это расчёт, не измерение.
- Слот заменяет старое событие новым. Публикация полной копии до слота означает,
  что даже заменённые кадры требуют clone. Смена размера перевыделяет framebuffer.
- Опрос Viewer каждые 16 мс, RenderImage создаётся из Vec через RgbaImage и
  ImageFrame без PNG. Window::drop_image освобождает старые atlas entries в
  render; при закрытии embedded Viewer список также очищается. Не удалять эту
  защиту от роста памяти. Список отложенных изображений потенциально растёт
  при задержке render; отдельно исследовать ограничение.
- GPUI [Window 0.2.2](https://docs.rs/gpui/0.2.2/src/gpui/window.rs.html)
  использует атлас для image paint. Точное число внутренних staging-копий,
  GPU allocation и present latency на реальной машине пока неизвестно.
- RSS читается в UI-задаче; вынести из UI вместе с системными измерениями.
  Дискретная очередь ввода mpsc::channel не ограничена; отдельный этап с
  гарантированным release при переполнении, не менять в графическом trial.

## Диагностика

В текущем заголовке: RFB — полученные обновления/с; Viewer — принятые изображения/с,
не частота физического экрана. Q50/95/99 — задержка публикация → получение в UI;
C95 — время clone среди принятых кадров; Rx/clone — payload Raw и bytes clone
в МиБ/с, включая заменённые кадры; drop — замены непрочитанных кадров в слоте.
Счётчики независимо атомарны, поэтому границы интервалов приблизительны.
Нет измерения GPU upload, present, input-to-photon, VRAM или полной задержки от
гостевого приложения. Выборки ограничены 128 за интервал, при пустом интервале —.

Сравнивать base и trial в release, одинаковый размер, 30–60 с каждого сценария:
статичный рабочий стол, прокрутка, перемещение окна, воспроизведение видео,
смена разрешения. Проверить цвета, resize, ввод, отсутствие роста RSS.
Не выдавать CI за GPU benchmark.

## Последующие этапы

1. Измерить reader/queue/texture upload/present и frame pacing; ограничить
   lifetime ожидающих atlas entries. Рассмотреть повторное использование
   CPU буферов и устранение clone для заведомо непринятых кадров без потери
   partial updates.
2. QEMU [D-Bus Display](https://www.qemu.org/docs/master/interop/dbus-display.html):
   выяснить capabilities реальной версии, Scanout/Update, Unix shared map и
   DMA-BUF. Сначала безопасный прототип отдельного транспорта, приватный
   endpoint, проверка размеров, stride, offsets, fd lifecycle и dirty regions.
   RFB сохраняется; не смешивать транспорт и input/guest integration.
3. Изучить устойчивый mutable texture API для GPUI: малый патч renderer при
   отсутствии upstream API, полная загрузка при resize, partial uploads,
   fences и bounded in-flight resources. DMA-BUF import только после проверки
   format/modifier/device и синхронизации, не обещать zero-copy заранее.
4. Независимая гостевая 3D: [QEMU VirtIO GPU](https://www.qemu.org/docs/master/system/devices/virtio/virtio-gpu.html)
   имеет virglrenderer (OpenGL/Venus Vulkan) и rutabaga/gfxstream backend.
   Это не Windows DirectX driver. [viogpu3d PR #943](https://github.com/virtio-win/kvm-guest-drivers-windows/pull/943)
   экспериментальный, не подменять им подписанный viogpudo рабочей ВМ.
   Проверить реальную модель GPU и host drivers; VFIO, SR-IOV, mdev только
   при поддержке оборудования и соответствующих драйверов.
5. Для общего vGPU исследовать переиспользование гостевого стека до создания
   собственного. [WDDM architecture](https://learn.microsoft.com/windows-hardware/drivers/display/windows-vista-and-later-display-driver-model-architecture):
   KMD/UMD, ресурсы, очереди, fences, планирование, paging, reset и D3D DDI.
   [Подписание](https://learn.microsoft.com/windows-hardware/drivers/dashboard/driver-signing-offerings)
   и лицензии — критерии выбора. Secure Boot рабочей ВМ не менять.

## A2.1 — событийная доставка

Один слот с Waker под общей блокировкой заменяет 16-мс опрос кадров. Waker
вызывается после освобождения mutex; старый кадр тоже освобождается вне lock.
Один потребитель получает последнее событие; закрытие Viewer будит ожидающую
задачу и запрещает публикацию. После обработки кадра уступаем executor на 1 мс,
чтобы не монополизировать UI. Таймер 16 мс оставлен для ввода, resize и сводки.
RenderImage, который ни разу не передан render, не требует drop_image.
Между render сохраняется не более одного ранее переданного кадра для release;
при закрытии освобождается и текущий. Полный clone и atlas upload пока остаются.
Сравнить Q50/95/99 с предыдущим снимком 6.6/14.5/15.3 мс, не считать это present latency.

На GTX 1660 SUPER пользователя подтверждены hardware Vulkan 1.4.351, OpenGL 4.6,
NVIDIA 615.78.08 и наличие параметров venus/blob/hostmem/gfxstream-vulkan в QEMU
11.1.2. nvidia-smi показал Velox Desktop 133 МиБ VRAM (один снимок).
Это не подтверждает запуск Venus, импорт DMA-BUF или гостевой Direct3D.
Mesa указывает NVIDIA proprietary 570.86+ в требованиях Venus:
https://docs.mesa3d.org/drivers/venus.html — сначала проверяем нужные extensions
и реальное выполнение тестов на отдельном госте без смены рабочей ВМ.

## A2.2 — экспериментальный плиточный Viewer

`VELOX_VIDEO_TILES=1` включает плитки 256×256 (край обрезан), без переменной
остаётся проверенный full-frame path. Reader сохраняет канонический BGRA,
отмечает все плитки, пересекающие Raw rectangle, и копирует только их.
Снимок содержит identity всех плиток: пропуск промежуточного кадра не теряет
обновления. Буфер каждой новой плитки единожды передаётся GPUI, без второй копии.
Неизменившиеся RenderImage сохраняют ID и могут повторно использовать GPU atlas.
Это не mutable texture и не zero-copy; при полном обновлении копируется весь
экран, число draw элементов растёт, возможны швы при дробном масштабе.
При resize новый набор identity; ранее использованные изображения освобождаются
при render/close. `Rx/clone` теперь в tiles mode означает payload и реально
скопированные байты плиток, C95 — время сборки snapshot. `full/tiles` в статусе.
Проверить одинаковые разрешение и нагрузку в обеих конфигурациях; отдельно
Fit/Pixel/Dynamic/fullscreen, курсор у границ, resize и переподключение.

### Полный refresh при смене разрешения

После `DesktopSize` / `ExtendedDesktopSize` новый framebuffer не содержит
прежних пикселей. Запрашиваем `FramebufferUpdateRequest` с incremental=0
на всю новую область. До полного покрытия Raw rectangles (с учётом пересечений)
не публикуем снимок, оставляя предыдущий кадр. Если ответ неполный, запрашиваем
полное обновление снова; после заполнения возвращаем incremental=1. Такой же
контроль применяется к первому кадру при подключении. Карта покрытия ограничена
MAX_PIXELS и освобождается после полного снимка. Full и tiles используют
одинаковый механизм. Mock UnixStream тестирует оба pseudo-encoding, оба режима
и частичный ответ без зависимости от мыши. Реальный QEMU/Windows требует проверки.

## A3.1 — единая область видеорендеринга

`VELOX_VIDEO_TILES=1 VELOX_VIDEO_CANVAS=1` использует один Canvas и прямые
`Window::paint_image` вызовы вместо дерева div/img на каждую плитку. Координаты
плиток вычисляются в logical pixels из общего origin и масштаба. Ввод, viewport,
RFB, идентичность плиток и освобождение атласа не меняются. Режим `canvas` в
диагностике; P95 — время CPU paint callback, paint — вызовы callback/с, err —
число ошибок paint_image за интервал. Это не время GPU исполнения или present.
Без CANVAS сохраняется плиточный путь; без TILES остаётся full. Сравнить FPS,
C95, RSS, швы и точность мыши. Реальный GPU не проверен CI.

[GPUI Window 0.2.2](https://docs.rs/gpui/0.2.2/src/gpui/window.rs.html#3129)
показывает get_or_insert_with с ключом RenderImage ID и frame index; paint_surface
имеет cfg macos. Canvas не обновляет существующий atlas allocation: A3.2 требует
расширения Linux renderer. Не использовать изменяемые данные за спиной кэша.

## A3.2a — стабильные области атласа (trial)

`python3 scripts/gpui-mutable-atlas.py run --release` готовит изолированный
workspace в target из Cargo archive GPUI 0.2.2, проверяет SHA256 и контекстные
якоря, сохраняет лицензию и исходный Cargo.lock. Патч добавляет явные
paint_video_image / drop_video_image. Stable ID отдельно от immutable revision;
валидируются BGRA, размеры до 256×256, соответствие геометрии и ключа. Повтор
ревизии не загружает пиксели. При изменении ревизии обновляется та же область
атласа. Перед записью/освобождением ждём предыдущий GPU sync point; staging
flush остаётся в Blade. Освобождение удаляет pending uploads и откладывает
уничтожение текстуры до sync. Это консервативный режим, возможен stall на GPU.
Одна область на плитку, не единая mutable texture и не zero-copy. CPU snapshots
и RenderImage ревизии остаются. `VELOX_VIDEO_TILES=1 VELOX_VIDEO_CANVAS=1
VELOX_VIDEO_MUTABLE=1` вместе с patched build; без последней переменной Canvas.
Обычная Cargo сборка не патчит GPUI. `mutable`, A/U/R — allocation/update/reuse
вызовы за интервал, не число физических текстур или GPU completion.
Проверить длительное видео, статичный экран, resize, переподключение, FPS,
RAM/VRAM, err=0 и A близко к нулю при неизменной геометрии. CI не проверяет GPU.
Исходная ревизия GPUI из .cargo_vcs_info: 69e2130295c2649963eb639fc70b4f2ee8ea1624
(dirty); поэтому источник патча — опубликованный crate, не Git checkout.

## A3.2b — отдельная GPU-поверхность

В patched build с VELOX_VIDEO_TILES=1, VELOX_VIDEO_CANVAS=1,
VELOX_VIDEO_MUTABLE=1 и VELOX_VIDEO_SURFACE=1 используется отдельная texture
точного размера framebuffer, зарегистрированная в Blade texture storage.
Обычный atlas allocator не может использовать эту texture. Один sprite
выводит экран, плитки остаются только immutable CPU revisions и upload regions.
Перед выделением проверяются полный row-major grid, координаты, размеры,
длина BGRA и пределы 4096 на сторону / 2560×1600 pixels. При превышении
предела используется mutable tiles. На resize новый stable ID, полное
заполнение texture; предыдущая удаляется через синхронизацию Blade. Удаление
отменяет все pending uploads этой texture, а не только full bounds.
S/U/R — новые отдельные textures / загрузки регионов / reuse регионов.
После первой загрузки S=0 при неизменном размере. Это не число GPU presents.
Сохраняются CPU копии, staging, консервативный GPU wait и RFB. Нет DMA-BUF,
GPU readback или гарантии прироста FPS. Проверить на реальном NVIDIA GPU.

### Выбор видеотранспорта через Desktop preferences

Вместо независимых env используется один VideoMode, переданный явно в RFB и
Viewer. Сохранённое значение не теряется в обычной сборке, effective fallback —
Canvas. При первом запуске без файла возможен импорт старых env; по умолчанию
surface для patched build и canvas для обычного. Патч GPUI остаётся
воспроизводимым; команда build позволяет запускать готовый Rust binary напрямую.

## A4.1 — проверка QEMU D-Bus Display

Изолированный Rust example dbus_probe использует уже закреплённый zbus
5.19.0 с p2p. QEMU запускается отдельно через dbus-run-session, без дисков,
сети, KVM и пользовательского демона. Console_0.RegisterListener получает
Unix FD, обратный канал peer-to-peer экспортирует Listener; принимаем Scanout
и Update, проверяем signed coordinates, размеры, stride, Pixman XRGB/ARGB8888
и длину. CPU буфер плотный BGRA8. Выводятся счётчики и checksum, опционально
PPM. Получение первого Scanout обязательно; Update зависит от активности
гостевого экрана и не является обязательным для успешного smoke.
Нет SHM/DMA-BUF или новых возможностей ввода. Приватная шина нужна только
для smoke; для production предпочтителен QMP add_client с передачей FD,
чтобы не смешивать ВМ под org.qemu. См. https://www.qemu.org/docs/master/interop/dbus-display.html.

### A4.1: восстановление после несогласованного Update

На реальном QEMU получен Update вне последнего Scanout. Известный upstream
дефект `ui/dbus: send a Scanout before the first Update of a new surface`
может объяснять ошибку при смене режима VGA. Probe не расширяет framebuffer
по dirty rectangle: аннулирует кадр, закрывает listener и подключается заново
(до пяти попыток, отдельное состояние), ждёт стабильный Scanout. Ошибки
формата и payload внутри допустимых границ остаются фатальными. Лог включает
версию QEMU, размеры, stride, Pixman format и число resync. Это обход для
smoke, не доказательство корректности всех resize в старом QEMU: обновление
в пределах старой геометрии может быть неотличимо от обычного Update.
Production transport требует исправленного QEMU или надёжной ресинхронизации.

### A4.1: проверка реальных RGB-пикселей

На QEMU 11.1.2 подтверждён переход 640×480 → Update 720×16 → resync →
Scanout 720×400, 77 Update, 0 errors. PPM визуально чёрный: это не проверка
правильности цветов. Smoke теперь собирает временный read-only boot image
из scripts/dbus-vga-pattern.S (GNU binutils) и проверяет 9 RGB точек трёх
горизонтальных полос в VGA mode 13h, допускает double scan. При отсутствии
паттерна переподключается ограниченное число раз, включая случай уменьшения
геометрии без Scanout. Успех требует VGA RGB pattern: PASS. Диски пользователя,
демон, сеть, KVM и основная Windows не задействованы. Это проверка sample
pixels, не полный побайтовый GPU readback.
