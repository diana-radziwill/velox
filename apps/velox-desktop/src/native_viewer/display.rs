//! Локальный режим показа и фоновый IPC дисплея.

use gpui::{AppContext, AsyncApp, Timer};
use std::time::Duration;

pub(crate) mod preference;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Fit,
    Dynamic,
    Pixel,
    Fixed,
}

pub(super) const PRESETS: [(u16, u16); 6] = [
    (1280, 800),
    (1600, 900),
    (1920, 1080),
    (2560, 1440),
    (800, 600),
    (1024, 768),
];

#[derive(Default)]
pub(super) struct Control {
    pub mode: Mode,
    pub preset: usize,
    pub epoch: u64,
    pub busy: bool,
    pub outcome: Option<Result<(u16, u16), String>>,
    pub requested: Option<(u16, u16)>,
    pub before: Option<(u16, u16)>,
}

impl Control {
    pub fn select(&mut self, mode: Mode) {
        self.mode = mode;
        self.epoch = self.epoch.wrapping_add(1);
        self.outcome = None;
        self.requested = None;
        self.before = None;
    }

    /// Выбирает конкретный preset, не перебирая промежуточные режимы.
    pub fn select_fixed(&mut self, preset: usize) {
        if preset < PRESETS.len() {
            self.preset = preset;
            self.select(Mode::Fixed);
        }
    }

    pub fn fixed_size(&self) -> (u16, u16) {
        PRESETS[self.preset]
    }

    pub fn target(&self, dynamic: (u16, u16)) -> Option<(u16, u16)> {
        match self.mode {
            Mode::Fit | Mode::Pixel => None,
            Mode::Dynamic => Some(dynamic),
            Mode::Fixed => Some(self.fixed_size()),
        }
    }

    pub fn status(&self, actual: (u16, u16)) -> String {
        let target = self
            .requested
            .map_or_else(String::new, |(w, h)| format!(" {w}×{h}"));
        match &self.outcome {
            Some(Ok(size))
                if *size == actual
                    && self.before == Some(*size)
                    && self.requested != Some(*size) =>
            {
                format!(
                    " · display{target}: unchanged, nearest {}×{}",
                    size.0, size.1
                )
            }
            Some(Ok(size)) if *size == actual && self.requested != Some(*size) => {
                format!(" · display{target}: nearest {}×{}", size.0, size.1)
            }
            Some(Ok(size)) if *size == actual => {
                format!(" · display {}×{}: applied", size.0, size.1)
            }
            Some(Ok(size)) => format!(" · display {}×{}: guest ACK, waiting RFB", size.0, size.1),
            Some(Err(error)) => format!(" · display{target}: {error}"),
            None if self.busy => format!(" · display{target}: pending"),
            None => String::new(),
        }
    }
}

/// Запрос и проверка результата выполняются вне UI-потока.
pub(super) async fn request(
    cx: &AsyncApp,
    id: String,
    target: (u16, u16),
    nearest: bool,
) -> Result<(u16, u16), String> {
    let vm = id.clone();
    let serial = cx
        .background_spawn(async move { crate::ipc::request_display(&vm, target, nearest) })
        .await?;
    for _ in 0..32 {
        Timer::after(Duration::from_millis(250)).await;
        let vm = id.clone();
        if let Some(size) = cx
            .background_spawn(async move { crate::ipc::display_status(&vm, serial) })
            .await?
        {
            return Ok(size);
        }
    }
    Err("timeout".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unchanged_nearest_is_not_a_resize() {
        let control = Control {
            requested: Some((1434, 638)),
            before: Some((1280, 800)),
            outcome: Some(Ok((1280, 800))),
            ..Control::default()
        };
        assert!(control.status((1280, 800)).contains("unchanged"));
    }

    #[test]
    fn fit_and_pixel_do_not_request_guest_modes() {
        let mut control = Control::default();
        assert_eq!(control.target((800, 600)), None);
        control.select(Mode::Dynamic);
        assert_eq!(control.target((800, 600)), Some((800, 600)));
        control.select(Mode::Pixel);
        assert_eq!(control.target((800, 600)), None);
        control.select(Mode::Fixed);
        assert_eq!(control.target((800, 600)), Some((1280, 800)));
        control.select_fixed(1);
        assert_eq!(control.target((800, 600)), Some((1600, 900)));
        control.select_fixed(usize::MAX);
        assert_eq!(control.fixed_size(), (1600, 900));
    }
}
