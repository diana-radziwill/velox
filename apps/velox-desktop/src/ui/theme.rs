//! Общая палитра и компактные компоненты GPUI.
use crate::Desktop;
use gpui::{
    ClickEvent, Context, Div, ElementId, SharedString, Stateful, Window, div, prelude::*, px, rgb,
};

pub(super) const BACKGROUND: u32 = 0x181818;
pub(super) const SELECTED: u32 = 0x262626;
pub(super) const STROKE: u32 = 0x353535;
pub(super) const TEXT: u32 = 0xcacaca;
pub(super) const MUTED: u32 = 0x858585;
pub(super) const GREEN: u32 = 0x82c997;
pub(super) const RED: u32 = 0xe48282;
pub(super) const AMBER: u32 = 0xe0b36e;
pub(super) const CYAN: u32 = 0x85b8d5;

/// Прозрачная кнопка с цветной обводкой; отключённая не регистрирует action.
pub(super) fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    color: u32,
    enabled: bool,
    cx: &mut Context<Desktop>,
    action: impl Fn(&mut Desktop, &ClickEvent, &mut Window, &mut Context<Desktop>) + 'static,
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
pub(super) fn detail(label: &'static str, value: impl Into<SharedString>) -> Div {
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
pub(super) fn section(label: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .border_1()
        .border_color(rgb(STROKE))
        .child(div().text_color(rgb(CYAN)).child(label))
}
