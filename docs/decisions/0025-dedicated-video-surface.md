# ADR 0025 — отдельная GPU texture для Viewer

Статус: opt-in эксперимент, аппаратная проверка нужна.

- GPUI patch расширяет Blade texture storage отдельным BGRA8 ресурсом точного
  размера. Dedicated flag исключает его из обычного распределения атласа.
  В сцене один PolychromeSprite; существующий shader/clip/opacity сохраняются.
- RFB reader и кэш immutable tiles остаются. Полная сетка revision ID
  валидируется до изменения ресурса, поэтому нет пропуска dirty updates после
  coalescing. Backend загружает только изменившиеся регионы; первый кадр полный.
- Stable identity выдаётся отдельно от плиток, меняется при resize. Старый
  ресурс удаляется перед следующим paint, pending transfers отменяются по ID,
  физическое уничтожение после GPU sync. Staging lifetime как в ADR 0024.
- Ограничение 4096 pixels по стороне и 2560×1600 по площади; выше fallback
  mutable tiles. Не меняем ввод/размеры/гостевые компоненты. Surface opt-in.
- S/U/R — texture allocations, region uploads/reuses. Тесты grid и lifetime
  без GPU; CI не доказывает корректность Vulkan transfer, цвета или present.
- Следующий этап: реальные GPU измерения, GPU readback и синхронизация без
  лишнего wait, затем QEMU D-Bus Display и shared memory.
