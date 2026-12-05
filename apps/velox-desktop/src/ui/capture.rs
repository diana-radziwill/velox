//! Независимый индикатор захвата: обновляется только при изменении состояния.
use super::theme::{AMBER, GREEN, MUTED, RED};
use crate::native_viewer::CaptureState;
use gpui::{Context, IntoElement, Render, Window, div, prelude::*, px, rgb};

pub(crate) struct CaptureIndicator {
    state: CaptureState,
}

impl CaptureIndicator {
    /// Изначально ввод принадлежит хосту.
    pub(crate) fn new() -> Self {
        Self {
            state: CaptureState::Free,
        }
    }

    /// Текущее состояние для сравнения без лишних уведомлений.
    pub(crate) fn state(&self) -> CaptureState {
        self.state
    }

    /// Меняет состояние, уведомление выполняет вызывающий компонент.
    pub(crate) fn set_state(&mut self, state: CaptureState) {
        self.state = state;
    }
}

/// Семантический цвет и подпись; полный захват только после Active от Wayland.
fn presentation(state: CaptureState) -> (&'static str, u32) {
    match state {
        CaptureState::Free => ("Linux: ввод свободен", MUTED),
        CaptureState::Pending => ("Windows: ожидание захвата", AMBER),
        CaptureState::Captured => ("Windows: ввод захвачен", GREEN),
        CaptureState::Limited => ("Windows: ограниченный ввод", AMBER),
        CaptureState::Error => ("Ошибка захвата ввода", RED),
    }
}

impl Render for CaptureIndicator {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (label, color) = presentation(self.state);
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .text_size(px(11.))
            .text_color(rgb(color))
            .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(rgb(color)))
            .child(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_confirmed_capture_is_green() {
        assert_eq!(presentation(CaptureState::Captured).1, GREEN);
        for state in [
            CaptureState::Free,
            CaptureState::Pending,
            CaptureState::Limited,
            CaptureState::Error,
        ] {
            assert_ne!(presentation(state).1, GREEN);
        }
    }
}
