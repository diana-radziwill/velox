//! Ограниченная статистика времени доставки и копирования видеокадров.

const MAX_SAMPLES: usize = 128;

/// Выборка за диагностический интервал (не более 128 кадров).
pub(super) struct Samples {
    values: Vec<f64>,
}

impl Samples {
    /// Выделяет память один раз при открытии Viewer.
    pub(super) fn new() -> Self {
        Self {
            values: Vec::with_capacity(MAX_SAMPLES),
        }
    }

    /// Сохраняет время в миллисекундах, не увеличивая ёмкость выборки.
    pub(super) fn record(&mut self, millis: f64) {
        if self.values.len() < MAX_SAMPLES {
            self.values.push(millis);
        }
    }

    /// Возвращает nearest-rank p50/p95/p99 и очищает интервал.
    pub(super) fn finish(&mut self) -> Option<[f64; 3]> {
        if self.values.is_empty() {
            return None;
        }
        self.values.sort_unstable_by(f64::total_cmp);
        let count = self.values.len();
        let percentiles = [50usize, 95, 99].map(|p| self.values[(count * p).div_ceil(100) - 1]);
        self.values.clear();
        Some(percentiles)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_and_empty_interval() {
        let mut samples = Samples::new();
        assert_eq!(samples.finish(), None);
        for value in (1..=100).rev() {
            samples.record(f64::from(value));
        }
        assert_eq!(samples.finish(), Some([50.0, 95.0, 99.0]));
        assert_eq!(samples.finish(), None);
        samples.record(7.0);
        assert_eq!(samples.finish(), Some([7.0; 3]));
    }

    #[test]
    fn sample_count_is_bounded() {
        let mut samples = Samples::new();
        for _ in 0..MAX_SAMPLES * 2 {
            samples.record(1.0);
        }
        assert_eq!(samples.values.len(), MAX_SAMPLES);
        assert_eq!(samples.finish(), Some([1.0; 3]));
    }
}
