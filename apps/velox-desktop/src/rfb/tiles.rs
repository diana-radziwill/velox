//! Инкрементальные снимки CPU framebuffer с плитками 256×256.

use std::sync::{Arc, Mutex};

const EDGE: usize = 256;

/// Неизменяемая геометрия и однократно передаваемый BGRA8 буфер.
/// Только один UI-потребитель может забрать пиксели; reader хранит identity.
pub(crate) struct Tile {
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) width: u16,
    pub(crate) height: u16,
    pixels: Mutex<Option<Vec<u8>>>,
}

impl Tile {
    /// Передаёт владение буфером без повторного копирования в GPUI.
    pub(crate) fn take_pixels(&self) -> Option<Vec<u8>> {
        self.pixels.lock().ok()?.take()
    }
}

/// Состояние reader. Полный снимок содержит identity каждой плитки,
/// поэтому пропуск промежуточного кадра не теряет частичных обновлений.
pub(crate) struct Tiles {
    width: usize,
    height: usize,
    columns: usize,
    current: Vec<Option<Arc<Tile>>>,
    dirty: Vec<bool>,
}

impl Tiles {
    /// Вызывается после проверки размеров framebuffer; первый снимок полный.
    pub(crate) fn new(width: u16, height: u16) -> Self {
        let width = usize::from(width);
        let height = usize::from(height);
        let columns = width.div_ceil(EDGE);
        let count = columns * height.div_ceil(EDGE);
        Self {
            width,
            height,
            columns,
            current: vec![None; count],
            dirty: vec![true; count],
        }
    }

    /// Отмечает плитки, пересекающие уже проверенный Raw rectangle.
    pub(crate) fn mark(&mut self, rect: [u16; 4]) {
        let [x, y, w, h] = rect.map(usize::from);
        if w == 0 || h == 0 {
            return;
        }
        for row in y / EDGE..=(y + h - 1) / EDGE {
            for col in x / EDGE..=(x + w - 1) / EDGE {
                self.dirty[row * self.columns + col] = true;
            }
        }
    }

    /// Копирует только отмеченные плитки, включая обрезанные края.
    /// Возвращает полный набор identity и фактическое число копируемых байт.
    pub(crate) fn snapshot(&mut self, bgra: &[u8]) -> (Vec<Arc<Tile>>, usize) {
        let mut copied = 0;
        for (index, entry) in self.current.iter_mut().enumerate() {
            if !self.dirty[index] {
                continue;
            }
            let x = index % self.columns * EDGE;
            let y = index / self.columns * EDGE;
            let width = EDGE.min(self.width - x);
            let height = EDGE.min(self.height - y);
            let mut pixels = Vec::with_capacity(width * height * 4);
            for row in y..y + height {
                let start = (row * self.width + x) * 4;
                pixels.extend_from_slice(&bgra[start..start + width * 4]);
            }
            copied += pixels.len();
            *entry = Some(Arc::new(Tile {
                x: x as u16,
                y: y as u16,
                width: width as u16,
                height: height as u16,
                pixels: Mutex::new(Some(pixels)),
            }));
            self.dirty[index] = false;
        }
        // Все entries заполнены первым снимком и не удаляются до resize.
        (self.current.iter().flatten().cloned().collect(), copied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_snapshot_covers_partial_edges_and_moves_pixels_once() {
        let mut tiles = Tiles::new(257, 259);
        let bgra = vec![17; 257 * 259 * 4];
        let (snapshot, copied) = tiles.snapshot(&bgra);
        assert_eq!(copied, bgra.len());
        assert_eq!(snapshot.len(), 4);
        let edge = &snapshot[3];
        assert_eq!((edge.x, edge.y, edge.width, edge.height), (256, 256, 1, 3));
        assert_eq!(edge.take_pixels(), Some(vec![17; 12]));
        assert_eq!(edge.take_pixels(), None);
    }

    #[test]
    fn skipped_snapshot_keeps_all_latest_tile_identities() {
        let mut tiles = Tiles::new(512, 512);
        let mut bgra = vec![0; 512 * 512 * 4];
        let (first, _) = tiles.snapshot(&bgra);
        bgra[0] = 77;
        tiles.mark([0, 0, 1, 1]);
        let (skipped, copied) = tiles.snapshot(&bgra);
        assert_eq!(copied, 256 * 256 * 4);
        assert!(!Arc::ptr_eq(&first[0], &skipped[0]));
        tiles.mark([256, 256, 1, 1]);
        let (latest, copied) = tiles.snapshot(&bgra);
        assert_eq!(copied, 256 * 256 * 4);
        assert!(Arc::ptr_eq(&skipped[0], &latest[0]));
        assert!(Arc::ptr_eq(&first[1], &latest[1]));
        assert!(!Arc::ptr_eq(&first[3], &latest[3]));
        assert_eq!(latest[0].take_pixels().unwrap()[0], 77);
    }

    #[test]
    fn dirty_rectangle_crosses_tile_boundaries() {
        let mut tiles = Tiles::new(512, 512);
        let bgra = vec![0; 512 * 512 * 4];
        tiles.snapshot(&bgra);
        tiles.mark([255, 255, 2, 2]);
        assert_eq!(tiles.snapshot(&bgra).1, bgra.len());
        assert_eq!(tiles.snapshot(&bgra).1, 0);
    }
}
