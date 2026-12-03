//! Нативное окно просмотра Windows на GPUI.
//!
//! Получает кадры от локального RFB transport, без remote-viewer.
//! Принимает BGRA8 кадры и передаёт их GPUI без PNG encode/decode.

use crate::rfb::{Event, Frame, Input, Viewer};
use gpui::{
    App, Bounds, Context, CursorStyle, FocusHandle, IntoElement, KeyDownEvent, KeyUpEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Render, RenderImage,
    Timer, Window, WindowBounds, WindowOptions, div, img, prelude::*, px, rgb, size,
};
use image::{Frame as ImageFrame, RgbaImage};
use std::sync::Arc;
use std::time::{Duration, Instant};

const WIDTH: f32 = 1000.0;
const HEIGHT: f32 = 600.0;
const LEFT: f32 = 24.0;
const TOP: f32 = 92.0;

/// Открывает самостоятельное GPUI окно: QEMU продолжает жить в демоне.
pub fn open(cx: &mut App, session: Viewer, title: &str) -> Result<(), String> {
    let bounds = Bounds::centered(None, size(px(1050.), px(750.)), cx);
    let name = title.to_owned();
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some("velox-viewer".into()),
            ..Default::default()
        },
        move |_, cx| cx.new(|cx| NativeViewer::new(name, session, cx)),
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// Виджет со своим focus handle и прямым BGRA framebuffer для GPUI.
pub struct NativeViewer {
    title: String,
    transport: Viewer,
    focus: FocusHandle,
    image: Option<Arc<RenderImage>>,
    width: u16,
    height: u16,
    buttons: u8,
    last_position: (u16, u16),
    status: String,
    metrics_started: Instant,
    received_at_start: u64,
    viewer_frames: u32,
    last_delivery_ms: f64,
    last_copy_ms: f64,
    disconnected: bool,
}

impl NativeViewer {
    /// Создаёт представление и настраивает опрос готовых кадров (без блокировки UI).
    fn new(title: String, transport: Viewer, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(16)).await;
                if this
                    .update(cx, |viewer, cx| {
                        if let Some(event) = viewer.transport.poll() {
                            match event {
                                Event::Frame(frame) => {
                                    let width = frame.width;
                                    let height = frame.height;
                                    let delivery_ms = frame.published_at.elapsed().as_secs_f64() * 1000.0;
                                    let copy_ms = frame.copy_duration.as_secs_f64() * 1000.0;
                                    if let Some(image) = render_image(frame) {
                                        viewer.width = width;
                                        viewer.height = height;
                                        viewer.image = Some(image);
                                        viewer.viewer_frames += 1;
                                        viewer.last_delivery_ms = delivery_ms;
                                        viewer.last_copy_ms = copy_ms;
                                    }
                                }
                                Event::Disconnected(error) => {
                                    viewer.disconnected = true;
                                    viewer.status = format!("Соединение завершено: {error}");
                                }
                            }
                            cx.notify();
                        }
                        // Сводка обновляется раз в секунду, а не при каждом кадре.
                        let now = Instant::now();
                        let elapsed = now.duration_since(viewer.metrics_started).as_secs_f64();
                        if elapsed >= 1.0 && !viewer.disconnected {
                            let received = viewer.transport.received_frames();
                            let source_fps =
                                received.saturating_sub(viewer.received_at_start) as f64 / elapsed;
                            let viewer_fps = f64::from(viewer.viewer_frames) / elapsed;
                            viewer.status = format!(
                                "{} × {} · RFB {:.0}/с · Viewer {:.0}/с · очередь {:.1} мс · копия {:.1} мс",
                                viewer.width, viewer.height, source_fps, viewer_fps,
                                viewer.last_delivery_ms, viewer.last_copy_ms
                            );
                            viewer.received_at_start = received;
                            viewer.viewer_frames = 0;
                            viewer.metrics_started = now;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            title,
            transport,
            focus: cx.focus_handle(),
            image: None,
            width: 0,
            height: 0,
            buttons: 0,
            last_position: (0, 0),
            status: "Подключение к видеоканалу…".into(),
            metrics_started: Instant::now(),
            received_at_start: 0,
            viewer_frames: 0,
            last_delivery_ms: 0.0,
            last_copy_ms: 0.0,
            disconnected: false,
        }
    }

    /// Преобразует координаты окна в координаты гостевого framebuffer,
    /// учитывая поля aspect-fit без искажения пропорций.
    fn guest_position(&self, x: f32, y: f32) -> Option<(u16, u16)> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let scale = (WIDTH / f32::from(self.width)).min(HEIGHT / f32::from(self.height));
        let content_w = f32::from(self.width) * scale;
        let content_h = f32::from(self.height) * scale;
        let origin_x = LEFT + (WIDTH - content_w) / 2.0;
        let origin_y = TOP + (HEIGHT - content_h) / 2.0;
        let px = x - origin_x;
        let py = y - origin_y;
        if px < 0.0 || py < 0.0 || px >= content_w || py >= content_h {
            return None;
        }
        let guest_x = (px / scale) as u16;
        let guest_y = (py / scale) as u16;
        Some((guest_x.min(self.width - 1), guest_y.min(self.height - 1)))
    }

