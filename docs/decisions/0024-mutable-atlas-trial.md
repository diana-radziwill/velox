# ADR 0024 — стабильные GPU-области плиток

Статус: эксперимент, не включён в обычную сборку; аппаратная проверка нужна.

- GPUI 0.2.2 и Blade 0.7.1 сохраняются. Патч опубликованного GPUI crate
  проверяет SHA256 и контекст. Сборка из target с отдельным manifest/lock,
  без изменения registry source, рабочего Cargo.lock и лицензии Apache.
- Stable ImageId — только ключ эксклюзивной области video atlas; текущая
  RenderImage revision остаётся immutable и несёт актуальные BGRA bytes.
  Не меняем публичное поле id у RenderImage и не обходим инвалидацию.
- Blade хранит revision по key, проверяет размеры/длину/геометрию, пишет в
  существующий allocation. Старые pending writes удаляются. GPU wait перед
  записью или уничтожением; staging lifetime остаётся в BufferBelt/SyncPoint.
  Это консервативная синхронизация, не финальный pipeline.
- Полноэкранный, tiles и canvas fallback сохраняются. Не меняем RFB, input,
  Guest Agent, QEMU. При resize меняется только identity плиток с другой
  геометрией; retire на close. Не обещаем отсутствие stalls или GPU readback.
- После визуальной проверки и измерения A/U/R исследовать GPU readback,
  отдельную единую texture и сокращение ожиданий через fences/ring.
