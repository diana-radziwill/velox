//! Ограниченный буфер обмена: только непустой Unicode-текст, без NUL.

use crate::MAX_CLIPBOARD;

/// Проверяет размер UTF-8 и совместимость с CF_UNICODETEXT.
pub fn valid(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_CLIPBOARD && !text.contains('\0')
}

/// Состояние наблюдателя. При включении существующий clipboard — baseline.
/// Входящий текст подавляет обратную отправку; смена содержимого после этого
/// снова считается локальным изменением.
#[derive(Default)]
pub struct Tracker {
    baseline: Option<Option<String>>,
}

impl Tracker {
    /// Сбрасывает baseline при отключении/смене сессии.
    pub fn reset(&mut self) {
        self.baseline = None;
    }

    /// Возвращает только новое допустимое содержимое, не начальный snapshot.
    pub fn observe(&mut self, current: Option<String>) -> Option<String> {
        let current = current.filter(|text| valid(text));
        let changed = self.baseline.as_ref().is_some_and(|old| old != &current);
        self.baseline = Some(current.clone());
        if changed { current } else { None }
    }

    /// Запоминает успешно применённое входящее значение.
    pub fn applied(&mut self, text: String) {
        self.baseline = Some(Some(text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_echo_and_reset() {
        let mut tracker = Tracker::default();
        assert_eq!(tracker.observe(Some("old".into())), None);
        assert_eq!(tracker.observe(Some("новый".into())), Some("новый".into()));
        assert_eq!(tracker.observe(Some("новый".into())), None);
        tracker.applied("remote".into());
        assert_eq!(tracker.observe(Some("remote".into())), None);
        tracker.reset();
        assert_eq!(tracker.observe(Some("secret".into())), None);
    }
}