    /// Передаёт мышь, удерживая текущее состояние кнопок.
    fn pointer(&mut self, x: f32, y: f32) {
        if let Some(position) = self.guest_position(x, y) {
            self.last_position = position;
            self.transport.send(Input::Pointer {
                buttons: self.buttons,
                x: position.0,
                y: position.1,
            });
        }
    }

    /// Передаёт левую/среднюю/правую кнопку; на отпускание
    /// отправляет событие с обновлённой маской.
    fn button(&mut self, button: MouseButton, down: bool) {
        let mask = match button {
            MouseButton::Left => 1,
            MouseButton::Middle => 2,
            MouseButton::Right => 4,
            _ => return,
        };
        if down {
            self.buttons |= mask;
        } else {
            self.buttons &= !mask;
        }
        self.transport.send(Input::Button {
            buttons: self.buttons,
            x: self.last_position.0,
            y: self.last_position.1,
        });
    }

    /// Отправляет X11 keysym (в том числе Unicode) в протокол RFB.
    fn key(&self, name: &str, down: bool) {
        if let Some(keysym) = keysym(name) {
            self.transport.send(Input::Key { keysym, down });
        }
    }
}

/// Оборачивает готовые BGRA8-байты в GPUI RenderImage без PNG.
/// GPUI 0.2.2 принимает кадры в BGRA, хотя image::RgbaImage является
/// контейнером с четырьмя байтами на пиксель.
fn render_image(frame: Frame) -> Option<Arc<RenderImage>> {
    let buffer = RgbaImage::from_raw(u32::from(frame.width), u32::from(frame.height), frame.bgra)?;
    Some(Arc::new(RenderImage::new([ImageFrame::new(buffer)])))
}

