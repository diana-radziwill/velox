//! Физический ввод Wayland: evdev -> QEMU RFB ExtendedKeyEvent.

/// Преобразует Linux evdev в QEMU key number (XT set 1, E0 -> старший бит).
/// Не использует символы, раскладку или XKB offset +8.
pub(super) fn qnum(code: u32) -> Option<u32> {
    Some(match code {
        1..=83 | 86..=88 => code,
        84 | 99 => 0x54,
        96 => 0x9c,
        97 => 0x9d,
        98 => 0xb5,
        100 => 0xb8,
        102 => 0xc7,
        103 => 0xc8,
        104 => 0xc9,
        105 => 0xcb,
        106 => 0xcd,
        107 => 0xcf,
        108 => 0xd0,
        109 => 0xd1,
        110 => 0xd2,
        111 => 0xd3,
        119 => 0xc6,
        125 => 0xdb,
        126 => 0xdc,
        127 | 139 => 0xdd,
        _ => return None,
    })
}

/// Состояние отправленных гостю физических клавиш. Повтор делает сама ОС.
#[derive(Default)]
pub(super) struct PressedKeys {
    keys: Vec<u32>,
}

impl PressedKeys {
    /// Возвращает событие только для нового нажатия или известного отпускания.
    pub(super) fn change(&mut self, evdev: u32, down: bool) -> Option<(u32, bool)> {
        let code = qnum(evdev)?;
        let existing = self.keys.iter().position(|key| *key == code);
        match (down, existing) {
            (true, None) => self.keys.push(code),
            (false, Some(index)) => {
                self.keys.remove(index);
            }
            _ => return None,
        }
        Some((code, down))
    }

    /// Отпускает клавиши в обратном порядке, в том числе модификаторы.
    pub(super) fn release(&mut self) -> impl Iterator<Item = (u32, bool)> + '_ {
        self.keys.drain(..).rev().map(|code| (code, false))
    }

    /// Количество переданных, но ещё не отпущенных клавиш.
    pub(super) fn len(&self) -> usize {
        self.keys.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_and_digits_use_evdev_without_xkb_offset() {
        let mut keys = PressedKeys::default();
        assert_eq!(keys.change(42, true), Some((0x2a, true)));
        for code in 2..=11 {
            assert_eq!(keys.change(code, true), Some((code, true)));
            assert_eq!(keys.change(code, false), Some((code, false)));
        }
        assert_eq!(keys.change(42, false), Some((0x2a, false)));
        assert_eq!(keys.len(), 0);
    }

    #[test]
    fn modifiers_are_independent_and_extended_keys_are_encoded() {
        let mut keys = PressedKeys::default();
        assert_eq!(keys.change(42, true), Some((0x2a, true)));
        assert_eq!(keys.change(54, true), Some((0x36, true)));
        assert_eq!(keys.change(97, true), Some((0x9d, true)));
        assert_eq!(keys.change(100, true), Some((0xb8, true)));
        assert_eq!(keys.change(125, true), Some((0xdb, true)));
        assert_eq!(keys.change(15, true), Some((0x0f, true)));
        assert_eq!(
            keys.release().collect::<Vec<_>>(),
            [
                (0x0f, false),
                (0xdb, false),
                (0xb8, false),
                (0x9d, false),
                (0x36, false),
                (0x2a, false)
            ]
        );
    }

    #[test]
    fn duplicate_down_and_unmatched_up_are_ignored() {
        let mut keys = PressedKeys::default();
        assert_eq!(keys.change(30, false), None);
        assert_eq!(keys.change(30, true), Some((30, true)));
        assert_eq!(keys.change(30, true), None);
        assert_eq!(keys.change(30, false), Some((30, false)));
        assert_eq!(keys.change(30, false), None);
        assert_eq!(keys.change(9999, true), None);
    }

    #[test]
    fn navigation_keypad_and_special_keys() {
        assert_eq!(qnum(96), Some(0x9c));
        assert_eq!(qnum(98), Some(0xb5));
        assert_eq!(qnum(111), Some(0xd3));
        assert_eq!(qnum(99), Some(0x54));
        assert_eq!(qnum(119), Some(0xc6));
        assert_eq!(qnum(87), Some(0x57));
        assert_eq!(qnum(88), Some(0x58));
    }
}
