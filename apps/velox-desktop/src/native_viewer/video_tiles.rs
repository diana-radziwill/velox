//! Переиспользование неизменившихся GPUI RenderImage в плиточном Viewer.

use super::video_canvas::{self, PaintStats, PaintTile};
#[cfg(velox_mutable_atlas)]
use super::video_surface;
use crate::rfb::tiles::Tile;
use gpui::{Div, ObjectFit, RenderImage, Window, div, img, prelude::*, px};
use image::{Frame, RgbaImage};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

struct Entry {
    source: Arc<Tile>,
    image: Arc<RenderImage>,
    rendered: bool,
    #[cfg(velox_mutable_atlas)]
    stable: gpui::ImageId,
}

/// Кэш единственного экрана. Отложенное освобождение ограничено
/// плитками последнего render, а не числом полученных кадров.
#[derive(Default)]
pub(super) struct Cache {
    entries: Vec<Entry>,
    retired: Vec<Arc<RenderImage>>,
    paint: Rc<RefCell<PaintStats>>,
    #[cfg(velox_mutable_atlas)]
    mutable: bool,
    #[cfg(velox_mutable_atlas)]
    retired_video: Vec<gpui::ImageId>,
    #[cfg(velox_mutable_atlas)]
    surface: video_surface::State,
}

impl Cache {
    /// Создаёт кэш; mutable включается только в patched Canvas.
    pub(super) fn new() -> Self {
        #[cfg(velox_mutable_atlas)]
        let cache = Self {
            mutable: std::env::var("VELOX_VIDEO_MUTABLE").as_deref() == Ok("1")
                && std::env::var("VELOX_VIDEO_TILES").as_deref() == Ok("1")
                && std::env::var("VELOX_VIDEO_CANVAS").as_deref() == Ok("1"),
            surface: video_surface::State::new(
                std::env::var("VELOX_VIDEO_SURFACE").as_deref() == Ok("1")
                    && std::env::var("VELOX_VIDEO_MUTABLE").as_deref() == Ok("1")
                    && std::env::var("VELOX_VIDEO_TILES").as_deref() == Ok("1")
                    && std::env::var("VELOX_VIDEO_CANVAS").as_deref() == Ok("1"),
            ),
            ..Self::default()
        };
        #[cfg(not(velox_mutable_atlas))]
        let cache = Self::default();
        cache
    }

    /// Возвращает фактический выбор backend, а не только значение env.
    pub(super) fn is_mutable(&self) -> bool {
        #[cfg(velox_mutable_atlas)]
        {
            self.mutable
        }
        #[cfg(not(velox_mutable_atlas))]
        {
            false
        }
    }

    /// Отдельная GPU-текстура активна только для поддерживаемых размеров.
    pub(super) fn is_surface(&self) -> bool {
        #[cfg(velox_mutable_atlas)]
        {
            self.surface.is_active()
        }
        #[cfg(not(velox_mutable_atlas))]
        {
            false
        }
    }