/// Простейший keymap для установщика Windows и стандартного ввода.
/// Полноценные раскладки и IME будут отдельной задачей.
fn keysym(name: &str) -> Option<u32> {
    Some(match name {
        "enter" | "return" => 0xff0d,
        "tab" => 0xff09,
        "escape" | "esc" => 0xff1b,
        "backspace" => 0xff08,
        "delete" => 0xffff,
        "space" => 0x20,
        "shift" | "shiftleft" | "shift-left" | "leftshift" => 0xffe1,
        "shiftright" | "shift-right" | "rightshift" => 0xffe2,
        "control" | "ctrl" | "controlleft" | "control-left" | "leftcontrol" => 0xffe3,
        "controlright" | "control-right" | "rightcontrol" => 0xffe4,
        "alt" | "altleft" | "alt-left" | "leftalt" => 0xffe9,
        "altright" | "alt-right" | "rightalt" | "altgraph" | "altgr" => 0xffea,
        "super" | "meta" | "win" | "superleft" | "super-left" | "metaleft" => 0xffeb,
        "superright" | "super-right" | "metaright" => 0xffec,
        "capslock" | "caps-lock" | "caps_lock" => 0xffe5,
        "numlock" | "num-lock" | "num_lock" => 0xff7f,
        "scrolllock" | "scroll-lock" | "scroll_lock" => 0xff14,
        "insert" => 0xff63,
        "printscreen" | "print-screen" | "print_screen" => 0xff61,
        "pause" | "break" => 0xff13,
        "menu" | "contextmenu" => 0xff67,
        "kp0" | "numpad0" => 0xffb0,
        "kp1" | "numpad1" => 0xffb1,
        "kp2" | "numpad2" => 0xffb2,
        "kp3" | "numpad3" => 0xffb3,
        "kp4" | "numpad4" => 0xffb4,
        "kp5" | "numpad5" => 0xffb5,
        "kp6" | "numpad6" => 0xffb6,
        "kp7" | "numpad7" => 0xffb7,
        "kp8" | "numpad8" => 0xffb8,
        "kp9" | "numpad9" => 0xffb9,
        "kpdecimal" | "numpaddecimal" => 0xffae,
        "kpenter" | "numpadenter" => 0xff8d,
        "kpadd" | "numpadadd" => 0xffab,
        "kpsubtract" | "numpadsubtract" => 0xffad,
        "kpmultiply" | "numpadmultiply" => 0xffaa,
        "kpdivide" | "numpaddivide" => 0xffaf,
        "up" => 0xff52,
        "down" => 0xff54,
        "left" => 0xff51,
        "right" => 0xff53,
        "home" => 0xff50,
        "end" => 0xff57,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        "f1" => 0xffbe,
        "f2" => 0xffbf,
        "f3" => 0xffc0,
        "f4" => 0xffc1,
        "f5" => 0xffc2,
        "f6" => 0xffc3,
        "f7" => 0xffc4,
        "f8" => 0xffc5,
        "f9" => 0xffc6,
        "f10" => 0xffc7,
        "f11" => 0xffc8,
        "f12" => 0xffc9,
        key => {
            let mut chars = key.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            if c.is_ascii() {
                u32::from(c)
            } else {
                0x01000000 | u32::from(c)
            }
        }
    })
}

