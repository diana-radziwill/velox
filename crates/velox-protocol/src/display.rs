//! Ограниченный запрос разрешения и подтверждение от интерактивного агента.

/// Запрос с корреляцией, точный или ближайший поддерживаемый режим.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayRequest {
    pub serial: u32,
    pub width: u16,
    pub height: u16,
    pub nearest: bool,
}

impl DisplayRequest {
    /// Проверяет границы видеоканала.
    pub fn valid(self) -> bool {
        self.serial != 0 && valid_size(self.width, self.height)
    }
}

/// Результат Windows API, а не подтверждение появления кадра в Viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayResult {
    pub serial: u32,
    pub width: u16,
    pub height: u16,
    pub code: u8,
}

impl DisplayResult {
    /// 1 — применено, 2 — режим недоступен, 3 — ошибка, 4 — отмена/тайм-аут.
    pub fn valid(self) -> bool {
        self.serial != 0
            && match self.code {
                1 => valid_size(self.width, self.height),
                2..=4 => self.width == 0 && self.height == 0,
                _ => false,
            }
    }

    /// Отрицательный ответ без неподтверждённых размеров.
    pub fn failure(serial: u32, code: u8) -> Self {
        Self {
            serial,
            width: 0,
            height: 0,
            code,
        }
    }
}

/// Общие ограничения RFB и гостевого дисплея.
pub fn valid_size(width: u16, height: u16) -> bool {
    (640..=2560).contains(&width) && (480..=1600).contains(&height)
}

/// Оценка близости: относительная ошибка по обеим осям.
pub fn score(request: DisplayRequest, width: u16, height: u16) -> u64 {
    let dx = u64::from(width.abs_diff(request.width)) * u64::from(request.height);
    let dy = u64::from(height.abs_diff(request.height)) * u64::from(request.width);
    dx * dx + dy * dy
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_and_prefers_near_modes() {
        let request = DisplayRequest {
            serial: 1,
            width: 850,
            height: 572,
            nearest: true,
        };
        assert!(request.valid());
        assert!(
            !DisplayRequest {
                width: 0,
                ..request
            }
            .valid()
        );
        assert!(
            !DisplayRequest {
                serial: 0,
                ..request
            }
            .valid()
        );
        assert!(score(request, 800, 600) < score(request, 1280, 800));
        assert!(
            !DisplayResult {
                serial: 1,
                width: 0,
                height: 0,
                code: 1
            }
            .valid()
        );
    }
}
