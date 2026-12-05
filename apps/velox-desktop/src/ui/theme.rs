//! Общая палитра и компактные компоненты GPUI.
use gpui::{
    ClickEvent, Context, Div, ElementId, SharedString, Stateful, Window, div, prelude::*, px, rgb,
};

pub(crate) const BACKGROUND: u32 = 0x181818;
pub(crate) const SELECTED: u32 = 0x262626;
pub(crate) const STROKE: u32 = 0x353535;
pub(crate) const TEXT: u32 = 0xcacaca;
pub(crate) const MUTED: u32 = 0x858585;
pub(crate) const GREEN: u32 = 0x82c997;
pub(crate) const RED: u32 = 0xe48282;
pub(crate) const AMBER: u32 = 0xe0b36e;
pub(crate) const CYAN: u32 = 0x85b8d5;

/// Прозрачная кнопка с цветной обводкой; отключённая не регистрирует action.
pub(crate) fn button<T: 'static>(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    color: u32,
    enabled: bool,
    cx: &mut Context<T>,
    action: impl Fn(&mut T, &ClickEvent, &mut Window, &mut Context<Desktop>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py_0p5()
        .border_1()
        .rounded_sm()
        .border_color(rgb(if enabled { color } else { STROKE }))
        .text_color(rgb(if enabled { color } else { MUTED }))
        .text_size(px(12.))
        .child(label.into())
        .when(enabled, |b| {
            b.cursor_pointer()
                .hover(|s| s.border_color(rgb(TEXT)).text_color(rgb(TEXT)))
                .on_click(cx.listener(action))
        })
}

/// Строка параметра без тяжёлой карточки.
pub(crate) fn detail(label: &'static str, value: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .gap_3()
        .items_start()
        .child(
            div()
                .w(px(140.))
                .flex_shrink_0()
                .text_color(rgb(MUTED))
                .child(label),
        )
        .child(div().min_w(px(0.)).child(value.into()))
}

/// Группа параметров с тонким разделителем.
pub(crate) fn section(label: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .border_1()
        .border_color(rgb(STROKE))
        .child(div().text_color(rgb(CYAN)).child(label))
}
