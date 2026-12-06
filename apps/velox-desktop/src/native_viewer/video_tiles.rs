//! Переиспользование неизменившихся GPUI RenderImage в плиточном Viewer.

use super::video_canvas::{self, PaintStats, PaintTile};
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
}

/// Кэш единственного экрана. Отложенное освобождение ограничено
/// плитками последнего render, а не числом полученных кадров.
#[derive(Default)]
pub(super) struct Cache {
    entries: Vec<Entry>,
    retired: Vec<Arc<RenderImage>>,
    paint: Rc<RefCell<PaintStats>>,
}

impl Cache {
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
                });
                continue;
            }
            let pixels = source.take_pixels().ok_or("плитка уже передана")?;
            let buffer =
                RgbaImage::from_raw(u32::from(source.width), u32::from(source.height), pixels)
                    .ok_or("неверный BGRA размер плитки")?;
            next.push(Entry {
                source,
                image: Arc::new(RenderImage::new([Frame::new(buffer)])),
                rendered: false,
            });
        }
        for (index, old) in self.entries.drain(..).enumerate() {
            if old.rendered
                && !next
                    .get(index)
                    .is_some_and(|entry| Arc::ptr_eq(&entry.source, &old.source))
            {
                self.retired.push(old.image);
            }
        }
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
        for image in self.retired.drain(..) {
            if let Err(error) = window.drop_image(image) {
                eprintln!("Velox Viewer: не удалось освободить GPU-плитку: {error}");
            }
        }
    }

    /// Освобождает все ресурсы при закрытии embedded Viewer.
    pub(super) fn close(&mut self, window: &mut Window) {
        for entry in self.entries.drain(..) {
            if entry.rendered {
                self.retired.push(entry.image);
            }
        }
        self.release_retired(window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rfb::tiles::Tiles;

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
