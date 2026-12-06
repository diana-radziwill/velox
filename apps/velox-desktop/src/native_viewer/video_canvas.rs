//! Прямой GPUI paint для видеоповерхности. Не заменяет GPU atlas.

use super::metrics::Samples;
use gpui::{Bounds, Corners, Div, Pixels, RenderImage, canvas, div, point, prelude::*, px, size};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

/// Неизменяемый снимок ресурса и его прямоугольника в гостевых пикселях.
pub(super) struct PaintTile {
    pub(super) rect: [u16; 4],
    pub(super) image: Arc<RenderImage>,
    #[cfg(velox_mutable_atlas)]
    pub(super) stable: Option<gpui::ImageId>,
}

/// Метрики CPU paint, не GPU upload/present. Живут только на UI thread.
pub(super) struct PaintStats {
    samples: Samples,
    calls: u64,
    errors: u64,
    #[cfg(velox_mutable_atlas)]
    atlas: [u64; 3],
    #[cfg(velox_mutable_atlas)]
    surface: [u64; 3],
}

impl Default for PaintStats {
    fn default() -> Self {
        Self {
            samples: Samples::new(),
            calls: 0,
            errors: 0,
            #[cfg(velox_mutable_atlas)]
            atlas: [0; 3],
            #[cfg(velox_mutable_atlas)]
            surface: [0; 3],
        }
    }
}

impl PaintStats {
    /// Записывает один вызов paint, включая неудачные попытки.
    pub(super) fn record(&mut self, millis: f64, errors: u64) {
        self.samples.record(millis);
        self.calls += 1;
        self.errors += errors;
    }

    /// Учитывает выделение отдельной texture и загрузки её регионов.
    #[cfg(velox_mutable_atlas)]
    pub(super) fn record_surface(&mut self, status: gpui::VideoSurfaceStatus) {
        self.surface[0] += status.allocated;
        self.surface[1] += status.updated;
        self.surface[2] += status.reused;
    }

    /// Возвращает p95 CPU paint, частоту callback и ошибки за интервал.
    pub(super) fn finish(&mut self, elapsed: f64) -> String {
        let p95 = self
            .samples
            .finish()
            .map(|[_, p95, _]| format!("{p95:.2}"))
            .unwrap_or_else(|| "—".into());
        let rate = std::mem::take(&mut self.calls) as f64 / elapsed.max(f64::EPSILON);
        let errors = std::mem::take(&mut self.errors);
        let status = format!(" · P95 {p95}мс · paint {rate:.0}/с err {errors}");
        #[cfg(velox_mutable_atlas)]
        {
            let [allocated, updated, reused] = std::mem::take(&mut self.atlas);
            let [surfaces, uploads, unchanged] = std::mem::take(&mut self.surface);
            if surfaces + uploads + unchanged > 0 {
                return format!("{status} · S/U/R {surfaces}/{uploads}/{unchanged}");
            }
            if allocated + updated + reused > 0 {
                return format!("{status} · A/U/R {allocated}/{updated}/{reused}");
            }
        }
        status
    }
}

/// Все плитки используют общую систему координат одного Canvas.
/// Координаты в logical pixels, масштаб DPI применяет сам GPUI.
fn tile_bounds(origin: [f32; 2], scale: f32, rect: [u16; 4]) -> Bounds<Pixels> {
    let [x, y, w, h] = rect.map(f32::from);
    let left = origin[0] + x * scale;
    let top = origin[1] + y * scale;
    let right = origin[0] + (x + w) * scale;
    let bottom = origin[1] + (y + h) * scale;
    Bounds {
        origin: point(px(left), px(top)),
        size: size(px(right - left), px(bottom - top)),
    }
}

/// Один Canvas вместо отдельных div/img; текущие RenderImage по-прежнему
/// используют GPUI sprite atlas. Прямой paint не означает mutable texture.
pub(super) fn element(
    width: f32,
    height: f32,
    scale: f32,
    tiles: Vec<PaintTile>,
    stats: Rc<RefCell<PaintStats>>,
) -> Div {
    div().flex_shrink_0().w(px(width)).h(px(height)).child(
        canvas(
            move |_, _, _| tiles,
            move |bounds, tiles, window, _| {
                let started = Instant::now();
                let origin = [f32::from(bounds.origin.x), f32::from(bounds.origin.y)];
                let mut errors = 0;
                for tile in tiles {
                    #[cfg(velox_mutable_atlas)]
                    if let Some(stable) = tile.stable {
                        match window.paint_video_image(
                            tile_bounds(origin, scale, tile.rect),
                            stable,
                            tile.image,
                        ) {
                            Ok(kind) => {
                                let index = match kind {
                                    gpui::VideoImageStatus::Allocated => 0,
                                    gpui::VideoImageStatus::Updated => 1,
                                    gpui::VideoImageStatus::Reused => 2,
                                };
                                stats.borrow_mut().atlas[index] += 1;
                            }
                            Err(_) => errors += 1,
                        }
                        continue;
                    }
                    if window
                        .paint_image(
                            tile_bounds(origin, scale, tile.rect),
                            Corners::default(),
                            tile.image,
                            0,
                            false,
                        )
                        .is_err()
                    {
                        errors += 1;
                    }
                }
                stats
                    .borrow_mut()
                    .record(started.elapsed().as_secs_f64() * 1000.0, errors);
            },
        )
        .size_full(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbouring_tiles_share_logical_edges_at_fractional_scale() {
        let origin = [11.25, 7.5];
        let first = tile_bounds(origin, 0.73, [0, 0, 256, 256]);
        let right = tile_bounds(origin, 0.73, [256, 0, 17, 256]);
        let bottom = tile_bounds(origin, 0.73, [0, 256, 256, 9]);
        assert!((f32::from(first.origin.x + first.size.width - right.origin.x)).abs() < 0.001);
        assert!((f32::from(first.origin.y + first.size.height - bottom.origin.y)).abs() < 0.001);
        assert!((f32::from(right.size.width) - 17.0 * 0.73).abs() < 0.001);
        assert!((f32::from(bottom.size.height) - 9.0 * 0.73).abs() < 0.001);
    }

    #[test]
    fn paint_stats_reset_each_interval() {
        let mut stats = PaintStats::default();
        stats.record(0.25, 1);
        stats.record(0.50, 0);
        assert_eq!(stats.finish(2.0), " · P95 0.50мс · paint 1/с err 1");
        assert_eq!(stats.finish(1.0), " · P95 —мс · paint 0/с err 0");
    }
}
