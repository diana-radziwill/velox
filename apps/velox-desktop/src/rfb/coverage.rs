//! Проверка полноты framebuffer после подключения и смены разрешения.

/// Покрытие пикселей нового framebuffer. Используется только до первого
/// полного снимка; размеры и координаты проверены RFB-reader.
pub(super) struct Coverage {
    width: usize,
    missing: usize,
    seen: Vec<bool>,
}

impl Coverage {
    /// Создаёт карту неполученных пикселей с ограничением площади reader.
    pub(super) fn new(width: u16, height: u16) -> Self {
        let width = usize::from(width);
        let missing = width * usize::from(height);
        Self {
            width,
            missing,
            seen: vec![false; missing],
        }
    }

    /// Учитывает только новые пиксели, в том числе пересекающиеся rectangles.
    pub(super) fn mark(&mut self, rect: [u16; 4]) {
        let [x, y, w, h] = rect.map(usize::from);
        for row in y..y + h {
            let start = row * self.width + x;
            let pixels = &mut self.seen[start..start + w];
            self.missing -= pixels.iter().filter(|&&seen| !seen).count();
            pixels.fill(true);
        }
    }

    /// Разрешает публикацию только после получения всех пикселей.
    pub(super) fn is_complete(&self) -> bool {
        self.missing == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_rectangles_do_not_hide_missing_pixels() {
        let mut coverage = Coverage::new(4, 3);
        coverage.mark([0, 0, 4, 2]);
        coverage.mark([0, 0, 4, 2]);
        coverage.mark([0, 2, 3, 1]);
        assert!(!coverage.is_complete());
        coverage.mark([3, 2, 1, 1]);
        assert!(coverage.is_complete());
        coverage.mark([0, 0, 4, 3]);
        assert!(coverage.is_complete());
    }
}