    /// Переиспользует identity неизменившихся плиток, новые буферы забирает
    /// из reader без clone. Смена размера создаёт новые identity.
    pub(super) fn apply(&mut self, sources: Vec<Arc<Tile>>) -> Result<(), &'static str> {
        let mut next = Vec::with_capacity(sources.len());
        for (index, source) in sources.into_iter().enumerate() {
            if let Some(entry) = self.entries.get(index)
                && Arc::ptr_eq(&entry.source, &source)
            {
                next.push(Entry {
                    source,
                    image: Arc::clone(&entry.image),
                    rendered: entry.rendered,
                    #[cfg(velox_mutable_atlas)]
                    stable: entry.stable,
                });
                continue;
            }
            let pixels = source.take_pixels().ok_or("плитка уже передана")?;
            let buffer =
                RgbaImage::from_raw(u32::from(source.width), u32::from(source.height), pixels)
                    .ok_or("неверный BGRA размер плитки")?;
            let image = Arc::new(RenderImage::new([Frame::new(buffer)]));
            #[cfg(velox_mutable_atlas)]
            let previous = self
                .entries
                .get(index)
                .filter(|entry| self.mutable && geometry(&entry.source) == geometry(&source));
            next.push(Entry {
                source,
                #[cfg(velox_mutable_atlas)]
                stable: previous.map_or(image.id, |entry| entry.stable),
                image,
                #[cfg(velox_mutable_atlas)]
                rendered: previous.is_some_and(|entry| entry.rendered),
                #[cfg(not(velox_mutable_atlas))]
                rendered: false,
            });
        }
        for (index, old) in self.entries.drain(..).enumerate() {
            #[cfg(velox_mutable_atlas)]
            if self.mutable {
                if old.rendered
                    && !next
                        .get(index)
                        .is_some_and(|entry| entry.stable == old.stable)
                {
                    self.retired_video.push(old.stable);
                }
                continue;
            }
            if old.rendered
                && !next
                    .get(index)
                    .is_some_and(|entry| Arc::ptr_eq(&entry.source, &old.source))
            {
                self.retired.push(old.image);
            }
        }
        #[cfg(velox_mutable_atlas)]
        self.surface.update(next.last().map(|entry| {
            [
                entry.source.x + entry.source.width,
                entry.source.y + entry.source.height,
            ]
        }));
        self.entries = next;
        Ok(())
    }

    /// Отдаёт GPUI единый прямоугольник с плитками в локальных координатах.
    /// Геометрия ввода по-прежнему вычисляется по всему framebuffer.
    pub(super) fn element(&mut self, width: f32, height: f32, scale: f32) -> Option<Div> {
        if self.entries.is_empty() {
            return None;
        }
        let mut panel = div().relative().flex_shrink_0().w(px(width)).h(px(height));
        for entry in &mut self.entries {
            let tile = &entry.source;
            panel = panel.child(
                div()
                    .absolute()
                    .left(px(f32::from(tile.x) * scale))
                    .top(px(f32::from(tile.y) * scale))
                    .child(
                        img(Arc::clone(&entry.image))
                            .w(px(f32::from(tile.width) * scale))
                            .h(px(f32::from(tile.height) * scale))
                            .object_fit(ObjectFit::Contain),
                    ),
            );
            entry.rendered = true;
        }
        Some(panel)
    }

    /// Отдельный paint path: один layout element на весь framebuffer.
    pub(super) fn canvas_element(&mut self, width: f32, height: f32, scale: f32) -> Option<Div> {
        if self.entries.is_empty() {
            return None;
        }
        #[cfg(velox_mutable_atlas)]
        if let Some((id, dimensions)) = self.surface.paint_key() {
            let regions = self
                .entries
                .iter()
                .map(|entry| gpui::VideoRegion {
                    origin: [entry.source.x, entry.source.y],
                    image: Arc::clone(&entry.image),
                })
                .collect();
            return Some(video_surface::element(
                width,
                height,
                id,
                dimensions,
                regions,
                Rc::clone(&self.paint),
            ));
        }
        let mut tiles = Vec::with_capacity(self.entries.len());
        for entry in &mut self.entries {
            tiles.push(PaintTile {
                rect: [
                    entry.source.x,
                    entry.source.y,
                    entry.source.width,
                    entry.source.height,
                ],
                image: Arc::clone(&entry.image),
                #[cfg(velox_mutable_atlas)]
                stable: self.mutable.then_some(entry.stable),
            });
            // Как и у img, консервативно считаем переданное сцене изображение
            // использованным, даже если окно в итоге не было отрисовано.
            entry.rendered = true;
        }
        Some(video_canvas::element(
            width,
            height,
            scale,
            tiles,
            Rc::clone(&self.paint),
        ))
    }

    /// Забирает статистику CPU paint за диагностический интервал.
    pub(super) fn paint_status(&mut self, elapsed: f64) -> String {
        self.paint.borrow_mut().finish(elapsed)
    }

    /// Удаляет только ранее использованные atlas entries.
    pub(super) fn release_retired(&mut self, window: &mut Window) {
        #[cfg(velox_mutable_atlas)]
        self.surface.release_retired(window);
        #[cfg(velox_mutable_atlas)]
        for id in self.retired_video.drain(..) {
            window.drop_video_image(id);
        }
        for image in self.retired.drain(..) {
            if let Err(error) = window.drop_image(image) {
                eprintln!("Velox Viewer: не удалось освободить GPU-плитку: {error}");
            }
        }
    }

    /// Освобождает все ресурсы при закрытии embedded Viewer.
    pub(super) fn close(&mut self, window: &mut Window) {
        #[cfg(velox_mutable_atlas)]
        self.surface.update(None);
        for entry in self.entries.drain(..) {
            if entry.rendered {
                #[cfg(velox_mutable_atlas)]
                if self.mutable {
                    self.retired_video.push(entry.stable);
                    continue;
                }
                self.retired.push(entry.image);
            }
        }
        self.release_retired(window);
    }
}

/// Геометрия входит в identity GPU-области; при resize края меняются.
#[cfg(velox_mutable_atlas)]
fn geometry(tile: &Tile) -> [u16; 4] {
    [tile.x, tile.y, tile.width, tile.height]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rfb::tiles::Tiles;

    #[cfg(velox_mutable_atlas)]
    #[test]
    fn mutable_cache_keeps_stable_id_and_retires_changed_geometry() {
        let mut source = Tiles::new(256, 256);
        let pixels = vec![0; 256 * 256 * 4];
        let mut cache = Cache {
            mutable: true,
            ..Cache::default()
        };
        cache.apply(source.snapshot(&pixels).0).unwrap();
        let stable = cache.entries[0].stable;
        let old_revision = cache.entries[0].image.id;
        cache.entries[0].rendered = true;
        source.mark([0, 0, 1, 1]);
        cache.apply(source.snapshot(&pixels).0).unwrap();
        assert_eq!(cache.entries[0].stable, stable);
        assert_ne!(cache.entries[0].image.id, old_revision);
        assert!(cache.entries[0].rendered);
        assert!(cache.retired_video.is_empty());
        let mut resized = Tiles::new(255, 256);
        cache
            .apply(resized.snapshot(&vec![0; 255 * 256 * 4]).0)
            .unwrap();
        assert_ne!(cache.entries[0].stable, stable);
        assert_eq!(cache.retired_video, [stable]);
    }

    #[test]
    fn unchanged_image_is_reused_and_unrendered_updates_do_not_accumulate() {
        let mut source = Tiles::new(512, 256);
        let pixels = vec![0; 512 * 256 * 4];
        let mut cache = Cache::default();
        cache.apply(source.snapshot(&pixels).0).unwrap();
        let unchanged = Arc::clone(&cache.entries[1].image);
        cache.entries[0].rendered = true;
        for _ in 0..10 {
            source.mark([0, 0, 1, 1]);
            cache.apply(source.snapshot(&pixels).0).unwrap();
        }
        assert!(Arc::ptr_eq(&unchanged, &cache.entries[1].image));
        assert_eq!(cache.retired.len(), 1);
    }
}
