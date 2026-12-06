//! Жизненный цикл отдельной GPU texture и единый Canvas sprite.

use super::video_canvas::PaintStats;
use gpui::{Div, ImageId, RenderImage, VideoRegion, Window, canvas, div, prelude::*, px};
use image::{Frame, RgbaImage};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

struct Active {
    id: ImageId,
    dimensions: [u16; 2],
    painted: bool,
}

/// Идентификатор отдельной texture не совпадает с ID плиток.
/// При resize сохраняем только ранее переданный GPU ресурс для release.
#[derive(Default)]
pub(super) struct State {
    enabled: bool,
    active: Option<Active>,
    retired: Vec<ImageId>,
}

impl State {
    /// Выбор режима закреплён на время подключения.
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    /// Активен только при допустимых размерах; иначе mutable tiles fallback.
    pub(super) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Ресурс создаётся на первом paint; resize получает новую identity.
    pub(super) fn update(&mut self, dimensions: Option<[u16; 2]>) {
        let dimensions = dimensions.filter(|&[w, h]| {
            self.enabled
                && w > 0
                && h > 0
                && w <= 4096
                && h <= 4096
                && usize::from(w) * usize::from(h) <= 2560 * 1600
        });
        if self.active.as_ref().map(|active| active.dimensions) == dimensions {
            return;
        }
        if let Some(old) = self.active.take()
            && old.painted
        {
            self.retired.push(old.id);
        }
        self.active = dimensions.map(|dimensions| Active {
            // GPUI выдаёт уникальный ImageId. Этот CPU placeholder никогда
            // не передаётся обычному paint_image и сразу освобождается.
            id: RenderImage::new([Frame::new(RgbaImage::new(1, 1))]).id,
            dimensions,
            painted: false,
        });
    }

    /// Резервирует ресурс для текущего paint без блокировки транспорта.
    pub(super) fn paint_key(&mut self) -> Option<(ImageId, [u16; 2])> {
        let active = self.active.as_mut()?;
        active.painted = true;
        Some((active.id, active.dimensions))
    }

    /// Удаляет прежнюю texture через синхронизированную очередь Blade.
    pub(super) fn release_retired(&mut self, window: &mut Window) {
        for id in self.retired.drain(..) {
            window.drop_video_image(id);
        }
    }
}

/// Рисует один прямоугольник; regions нужны только для dirty uploads.
pub(super) fn element(
    width: f32,
    height: f32,
    id: ImageId,
    dimensions: [u16; 2],
    regions: Vec<VideoRegion>,
    stats: Rc<RefCell<PaintStats>>,
) -> Div {
    div().flex_shrink_0().w(px(width)).h(px(height)).child(
        canvas(
            move |_, _, _| regions,
            move |bounds, regions, window, _| {
                let started = Instant::now();
                let result = window.paint_video_surface(bounds, id, dimensions, &regions);
                let mut stats = stats.borrow_mut();
                let errors = match result {
                    Ok(status) => {
                        stats.record_surface(status);
                        0
                    }
                    Err(error) => {
                        eprintln!("Velox video surface: {error}");
                        1
                    }
                };
                stats.record(started.elapsed().as_secs_f64() * 1000.0, errors);
            },
        )
        .size_full(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::validate_video_regions;
    use std::sync::Arc;

    #[test]
    fn stable_identity_and_bounded_retirement() {
        let mut state = State::new(true);
        state.update(Some([1600, 764]));
        let first = state.paint_key().unwrap().0;
        state.update(Some([1600, 764]));
        assert_eq!(state.paint_key().unwrap().0, first);
        for width in 1601..1700 {
            state.update(Some([width, 764]));
        }
        assert_eq!(state.retired, [first]);
        let second = state.paint_key().unwrap().0;
        assert_ne!(first, second);
        state.update(None);
        assert_eq!(state.retired, [first, second]);
        assert!(!state.is_active());
    }

    #[test]
    fn unsupported_dimensions_use_tiles_fallback() {
        let mut state = State::new(true);
        for dimensions in [[0, 100], [4097, 1], [4096, 4096]] {
            state.update(Some(dimensions));
            assert!(!state.is_active());
        }
        state.update(Some([2560, 1600]));
        assert!(state.is_active());
        assert!(!State::new(false).is_active());
    }

    fn region(x: u16, w: u32) -> VideoRegion {
        VideoRegion {
            origin: [x, 0],
            image: Arc::new(RenderImage::new([Frame::new(RgbaImage::new(w, 1))])),
        }
    }

    #[test]
    fn grid_validation_rejects_missing_overlapping_and_wrong_edge_tiles() {
        assert!(validate_video_regions([257, 1], &[region(0, 256), region(256, 1)]).is_ok());
        assert!(validate_video_regions([257, 1], &[region(0, 256)]).is_err());
        assert!(validate_video_regions([257, 1], &[region(0, 256), region(255, 1)]).is_err());
        assert!(validate_video_regions([257, 1], &[region(0, 256), region(256, 2)]).is_err());
        assert!(validate_video_regions([4097, 1], &[]).is_err());
    }
}