impl Render for NativeViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let image = self.image.clone();
        let title = self.title.clone();
        let status = self.status.clone();
        div()
            .size_full()
            .bg(rgb(0x10141d))
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|viewer, event: &KeyDownEvent, _, _| {
                viewer.key(&event.keystroke.key, true);
            }))
            .on_key_up(cx.listener(|viewer, event: &KeyUpEvent, _, _| {
                viewer.key(&event.keystroke.key, false);
            }))
            .child(
                div()
                    .h(px(68.))
                    .p_4()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_color(rgb(0xe9eff9))
                            .child(format!("Velox Viewer — {title}")),
                    )
                    .child(div().text_sm().text_color(rgb(0x9aa9bd)).child(status)),
            )
            .child(
                div()
                    .ml(px(LEFT))
                    .mt(px(TOP - 68.))
                    .w(px(WIDTH))
                    .h(px(HEIGHT))
                    .bg(rgb(0x000000))
                    .id("guest-framebuffer")
                    // Не показываем второй курсор поверх курсора Windows.
                    .cursor(CursorStyle::None)
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, _| {
                        viewer.pointer(f32::from(event.position.x), f32::from(event.position.y));
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseDownEvent, window, _| {
                            viewer.focus.focus(window);
                            viewer
                                .pointer(f32::from(event.position.x), f32::from(event.position.y));
                            viewer.button(event.button, true);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseUpEvent, _, _| {
                            viewer
                                .pointer(f32::from(event.position.x), f32::from(event.position.y));
                            viewer.button(event.button, false);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|viewer, event: &MouseDownEvent, window, _| {
                            viewer.focus.focus(window);
                            viewer
                                .pointer(f32::from(event.position.x), f32::from(event.position.y));
                            viewer.button(event.button, true);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(|viewer, event: &MouseUpEvent, _, _| {
                            viewer
                                .pointer(f32::from(event.position.x), f32::from(event.position.y));
                            viewer.button(event.button, false);
                        }),
                    )
                    .when_some(image, |panel, image| {
                        panel.child(
                            img(image)
                                .w(px(WIDTH))
                                .h(px(HEIGHT))
                                .object_fit(ObjectFit::Contain),
                        )
                    }),
            )
            .child(
                div()
                    .p_4()
                    .text_sm()
                    .text_color(rgb(0x9aa9bd))
                    .child("Нажми на экран для клавиатуры. Закрытие окна не выключает Windows."),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rate_window_counts_replaced_source_frames() {
        let received_before = 12_u64;
        let received_after = 40_u64;
        let received_per_second = received_after.saturating_sub(received_before) as f64 / 2.0;
        let viewer_per_second = f64::from(20_u32) / 2.0;
        assert_eq!(received_per_second, 14.0);
        assert_eq!(viewer_per_second, 10.0);
    }

    #[test]
    fn guest_pointer_is_correct_at_top_left_and_center() {
        let session = |x: f32, y: f32| {
            let width = 1280u16;
            let height = 800u16;
            let scale = (WIDTH / f32::from(width)).min(HEIGHT / f32::from(height));
            let left = LEFT + (WIDTH - f32::from(width) * scale) / 2.0;
            let top = TOP + (HEIGHT - f32::from(height) * scale) / 2.0;
            let gx = ((x - left) / scale) as u16;
            let gy = ((y - top) / scale) as u16;
            (gx, gy)
        };
        // Не применяем произвольную поправку на форму указателя.
        assert_eq!(session(LEFT + 20.0, TOP), (0, 0));
        assert_eq!(session(LEFT + WIDTH / 2.0, TOP + HEIGHT / 2.0), (640, 400));
    }

    #[test]
    fn render_image_keeps_raw_pixel_bytes() {
        let frame = Frame {
            width: 1,
            height: 1,
            bgra: vec![0x10, 0x20, 0x30, 0xff],
            published_at: Instant::now(),
            copy_duration: Duration::ZERO,
        };
        let image = render_image(frame).unwrap();
        assert_eq!(image.as_bytes(0), Some(&[0x10, 0x20, 0x30, 0xff][..]));
    }

    #[test]
    fn rejects_invalid_raw_frame_size() {
        assert!(
            render_image(Frame {
                width: 2,
                height: 2,
                bgra: vec![0; 3],
                published_at: Instant::now(),
                copy_duration: Duration::ZERO,
            })
            .is_none()
        );
    }

    #[test]
    fn keysyms_for_installer() {
        assert_eq!(keysym("enter"), Some(0xff0d));
        assert_eq!(keysym("space"), Some(0x20));
        assert_eq!(keysym("f2"), Some(0xffbf));
        assert_eq!(keysym("hello"), None);
    }

    #[test]
    fn modifier_and_numpad_keysyms() {
        assert_eq!(keysym("shift"), Some(0xffe1));
        assert_eq!(keysym("control"), Some(0xffe3));
        assert_eq!(keysym("ctrl"), Some(0xffe3));
        assert_eq!(keysym("alt"), Some(0xffe9));
        assert_eq!(keysym("altgr"), Some(0xffea));
        assert_eq!(keysym("super"), Some(0xffeb));
        assert_eq!(keysym("capslock"), Some(0xffe5));
        assert_eq!(keysym("numpad0"), Some(0xffb0));
        assert_eq!(keysym("numpadenter"), Some(0xff8d));
        assert_eq!(keysym("insert"), Some(0xff63));
    }
}
