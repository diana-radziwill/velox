//! Нативное окно просмотра Windows на GPUI.
//!
//! Получает кадры от локального RFB transport, без remote-viewer.
//! Принимает BGRA8 кадры и передаёт их GPUI без PNG encode/decode.

pub(crate) mod display;
mod keyboard;
mod language;
mod metrics;
mod side_mouse;
mod video_canvas;
#[cfg(velox_mutable_atlas)]
mod video_surface;
mod video_tiles;
mod wayland_input;

use crate::rfb::{Event, Frame, Input, Viewer};
use crate::ui::capture::CaptureIndicator;
use crate::ui::theme::{CYAN, MUTED, TEXT, button};
use display::{
    Control, Mode,
    preference::{self, Preference},
};
use gpui::{
    App, Bounds, Context, CursorStyle, Entity, FocusHandle, IntoElement, KeyDownEvent, KeyUpEvent,
    Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit,
    Render, RenderImage, ScrollDelta, ScrollWheelEvent, Timer, Window, WindowBounds, WindowOptions,
    div, img, prelude::*, px, rgb, size,
};
use image::{Frame as ImageFrame, RgbaImage};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_input::WaylandKeyboard;

const VIEWPORT_MARGIN: f32 = 24.0;
const HEADER_HEIGHT: f32 = 68.0;
/// Заголовок: режимы отображения и две строки диагностики.
const EMBEDDED_HEADER_HEIGHT: f32 = 64.0;
const FOOTER_HEIGHT: f32 = 24.0;

/// Подтверждённое состояние захвата, независимо от отображения и кадров.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureState {
    Free,
    Pending,
    Captured,
    Limited,
    Error,
}

/// Фактический прямоугольник под изображение, в координатах окна GPUI.
/// Геометрия для событий мыши и изображений рассчитывается одинаково.
#[derive(Clone, Copy, Debug)]
struct Viewport {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

impl Viewport {
    /// Отводит место под заголовок, нижнюю подсказку и поля окна.
    fn from_window(window_width: f32, window_height: f32) -> Self {
        Self {
            left: VIEWPORT_MARGIN,
            top: HEADER_HEIGHT + VIEWPORT_MARGIN,
            width: (window_width - 2.0 * VIEWPORT_MARGIN).max(1.0),
            height: (window_height - HEADER_HEIGHT - VIEWPORT_MARGIN - FOOTER_HEIGHT).max(1.0),
        }
    }

    /// Встроенный Viewer использует всю рабочую область после заголовка; статус в общем footer.
    fn from_region(left: f32, top: f32, width: f32, height: f32, header: f32) -> Self {
        Self {
            left,
            top: top + header,
            width: width.max(1.0),
            height: (height - header).max(1.0),
        }
    }

    /// Возвращает безопасный размер запроса, сохраняя соотношение сторон окна.
    fn requested_resolution(self) -> (u16, u16) {
        let fit = (2560.0 / self.width).min(1600.0 / self.height).min(1.0);
        let w = (self.width * fit).round().clamp(640.0, 2560.0) as u16;
        let h = (self.height * fit).round().clamp(480.0, 1600.0) as u16;
        (w & !1, h & !1)
    }

    /// Масштаб Fit, общий для изображения и ввода.
    fn fit_scale(self, guest_width: u16, guest_height: u16) -> f32 {
        (self.width / f32::from(guest_width.max(1)))
            .min(self.height / f32::from(guest_height.max(1)))
    }

    /// Преобразует координаты окна в координаты гостя, исключая letterbox-поля.
    #[cfg(test)]
    fn guest_position(
        self,
        x: f32,
        y: f32,
        guest_width: u16,
        guest_height: u16,
    ) -> Option<(u16, u16)> {
        self.guest_position_scaled(
            x,
            y,
            guest_width,
            guest_height,
            self.fit_scale(guest_width, guest_height),
        )
    }

    /// Учитывает центрированное изображение, crop и DPI для Pixel Perfect.
    fn guest_position_scaled(
        self,
        x: f32,
        y: f32,
        guest_width: u16,
        guest_height: u16,
        scale: f32,
    ) -> Option<(u16, u16)> {
        if guest_width == 0
            || guest_height == 0
            || scale <= 0.0
            || x < self.left
            || y < self.top
            || x >= self.left + self.width
            || y >= self.top + self.height
        {
            return None;
        }
        let content_width = f32::from(guest_width) * scale;
        let content_height = f32::from(guest_height) * scale;
        let left = self.left + (self.width - content_width) / 2.0;
        let top = self.top + (self.height - content_height) / 2.0;
        let local_x = x - left;
        let local_y = y - top;
        if local_x < 0.0 || local_y < 0.0 || local_x >= content_width || local_y >= content_height {
            return None;
        }
        let gx = (local_x / scale) as u16;
        let gy = (local_y / scale) as u16;
        Some((gx.min(guest_width - 1), gy.min(guest_height - 1)))
    }
}

/// Открывает самостоятельное GPUI окно: QEMU продолжает жить в демоне.
pub fn open(
    cx: &mut App,
    session: Viewer,
    title: &str,
    preference: Preference,
    settings: crate::preferences::Preferences,
) -> Result<(), String> {
    let bounds = Bounds::centered(None, size(px(1050.), px(750.)), cx);
    let name = title.to_owned();
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some("velox-viewer".into()),
            ..Default::default()
        },
        move |_, cx| cx.new(|cx| NativeViewer::new(name, session, preference, settings, cx)),
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// Виджет со своим focus handle и прямым BGRA framebuffer для GPUI.
pub struct NativeViewer {
    title: String,
    transport: Viewer,
    focus: FocusHandle,
    raw_keyboard: Option<WaylandKeyboard>,
    raw_keyboard_initialized: bool,
    /// Если пришлось использовать GPUI, не меняем маршрут до выхода из изображения.
    fallback_locked: bool,
    capture_indicator: Entity<CaptureIndicator>,
    language: language::Handle,
    image: Option<Arc<RenderImage>>,
    /// GPUI хранит изображения в GPU-атласе, даже после удаления Arc.
    /// Каждую использованную текстуру нужно явно удалить через Window::drop_image.
    images_to_drop: Vec<Arc<RenderImage>>,
    image_rendered: bool,
    tiles: video_tiles::Cache,
    canvas_video: bool,
    tiled_video: bool,
    width: u16,
    height: u16,
    buttons: u8,
    /// Фактически отправленные гостю модификаторы, отдельно от GPUI.
    sent_modifiers: Modifiers,
    /// Физические клавиши, нажатые в госте: отпускаются при выходе мыши.
    pressed_keys: BTreeMap<String, (u32, Option<u32>)>,
    /// Захват обычного ввода ограничен видимой областью гостевого экрана.
    guest_hovered: bool,
    /// Диагностика фактического получения GPUI событий колеса.
    wheel_events: u64,
    wheel_ticks: u64,
    /// Накопление дробных дельт колеса/тачпада в единицах RFB-щелчков.
    wheel_remainder: (f32, f32),
    last_position: (u16, u16),
    viewport: Viewport,
    /// Границы вложенной рабочей области; None для отдельного окна.
    embedded_region: Option<(f32, f32, f32, f32)>,
    resize_changed_at: Instant,
    pending_resolution: Option<(u16, u16)>,
    last_requested_resolution: Option<(u16, u16)>,
    display: Control,
    fixed_menu: bool,
    image_scale: f32,
    status: String,
    metrics_started: Instant,
    video_at_start: crate::rfb::VideoSnapshot,
    viewer_frames: u32,
    delivery_samples: metrics::Samples,
    copy_samples: metrics::Samples,
    disconnected: bool,
}

impl NativeViewer {
    /// Создаёт представление с событийным видеоканалом и отдельным таймером ввода.
    pub(crate) fn new(
        title: String,
        transport: Viewer,
        preference: Preference,
        settings: crate::preferences::Preferences,
        cx: &mut Context<Self>,
    ) -> Self {
        let events = transport.events();
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let disconnected = matches!(&event, Event::Disconnected(_));
                if this
                    .update(cx, |viewer, cx| viewer.receive_video(event, cx))
                    .is_err()
                    || disconnected
                {
                    break;
                }
                // Даём executor обработать ввод и render при непрерывном потоке.
                // Это уступка после кадра, а не периодический опрос транспорта.
                Timer::after(Duration::from_millis(1)).await;
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(16)).await;
                if this
                    .update(cx, |viewer, cx| {
                        if viewer.disconnected {
                            return;
                        }
                        let surface_lost = viewer.raw_keyboard.as_mut()
                            .is_some_and(|raw| raw.poll(&viewer.transport));
                        if surface_lost {
                            viewer.release_guest_input();
                        }
                        viewer.refresh_keyboard();
                        viewer.sync_capture_indicator(cx);
                        // Debounce: не отправляем запросы на каждом пикселе drag-resize.
                        if !viewer.display.busy
                            && let Some(target) = viewer.pending_resolution
                            && viewer.resize_changed_at.elapsed() >= Duration::from_millis(350)
                            && viewer.width > 0 && viewer.height > 0
                        {
                            viewer.pending_resolution = None;
                            if viewer.last_requested_resolution != Some(target) {
                                viewer.last_requested_resolution = Some(target);
                                if (viewer.width, viewer.height) != target {
                                    viewer.request_display(target, cx);
                                }
                            }
                        }
                        // Сводка обновляется раз в секунду, а не при каждом кадре.
                        let now = Instant::now();
                        let elapsed = now.duration_since(viewer.metrics_started).as_secs_f64();
                        if elapsed >= 1.0 && !viewer.disconnected {
                            let video = viewer.transport.video_snapshot();
                            let previous = viewer.video_at_start;
                            let source_fps =
                                video.received.saturating_sub(previous.received) as f64 / elapsed;
                            let replaced = video.replaced.saturating_sub(previous.replaced);
                            let raw_rate = video.raw_bytes.saturating_sub(previous.raw_bytes) as f64
                                / elapsed / 1048576.0;
                            let copy_rate = video.copied_bytes.saturating_sub(previous.copied_bytes) as f64
                                / elapsed / 1048576.0;
                            let delivery = viewer.delivery_samples.finish()
                                .map(|[p50, p95, p99]| format!("{p50:.1}/{p95:.1}/{p99:.1}"))
                                .unwrap_or_else(|| "—".into());
                            let copy = viewer.copy_samples.finish()
                                .map(|[_, p95, _]| format!("{p95:.1}"))
                                .unwrap_or_else(|| "—".into());
                            let viewer_fps = f64::from(viewer.viewer_frames) / elapsed;
                            let resolution_status = viewer.display.status((viewer.width, viewer.height));
                            let video_mode = if viewer.tiles.is_surface() {
                                "surface"
                            } else if viewer.tiles.is_mutable() {
                                "mutable"
                            } else if viewer.canvas_video {
                                "canvas"
                            } else if viewer.tiled_video {
                                "tiles"
                            } else {
                                "full"
                            };
                            let paint_status = if viewer.canvas_video {
                                viewer.tiles.paint_status(elapsed)
                            } else {
                                String::new()
                            };
                            let process_memory = process_rss_mib()
                                .map(|mib| format!(" · RAM {mib} МиБ"))
                                .unwrap_or_default();
                            viewer.status = format!(
                                "{}×{} · {video_mode} · RFB {:.0}/с · Viewer {:.0}/с · Q50/95/99 {}мс · C95 {}мс · Rx/clone {:.1}/{:.1} МиБ/с · drop {}{}{}{paint_status}",
                                viewer.width, viewer.height, source_fps, viewer_fps,
                                delivery, copy, raw_rate, copy_rate, replaced, process_memory, resolution_status
                            );
                            viewer.video_at_start = video;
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
        let mode = settings.video.effective();
        let language = language::Handle::start(title.clone(), settings.keyboard);
        Self {
            title,
            transport,
            language,
            focus: cx.focus_handle(),
            raw_keyboard: None,
            raw_keyboard_initialized: false,
            fallback_locked: false,
            capture_indicator: cx.new(|_| CaptureIndicator::new()),
            image: None,
            images_to_drop: Vec::new(),
            image_rendered: false,
            tiles: video_tiles::Cache::new(mode),
            canvas_video: mode.canvas(),
            tiled_video: mode.tiled(),
            width: 0,
            height: 0,
            buttons: 0,
            sent_modifiers: Modifiers::none(),
            pressed_keys: BTreeMap::new(),
            guest_hovered: false,
            wheel_events: 0,
            wheel_ticks: 0,
            wheel_remainder: (0.0, 0.0),
            last_position: (0, 0),
            viewport: Viewport::from_window(1050.0, 750.0),
            embedded_region: None,
            resize_changed_at: Instant::now(),
            pending_resolution: None,
            last_requested_resolution: None,
            display: preference.control(),
            fixed_menu: false,
            image_scale: 1.0,
            status: "Подключение к видеоканалу…".into(),
            metrics_started: Instant::now(),
            video_at_start: crate::rfb::VideoSnapshot::default(),
            viewer_frames: 0,
            delivery_samples: metrics::Samples::new(),
            copy_samples: metrics::Samples::new(),
            disconnected: false,
        }
    }

    /// Применяет последнее событие видеоканала независимо от таймера ввода.
    fn receive_video(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Frame(frame) => {
                let width = frame.width;
                let height = frame.height;
                let delivery_ms = frame.published_at.elapsed().as_secs_f64() * 1000.0;
                let copy_ms = frame.copy_duration.as_secs_f64() * 1000.0;
                if let Some(image) = render_image(frame) {
                    if (self.width, self.height) != (width, height) {
                        self.release_guest_input();
                    }
                    self.width = width;
                    self.height = height;
                    replace_video_image(
                        &mut self.image,
                        &mut self.image_rendered,
                        &mut self.images_to_drop,
                        image,
                    );
                    self.viewer_frames += 1;
                    self.delivery_samples.record(delivery_ms);
                    self.copy_samples.record(copy_ms);
                }
            }
            Event::TiledFrame(frame) => {
                let delivery_ms = frame.published_at.elapsed().as_secs_f64() * 1000.0;
                let copy_ms = frame.copy_duration.as_secs_f64() * 1000.0;
                match self.tiles.apply(frame.tiles) {
                    Ok(()) => {
                        if (self.width, self.height) != (frame.width, frame.height) {
                            self.release_guest_input();
                        }
                        self.width = frame.width;
                        self.height = frame.height;
                        self.viewer_frames += 1;
                        self.delivery_samples.record(delivery_ms);
                        self.copy_samples.record(copy_ms);
                    }
                    Err(error) => {
                        self.disconnected = true;
                        self.release_guest_input();
                        self.status = format!("Ошибка плиточного Viewer: {error}");
                        self.transport.events().close();
                    }
                }
            }
            Event::Disconnected(error) => {
                self.disconnected = true;
                self.release_guest_input();
                self.status = format!("Соединение завершено: {error}");
            }
        }
        self.sync_capture_indicator(cx);
        cx.notify();
    }

    /// Меняет только режим отображения; Fit/Pixel не меняют Windows.
    fn select_display(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.release_guest_input();
        self.display.select(mode);
        self.display_changed(cx);
    }

    /// Сохраняет последний режим и сбрасывает предыдущую цель resize.
    fn display_changed(&mut self, cx: &mut Context<Self>) {
        self.fixed_menu = false;
        self.pending_resolution = None;
        self.last_requested_resolution = None;
        let id = self.title.clone();
        preference::remember(&id, Preference::from_control(&self.display));
        cx.spawn(async move |_, cx| {
            if let Err(error) = cx
                .background_spawn(async move { preference::persist(&id) })
                .await
            {
                eprintln!("Velox Viewer: ошибка сохранения режима: {error}");
            }
        })
        .detach();
        cx.notify();
    }

    /// Выбирает нужное разрешение напрямую.
    fn select_fixed(&mut self, preset: usize, cx: &mut Context<Self>) {
        self.release_guest_input();
        self.display.select_fixed(preset);
        self.display_changed(cx);
    }

    /// Отправляет единственное задание, не удерживая UI; ответ старого режима игнорируется.
    fn request_display(&mut self, target: (u16, u16), cx: &mut Context<Self>) {
        self.display.busy = true;
        self.display.outcome = None;
        self.display.requested = Some(target);
        self.display.before = Some((self.width, self.height));
        let epoch = self.display.epoch;
        let nearest = self.display.mode == Mode::Dynamic;
        let id = self.title.clone();
        cx.spawn(async move |this, cx| {
            let result = display::request(cx, id, target, nearest).await;
            let _ = this.update(cx, |viewer, cx| {
                viewer.display.busy = false;
                if viewer.display.epoch == epoch {
                    viewer.display.outcome = Some(result);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Устанавливает точную область вложенного Viewer в координатах окна.
    pub(crate) fn set_region(&mut self, region: (f32, f32, f32, f32), cx: &mut Context<Self>) {
        if self.embedded_region != Some(region) {
            self.release_guest_input();
            self.embedded_region = Some(region);
            cx.notify();
        }
    }

    /// Обрабатывает движение над всем главным окном, включая toolbar/sidebar.
    pub(crate) fn parent_pointer(
        &mut self,
        x: f32,
        y: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previously_hovered = self.guest_hovered;
        self.update_hover(x, y);
        if self.guest_hovered && window.is_window_active() && !self.focus.is_focused(window) {
            self.focus.focus(window);
        }
        if previously_hovered != self.guest_hovered {
            self.refresh_keyboard();
            self.sync_capture_indicator(cx);
        }
    }

    /// Возвращает независимый компонент статус-бара для родительского окна.
    pub(crate) fn capture_indicator(&self) -> Entity<CaptureIndicator> {
        self.capture_indicator.clone()
    }

    /// Обновляет только индикатор при смене состояния, не перерисовывая Desktop на каждый кадр.
    fn sync_capture_indicator(&self, cx: &mut Context<Self>) {
        let state = if self.disconnected || !self.guest_hovered {
            CaptureState::Free
        } else if self.fallback_locked {
            CaptureState::Limited
        } else if let Some(raw) = &self.raw_keyboard {
            if self.transport.extended_keyboard_enabled() {
                raw.capture_state()
            } else {
                CaptureState::Limited
            }
        } else {
            CaptureState::Limited
        };
        self.language.set_captured(state == CaptureState::Captured);
        if self.capture_indicator.read(cx).state() != state {
            self.capture_indicator.update(cx, |indicator, cx| {
                indicator.set_state(state);
                cx.notify();
            });
        }
    }

    /// Соединение больше не принимает кадры или ввод.
    pub(crate) fn is_disconnected(&self) -> bool {
        self.disconnected
    }

    /// Освобождает захват и GPU-ресурсы перед сменой рабочей области.
    pub(crate) fn close_embedded(&mut self, window: &mut Window) {
        self.release_guest_input();
        self.raw_keyboard = None;
        self.disconnected = true;
        self.tiles.close(window);
        if let Some(image) = self.image.take() {
            self.images_to_drop.push(image);
        }
        for image in self.images_to_drop.drain(..) {
            let _ = window.drop_image(image);
        }
    }

    /// Точка ввода рассчитывается по последней реально отрисованной геометрии.
    fn guest_position(&self, x: f32, y: f32) -> Option<(u16, u16)> {
        self.viewport
            .guest_position_scaled(x, y, self.width, self.height, self.image_scale)
    }

    /// Включает захват при наведении на изображение, снимает при уходе.
    fn update_hover(&mut self, x: f32, y: f32) {
        let hovered = self.guest_position(x, y).is_some();
        if self.guest_hovered && !hovered {
            self.release_guest_input();
        }
        self.guest_hovered = hovered;
    }

    /// Отпускает физические клавиши и модификаторы при потере захвата.
    fn release_guest_input(&mut self) {
        self.language.set_captured(false);
        if let Some(raw) = &mut self.raw_keyboard {
            raw.set_capture(false, false, &self.transport);
        }
        for (_, (symbol, scancode)) in std::mem::take(&mut self.pressed_keys) {
            self.transport.send_key(symbol, scancode, false);
        }
        let mut releases = Vec::new();
        sync_modifiers(&mut self.sent_modifiers, Modifiers::none(), &mut releases);
        for event in releases {
            if let Input::Key { keysym, down } = event {
                self.transport
                    .send_key(keysym, xt_scancode("", keysym), down);
            }
        }
        if self.buttons != 0 {
            self.buttons = 0;
            self.transport.send(Input::Button {
                buttons: 0,
                x: self.last_position.0,
                y: self.last_position.1,
            });
        }
        self.guest_hovered = false;
        self.fallback_locked = false;
    }

    /// Wayland самостоятельно подтверждает фокус и указатель своего wl_surface.
    /// GPUI FocusHandle не является условием физического ввода.
    fn refresh_keyboard(&mut self) {
        if let Some(raw) = &mut self.raw_keyboard {
            let requested = self.guest_hovered && !self.disconnected;
            let physical = !self.fallback_locked;
            raw.set_capture(requested, physical, &self.transport);
        }
    }

    /// Обычный GPUI ввод — только резерв, когда физический канал не готов.
    /// После первого резервного нажатия не смешиваем маршруты до выхода мыши.
    fn fallback_key(&mut self, stroke: &Keystroke, down: bool) {
        if self
            .raw_keyboard
            .as_ref()
            .is_some_and(WaylandKeyboard::keyboard_forwarding)
        {
            return;
        }
        self.fallback_locked = true;
        self.refresh_keyboard();
        self.key_event(stroke, down);
    }

    /// Передаёт мышь, удерживая текущее состояние кнопок.
    fn pointer(&mut self, x: f32, y: f32) {
        // Отдельный обработчик framebuffer гарантирует захват и после
        // клика, даже если GPUI не всплывает MouseMove до корня.
        self.update_hover(x, y);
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

    /// Передаёт физическую клавишу Windows вместе с XT scancode.
    fn key_event(&mut self, stroke: &Keystroke, down: bool) {
        let name = physical_key_name(&stroke.key);
        let mut events = keyboard_events(&mut self.sent_modifiers, stroke, down);
        for event in events.drain(..) {
            if let Input::Key {
                keysym,
                down: event_down,
            } = event
            {
                if is_modifier_keysym(keysym) {
                    self.transport
                        .send_key(keysym, xt_scancode("", keysym), event_down);
                    continue;
                }
                let code = xt_scancode(&name, keysym);
                if event_down {
                    if let Some((old_symbol, old_code)) =
                        self.pressed_keys.insert(name.clone(), (keysym, code))
                    {
                        self.transport.send_key(old_symbol, old_code, false);
                    }
                    self.transport.send_key(keysym, code, true);
                } else {
                    let (symbol, code) = self.pressed_keys.remove(&name).unwrap_or((keysym, code));
                    self.transport.send_key(symbol, code, false);
                }
            }
        }
    }

    /// Отправляет RFB wheel press/release (бит 3=up, 4=down, 5=left, 6=right).
    /// Маска обычных удерживаемых кнопок не меняется.
    fn scroll(&mut self, event: &ScrollWheelEvent) {
        let x = f32::from(event.position.x);
        let y = f32::from(event.position.y);
        if let Some(position) = self.guest_position(x, y) {
            self.last_position = position;
            self.wheel_events += 1;
            let packets = scroll_inputs(
                event.delta,
                &mut self.wheel_remainder,
                self.buttons,
                position,
            );
            self.wheel_ticks += (packets.len() / 2) as u64;
            // Клики и колёсико идут в FIFO-очередь RFB. Не добавляем
            // coalesced Pointer: он может вмешаться между press/release.
            for input in packets {
                self.transport.send(input);
            }
        }
    }
}

/// Физическое имя не должно меняться из-за удерживаемого Shift.
fn physical_key_name(name: &str) -> String {
    let name = match name {
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        "_" => "-",
        "+" => "=",
        "{" => "[",
        "}" => "]",
        "|" => "backslash",
        ":" => ";",
        "\"" => "apostrophe",
        "<" => ",",
        ">" => ".",
        "?" => "/",
        "~" => "grave",
        _ => name,
    };
    name.to_ascii_lowercase()
}

/// Модификаторы идентифицируются X11 keysym, а не текстом раскладки.
fn is_modifier_keysym(keysym: u32) -> bool {
    matches!(keysym, 0xffe1..=0xffe4 | 0xffe7..=0xffec)
}

/// XT make codes Set 1. Windows интерпретирует их в своей раскладке.
/// 0x80 | код обозначает E0-префикс в RFB extension.
fn xt_scancode(key: &str, keysym: u32) -> Option<u32> {
    let code = match keysym {
        0xffe1 => 0x2a,
        0xffe2 => 0x36,
        0xffe3 => 0x1d,
        0xffe4 => 0x9d,
        0xffe9 => 0x38,
        0xffea => 0xb8,
        0xffeb => 0xdb,
        0xffec => 0xdc,
        0x20 => 0x39,
        0xff09 => 0x0f,
        0xff0d => 0x1c,
        0xff1b => 0x01,
        0xff08 => 0x0e,
        0xffff => 0xd3,
        0xff51 => 0xcb,
        0xff52 => 0xc8,
        0xff53 => 0xcd,
        0xff54 => 0xd0,
        0xff50 => 0xc7,
        0xff57 => 0xcf,
        0xff55 => 0xc9,
        0xff56 => 0xd1,
        0xff63 => 0xd2,
        0xffe5 => 0x3a,
        _ => 0,
    };
    if code != 0 {
        return Some(code);
    }
    let key = physical_key_name(key);
    Some(match key.as_str() {
        "escape" | "esc" => 0x01,
        "1" => 0x02,
        "2" => 0x03,
        "3" => 0x04,
        "4" => 0x05,
        "5" => 0x06,
        "6" => 0x07,
        "7" => 0x08,
        "8" => 0x09,
        "9" => 0x0a,
        "0" => 0x0b,
        "-" => 0x0c,
        "=" => 0x0d,
        "backspace" => 0x0e,
        "tab" => 0x0f,
        "q" => 0x10,
        "w" => 0x11,
        "e" => 0x12,
        "r" => 0x13,
        "t" => 0x14,
        "y" => 0x15,
        "u" => 0x16,
        "i" => 0x17,
        "o" => 0x18,
        "p" => 0x19,
        "[" => 0x1a,
        "]" => 0x1b,
        "enter" | "return" => 0x1c,
        "a" => 0x1e,
        "s" => 0x1f,
        "d" => 0x20,
        "f" => 0x21,
        "g" => 0x22,
        "h" => 0x23,
        "j" => 0x24,
        "k" => 0x25,
        "l" => 0x26,
        ";" => 0x27,
        "'" | "apostrophe" => 0x28,
        "grave" => 0x29,
        "backslash" => 0x2b,
        "z" => 0x2c,
        "x" => 0x2d,
        "c" => 0x2e,
        "v" => 0x2f,
        "b" => 0x30,
        "n" => 0x31,
        "m" => 0x32,
        "," => 0x33,
        "." => 0x34,
        "/" => 0x35,
        "space" | " " => 0x39,
        "f1" => 0x3b,
        "f2" => 0x3c,
        "f3" => 0x3d,
        "f4" => 0x3e,
        "f5" => 0x3f,
        "f6" => 0x40,
        "f7" => 0x41,
        "f8" => 0x42,
        "f9" => 0x43,
        "f10" => 0x44,
        "f11" => 0x57,
        "f12" => 0x58,
        "shift" | "shiftleft" | "shift-left" | "leftshift" => 0x2a,
        "shiftright" | "shift-right" | "rightshift" => 0x36,
        "control" | "ctrl" | "controlleft" | "control-left" | "leftcontrol" => 0x1d,
        "controlright" | "control-right" | "rightcontrol" => 0x9d,
        "alt" | "altleft" | "alt-left" | "leftalt" => 0x38,
        "altgr" | "altright" | "alt-right" | "rightalt" => 0xb8,
        "super" | "meta" | "win" | "superleft" | "super-left" | "metaleft" => 0xdb,
        "superright" | "super-right" | "metaright" => 0xdc,
        "up" => 0xc8,
        "down" => 0xd0,
        "left" => 0xcb,
        "right" => 0xcd,
        "home" => 0xc7,
        "end" => 0xcf,
        "pageup" => 0xc9,
        "pagedown" => 0xd1,
        "delete" => 0xd3,
        "insert" => 0xd2,
        _ => return None,
    })
}

/// Распознаёт клавиши-модификаторы независимо от раскладки GPUI.
fn modifier_key(name: &str) -> bool {
    matches!(
        name,
        "shift"
            | "shiftleft"
            | "shift-left"
            | "leftshift"
            | "shiftright"
            | "shift-right"
            | "rightshift"
            | "control"
            | "ctrl"
            | "controlleft"
            | "control-left"
            | "leftcontrol"
            | "controlright"
            | "control-right"
            | "rightcontrol"
            | "alt"
            | "altleft"
            | "alt-left"
            | "leftalt"
            | "altright"
            | "alt-right"
            | "rightalt"
            | "altgraph"
            | "altgr"
            | "super"
            | "meta"
            | "win"
            | "superleft"
            | "super-left"
            | "metaleft"
            | "superright"
            | "super-right"
            | "metaright"
    )
}

/// Восстанавливает на стороне гостя реальное состояние модификаторов.
/// Порядок при отпускании обратный, чтобы Ctrl+Shift+F10 корректно завершался.
fn sync_modifiers(current: &mut Modifiers, requested: Modifiers, out: &mut Vec<Input>) {
    for (old, new, symbol) in [
        (current.platform, requested.platform, 0xffeb),
        (current.alt, requested.alt, 0xffe9),
        (current.control, requested.control, 0xffe3),
        (current.shift, requested.shift, 0xffe1),
    ] {
        if old && !new {
            out.push(Input::Key {
                keysym: symbol,
                down: false,
            });
        }
    }
    for (old, new, symbol) in [
        (current.shift, requested.shift, 0xffe1),
        (current.control, requested.control, 0xffe3),
        (current.alt, requested.alt, 0xffe9),
        (current.platform, requested.platform, 0xffeb),
    ] {
        if !old && new {
            out.push(Input::Key {
                keysym: symbol,
                down: true,
            });
        }
    }
    *current = requested;
}

/// Превращает один GPUI Keystroke в упорядоченные RFB события.
/// Не допускает дублирования Shift/Control при отдельном событии модификатора.
fn keyboard_events(current: &mut Modifiers, stroke: &Keystroke, down: bool) -> Vec<Input> {
    let mut out = Vec::new();
    // Отдельное KeyUp для Shift/Control иногда содержит *старое*
    // состояние модификатора. Исправляем его, иначе клавиша залипнет в госте.
    let mut target = stroke.modifiers;
    match stroke.key.as_str() {
        "shift" | "shiftleft" | "shift-left" | "leftshift" | "shiftright" | "shift-right"
        | "rightshift" => target.shift = down,
        "control" | "ctrl" | "controlleft" | "control-left" | "leftcontrol" | "controlright"
        | "control-right" | "rightcontrol" => target.control = down,
        "alt" | "altleft" | "alt-left" | "leftalt" | "altright" | "alt-right" | "rightalt"
        | "altgraph" | "altgr" => target.alt = down,
        "super" | "meta" | "win" | "superleft" | "super-left" | "metaleft" | "superright"
        | "super-right" | "metaright" => target.platform = down,
        _ => {}
    }
    if down {
        sync_modifiers(current, target, &mut out);
    }
    if !modifier_key(stroke.key.as_str()) {
        // key_char учитывает раскладку, но при горячих клавишах нужна
        // физическая клавиша, иначе Ctrl+C может отправить Unicode-символ.
        // Не используем готовый Unicode: Windows применяет свою раскладку
        // к физическому XT scancode. Особенно важно для Shift+цифры.
        let name = physical_key_name(&stroke.key);
        let name = if xt_scancode(&name, 0).is_some() {
            name.as_str()
        } else {
            stroke.key_char.as_deref().unwrap_or(&stroke.key)
        };
        if let Some(symbol) = keysym(name).or_else(|| keysym(&stroke.key)) {
            out.push(Input::Key {
                keysym: symbol,
                down,
            });
        }
    }
    if !down {
        sync_modifiers(current, target, &mut out);
    }
    out
}

/// Превращает точные дельты трекпада или линии колеса в RFB press/release.
///
/// В GPUI положительная Y соответствует прокрутке вверх. Событие колеса
/// RFB — временный бит маски, после каждого шага обязательно снимаемый.
fn scroll_inputs(
    delta: ScrollDelta,
    remainder: &mut (f32, f32),
    held_buttons: u8,
    position: (u16, u16),
) -> Vec<Input> {
    let (dx, dy) = match delta {
        ScrollDelta::Lines(point) => (point.x, point.y),
        ScrollDelta::Pixels(point) => (f32::from(point.x) / 20.0, f32::from(point.y) / 20.0),
    };
    // Урезаем очень большие дельты: один пакет ввода не должен
    // блокировать следующие нажатия клавиш в очереди RFB.
    remainder.0 = (remainder.0 + dx.clamp(-32.0, 32.0)).clamp(-32.0, 32.0);
    remainder.1 = (remainder.1 + dy.clamp(-32.0, 32.0)).clamp(-32.0, 32.0);
    let horizontal = remainder.0.trunc().clamp(-12.0, 12.0) as i32;
    let vertical = remainder.1.trunc().clamp(-12.0, 12.0) as i32;
    remainder.0 -= horizontal as f32;
    remainder.1 -= vertical as f32;
    let mut out = Vec::new();
    for (steps, positive, negative) in [(vertical, 8u8, 16u8), (horizontal, 32u8, 64u8)] {
        let wheel_bit = if steps > 0 { positive } else { negative };
        for _ in 0..steps.unsigned_abs() {
            out.push(Input::Button {
                buttons: held_buttons | wheel_bit,
                x: position.0,
                y: position.1,
            });
            out.push(Input::Button {
                buttons: held_buttons,
                x: position.0,
                y: position.1,
            });
        }
    }
    out
}

/// Возвращает RSS (физическую память процесса) в МиБ для Linux.
///
/// Важно: VIRT из htop нельзя интерпретировать как реально занятую RAM.
/// Диагностика необязательная: при отсутствии /proc статус просто скрывается.
fn process_rss_mib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_vm_rss_kib(&status).map(|kib| kib / 1024)
}

/// Парсит VmRSS из Linux procfs без зависимости от языка интерфейса.
fn parse_vm_rss_kib(status: &str) -> Option<u64> {
    status.lines().find_map(|line| {
        let value = line.strip_prefix("VmRSS:")?;
        value.split_whitespace().next()?.parse().ok()
    })
}

/// Не ставит в очередь GPU-release кадры, которые ни разу не передавались render.
fn replace_video_image<T>(
    current: &mut Option<T>,
    rendered: &mut bool,
    retired: &mut Vec<T>,
    next: T,
) {
    let previous = current.replace(next);
    if std::mem::take(rendered)
        && let Some(previous) = previous
    {
        retired.push(previous);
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

impl Drop for NativeViewer {
    fn drop(&mut self) {
        self.release_guest_input();
    }
}

impl Render for NativeViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.raw_keyboard_initialized {
            self.raw_keyboard_initialized = true;
            match WaylandKeyboard::new(window, &self.title) {
                Ok(raw) => self.raw_keyboard = Some(raw),
                Err(error) => eprintln!("Velox Viewer: raw keyboard: {error}"),
            }
        }
        // Для raw Wayland источник истины — wl_keyboard/wl_pointer.
        // GPUI нужен для резервного ввода и первичного наведения до готовности seat.
        let gpui_active = window.is_window_active() && window.is_window_hovered();
        let native_active = !self.fallback_locked
            && self
                .raw_keyboard
                .as_ref()
                .is_some_and(WaylandKeyboard::surface_active);
        if !gpui_active
            && !native_active
            && (self.guest_hovered || !self.pressed_keys.is_empty() || self.buttons != 0)
        {
            self.release_guest_input();
        }
        // Arc::drop недостаточно: в GPUI 0.2.2 GPU-атлас удерживает
        // текстуру по уникальному RenderImage ID. Без drop_image каждый
        // кадр создаёт новый ресурс, что вызывает многогигабайтный рост RAM.
        for stale in self.images_to_drop.drain(..) {
            if let Err(error) = window.drop_image(stale) {
                eprintln!("Velox Viewer: не удалось освободить GPU-кадр: {error}");
            }
        }
        self.tiles.release_retired(window);
        let embedded = self.embedded_region.is_some();
        let size = window.viewport_size();
        let (left, top, width, height) = self.embedded_region.unwrap_or((
            0.0,
            0.0,
            f32::from(size.width),
            f32::from(size.height),
        ));
        let (margin, header, footer) = if embedded {
            (0.0, EMBEDDED_HEADER_HEIGHT, 0.0)
        } else {
            (VIEWPORT_MARGIN, HEADER_HEIGHT, FOOTER_HEIGHT)
        };
        let viewport = if embedded {
            Viewport::from_region(left, top, width, height, header)
        } else {
            Viewport::from_window(width, height)
        };
        let dpi = window.scale_factor().max(0.5);
        let physical = Viewport {
            width: viewport.width * dpi,
            height: viewport.height * dpi,
            ..viewport
        };
        let target = self.display.target(physical.requested_resolution());
        if target != self.last_requested_resolution && target != self.pending_resolution {
            self.resize_changed_at = Instant::now();
            self.pending_resolution = target;
        }
        // Если drag вернулся к последнему запросу, отменяем промежуточный target.
        if target == self.last_requested_resolution {
            self.pending_resolution = None;
        }
        self.viewport = viewport;
        self.image_scale = if self.display.mode == Mode::Pixel {
            1.0 / dpi
        } else {
            viewport.fit_scale(self.width, self.height)
        };
        let image_width = f32::from(self.width) * self.image_scale;
        let image_height = f32::from(self.height) * self.image_scale;
        if (gpui_active || native_active) && !self.disconnected {
            let position = window.mouse_position();
            self.update_hover(f32::from(position.x), f32::from(position.y));
        }
        self.refresh_keyboard();
        self.sync_capture_indicator(cx);
        let image = self.image.clone();
        self.image_rendered = image.is_some();
        let tiled = if self.canvas_video {
            self.tiles
                .canvas_element(image_width, image_height, self.image_scale)
        } else {
            self.tiles
                .element(image_width, image_height, self.image_scale)
        };
        let title = self.title.clone();
        let mode = self.display.mode;
        let (fixed_w, fixed_h) = self.display.fixed_size();
        let fixed_menu = self.fixed_menu;
        let (key_down, key_up, key_errors) = self.transport.keyboard_writes();
        let status = format!(
            "XT:{} · {} · TX {key_down}/{key_up} err {key_errors} · колесо {}/{} · {} · {}",
            if self.transport.extended_keyboard_enabled() {
                "да"
            } else {
                "нет"
            },
            self.raw_keyboard
                .as_ref()
                .map(WaylandKeyboard::status)
                .unwrap_or_else(|| "GPUI fallback".into()),
            self.wheel_events,
            self.wheel_ticks,
            self.status,
            self.language.status()
        );
        div()
            .size_full()
            .when(embedded, |panel| {
                panel
                    .w(px(width))
                    .h(px(height))
                    .flex_shrink_0()
                    .min_h(px(0.))
                    .min_w(px(0.))
            })
            .bg(rgb(0x181818))
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, window, cx| {
                let previously_hovered = viewer.guest_hovered;
                viewer.update_hover(f32::from(event.position.x), f32::from(event.position.y));
                viewer.refresh_keyboard();
                if viewer.guest_hovered
                    && window.is_window_active()
                    && !viewer.focus.is_focused(window)
                {
                    viewer.focus.focus(window);
                }
                // Движения мыши уже отправляются в RFB отдельно; не
                // перерисовываем весь GPUI Viewer на каждом MouseMove.
                if previously_hovered != viewer.guest_hovered {
                    cx.notify();
                }
            }))
            // На корне: изображение GPUI перекрывало hitbox слушателя
            // колеса внутри framebuffer, поэтому обработчик не вызывался.
            .on_scroll_wheel(cx.listener(|viewer, event: &ScrollWheelEvent, _, cx| {
                viewer.scroll(event);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_key_down(cx.listener(|viewer, event: &KeyDownEvent, window, cx| {
                if viewer.guest_hovered && window.is_window_active() {
                    viewer.fallback_key(&event.keystroke, true);
                    cx.stop_propagation();
                }
            }))
            .on_key_up(cx.listener(|viewer, event: &KeyUpEvent, window, cx| {
                if viewer.guest_hovered && window.is_window_active() {
                    viewer.fallback_key(&event.keystroke, false);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .h(px(header))
                    .flex_shrink_0()
                    .px_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .overflow_hidden()
                    .child(
                        div()
                            .h(px(26.))
                            .flex_shrink_0()
                            .flex()
                            .gap_1()
                            .items_center()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .text_color(rgb(TEXT))
                                    .child(format!("Viewer — {title}")),
                            )
                            .child(button(
                                "display-fit",
                                "fit",
                                if mode == Mode::Fit { CYAN } else { MUTED },
                                true,
                                cx,
                                |view, _, _, cx| view.select_display(Mode::Fit, cx),
                            ))
                            .child(button(
                                "display-dynamic",
                                "dynamic",
                                if mode == Mode::Dynamic { CYAN } else { MUTED },
                                true,
                                cx,
                                |view, _, _, cx| view.select_display(Mode::Dynamic, cx),
                            ))
                            .child(button(
                                "display-pixel",
                                "pixel",
                                if mode == Mode::Pixel { CYAN } else { MUTED },
                                true,
                                cx,
                                |view, _, _, cx| view.select_display(Mode::Pixel, cx),
                            ))
                            .child(button(
                                "display-fixed",
                                format!("fixed {fixed_w}×{fixed_h} ▾"),
                                if mode == Mode::Fixed { CYAN } else { MUTED },
                                true,
                                cx,
                                |view, _, _, cx| {
                                    view.release_guest_input();
                                    view.fixed_menu = !view.fixed_menu;
                                    cx.notify();
                                },
                            ))
                            .child(button(
                                "display-fullscreen",
                                if window.is_fullscreen() {
                                    "exit full"
                                } else {
                                    "fullscreen"
                                },
                                TEXT,
                                true,
                                cx,
                                |view, _, window, cx| {
                                    view.release_guest_input();
                                    window.toggle_fullscreen();
                                    cx.notify();
                                },
                            )),
                    )
                    .when(fixed_menu, |header| {
                        header.child(div().flex().gap_1().flex_wrap().children(
                            display::PRESETS.iter().enumerate().map(|(index, &(w, h))| {
                                button(
                                    ("fixed-preset", index),
                                    format!("{w}×{h}"),
                                    if mode == Mode::Fixed && self.display.preset == index {
                                        CYAN
                                    } else {
                                        TEXT
                                    },
                                    true,
                                    cx,
                                    move |view, _, _, cx| view.select_fixed(index, cx),
                                )
                            }),
                        ))
                    })
                    .when(!fixed_menu, |header| {
                        header.child(
                            div()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .text_size(px(11.))
                                .text_color(rgb(0x9aa9bd))
                                .child(status),
                        )
                    }),
            )
            .child(
                div()
                    .ml(px(margin))
                    .mt(px(margin))
                    .flex_shrink_0()
                    .w(px(viewport.width))
                    .h(px(viewport.height))
                    .bg(rgb(0x000000))
                    .overflow_hidden()
                    .id("guest-framebuffer")
                    // Не показываем второй курсор поверх курсора Windows.
                    .cursor(CursorStyle::None)
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, window, _| {
                        viewer.pointer(f32::from(event.position.x), f32::from(event.position.y));
                        if viewer.guest_hovered
                            && window.is_window_active()
                            && !viewer.focus.is_focused(window)
                        {
                            viewer.focus.focus(window);
                        }
                        viewer.refresh_keyboard();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseDownEvent, window, _| {
                            window.prevent_default();
                            viewer.focus.focus(window);
                            viewer
                                .pointer(f32::from(event.position.x), f32::from(event.position.y));
                            viewer.refresh_keyboard();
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
                            window.prevent_default();
                            viewer.focus.focus(window);
                            viewer
                                .pointer(f32::from(event.position.x), f32::from(event.position.y));
                            viewer.refresh_keyboard();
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
                    .when_some(tiled, |panel, tiled| panel.child(tiled))
                    .when_some(image, |panel, image| {
                        panel.child(
                            img(image)
                                .w(px(image_width))
                                .h(px(image_height))
                                .flex_shrink_0()
                                .object_fit(ObjectFit::Contain),
                        )
                    }),
            )
            .when(!embedded, |panel| {
                panel.child(
                    div()
                        .h(px(footer))
                        .flex_shrink_0()
                        .px_2()
                        .flex()
                        .items_center()
                        .justify_end()
                        .child(self.capture_indicator.clone()),
                )
            })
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
    fn parses_linux_rss_not_virtual_memory_size() {
        let status = "Name:\tvelox-desktop\nVmSize:\t98765432 kB\nVmRSS:\t1048576 kB\n";
        assert_eq!(parse_vm_rss_kib(status), Some(1_048_576));
        assert_eq!(parse_vm_rss_kib("VmSize: 1024 kB\n"), None);
    }

    #[test]
    fn replaced_image_must_be_enqueued_for_gpu_release() {
        let old = render_image(Frame {
            width: 1,
            height: 1,
            bgra: vec![0, 0, 0, 255],
            published_at: Instant::now(),
            copy_duration: Duration::ZERO,
        })
        .unwrap();
        let new = render_image(Frame {
            width: 1,
            height: 1,
            bgra: vec![255, 0, 0, 255],
            published_at: Instant::now(),
            copy_duration: Duration::ZERO,
        })
        .unwrap();
        let mut current = Some(old.clone());
        let mut pending = Vec::new();
        let mut rendered = true;
        replace_video_image(&mut current, &mut rendered, &mut pending, new);
        assert_eq!(pending.len(), 1);
        assert!(Arc::ptr_eq(&pending[0], &old));
    }

    #[test]
    fn unrendered_frames_do_not_accumulate_gpu_release_entries() {
        let mut current = Some(0);
        let mut pending = Vec::new();
        let mut rendered = true;
        for value in 1..1000 {
            replace_video_image(&mut current, &mut rendered, &mut pending, value);
        }
        assert_eq!(pending, [0]);
        assert_eq!(current, Some(999));
        assert!(!rendered);
        pending.clear();
        rendered = true;
        replace_video_image(&mut current, &mut rendered, &mut pending, 1000);
        assert_eq!(pending, [999]);
    }

    #[test]
    fn requested_resolution_is_bounded_even_on_large_windows() {
        let viewport = Viewport::from_window(4000.0, 2500.0);
        let (width, height) = viewport.requested_resolution();
        assert!(width <= 2560 && height <= 1600);
        assert!(usize::from(width) * usize::from(height) <= 2560 * 1600);
        let tiny = Viewport::from_window(200.0, 200.0).requested_resolution();
        assert_eq!(tiny, (640, 480));
    }

    #[test]
    fn viewport_follows_window_resize() {
        let initial = Viewport::from_window(1050.0, 750.0);
        assert_eq!(initial.left, 24.0);
        assert_eq!(initial.top, 92.0);
        assert_eq!(initial.width, 1002.0);
        assert_eq!(initial.height, 634.0);
        let resized = Viewport::from_window(1450.0, 950.0);
        assert_eq!(resized.width, 1402.0);
        assert_eq!(resized.height, 834.0);
    }

    #[test]
    fn embedded_viewport_reserves_display_controls() {
        let viewport = Viewport::from_region(250.0, 94.0, 800.0, 562.0, EMBEDDED_HEADER_HEIGHT);
        assert_eq!((viewport.left, viewport.top), (250.0, 158.0));
        assert_eq!((viewport.width, viewport.height), (800.0, 498.0));
        assert_eq!(viewport.guest_position(650.0, 157.0, 800, 498), None);
        assert_eq!(
            viewport.guest_position(650.0, 158.0, 800, 498),
            Some((400, 0))
        );
        assert_eq!(
            viewport.guest_position(650.0, 655.0, 800, 498),
            Some((400, 497))
        );
        assert_eq!(viewport.guest_position(650.0, 656.0, 800, 498), None);
    }

    #[test]
    fn pixel_mapping_crops_and_accounts_for_dpi() {
        let viewport = Viewport {
            left: 10.0,
            top: 20.0,
            width: 400.0,
            height: 300.0,
        };
        assert_eq!(
            viewport.guest_position_scaled(210.0, 170.0, 1280, 800, 0.5),
            Some((640, 400))
        );
        assert_eq!(
            viewport.guest_position_scaled(9.0, 170.0, 1280, 800, 0.5),
            None
        );
        assert_eq!(
            viewport.guest_position_scaled(10.0, 20.0, 1280, 800, 0.5),
            Some((240, 100))
        );
    }

    #[test]
    fn maps_pointer_through_letterbox_after_resize() {
        let viewport = Viewport::from_window(1050.0, 750.0);
        let scale = (viewport.width / 1280.0).min(viewport.height / 800.0);
        let left = viewport.left + (viewport.width - 1280.0 * scale) / 2.0;
        let top = viewport.top + (viewport.height - 800.0 * scale) / 2.0;
        assert_eq!(viewport.guest_position(left, top, 1280, 800), Some((0, 0)));
        assert_eq!(
            viewport.guest_position(left + 640.0 * scale, top + 400.0 * scale, 1280, 800),
            Some((640, 400))
        );
        assert_eq!(
            viewport.guest_position(viewport.left, viewport.top, 1280, 800),
            None
        );
        let resized = Viewport::from_window(1450.0, 950.0);
        let resized_scale = (resized.width / 1280.0).min(resized.height / 800.0);
        let resized_left = resized.left + (resized.width - 1280.0 * resized_scale) / 2.0;
        let resized_top = resized.top + (resized.height - 800.0 * resized_scale) / 2.0;
        assert_eq!(
            resized.guest_position(
                resized_left + 640.0 * resized_scale,
                resized_top + 400.0 * resized_scale,
                1280,
                800
            ),
            Some((640, 400))
        );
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
    fn shift_f10_sends_modifier_before_function_key() {
        let mut current = Modifiers::none();
        let pressed = Keystroke {
            key: "f10".into(),
            key_char: None,
            modifiers: Modifiers::shift(),
        };
        let down = keyboard_events(&mut current, &pressed, true);
        assert!(matches!(
            down.as_slice(),
            [
                Input::Key {
                    keysym: 0xffe1,
                    down: true
                },
                Input::Key {
                    keysym: 0xffc7,
                    down: true
                },
            ]
        ));
        let released = Keystroke {
            modifiers: Modifiers::none(),
            ..pressed
        };
        let up = keyboard_events(&mut current, &released, false);
        assert!(matches!(
            up.as_slice(),
            [
                Input::Key {
                    keysym: 0xffc7,
                    down: false
                },
                Input::Key {
                    keysym: 0xffe1,
                    down: false
                },
            ]
        ));
    }

    #[test]
    fn xt_scancodes_remain_stable_for_shifted_numbers_and_punctuation() {
        for (shifted, base, scan) in [
            ("!", "1", 0x02),
            ("@", "2", 0x03),
            ("#", "3", 0x04),
            ("$", "4", 0x05),
            ("%", "5", 0x06),
            ("^", "6", 0x07),
            ("&", "7", 0x08),
            ("*", "8", 0x09),
            ("(", "9", 0x0a),
            (")", "0", 0x0b),
            ("?", "/", 0x35),
            (":", ";", 0x27),
        ] {
            assert_eq!(physical_key_name(shifted), base);
            assert_eq!(xt_scancode(shifted, 0), Some(scan));
        }
    }

    #[test]
    fn physical_modifier_and_alt_tab_scancodes() {
        assert_eq!(xt_scancode("", 0xffe1), Some(0x2a));
        assert_eq!(xt_scancode("", 0xffe9), Some(0x38));
        assert_eq!(xt_scancode("", 0xff09), Some(0x0f));
        assert_eq!(xt_scancode("", 0xffeb), Some(0xdb));
        assert_eq!(xt_scancode("", 0xffea), Some(0xb8));
    }

    #[test]
    fn shifted_number_uses_physical_key_not_precomposed_symbol() {
        let mut current = Modifiers::none();
        let stroke = Keystroke {
            key: "2".into(),
            key_char: Some("@".into()),
            modifiers: Modifiers::shift(),
        };
        let events = keyboard_events(&mut current, &stroke, true);
        assert!(matches!(
            events.as_slice(),
            [
                Input::Key {
                    keysym: 0xffe1,
                    down: true
                },
                Input::Key {
                    keysym: 0x32,
                    down: true
                },
            ]
        ));
    }

    #[test]
    fn shift_releases_even_if_gpui_reports_stale_modifier_state() {
        let mut current = Modifiers::none();
        let pressed = Keystroke {
            key: "shift".into(),
            key_char: None,
            modifiers: Modifiers::shift(),
        };
        let down = keyboard_events(&mut current, &pressed, true);
        let up = keyboard_events(&mut current, &pressed, false);
        assert!(matches!(
            down.as_slice(),
            [Input::Key {
                keysym: 0xffe1,
                down: true
            }]
        ));
        assert!(matches!(
            up.as_slice(),
            [Input::Key {
                keysym: 0xffe1,
                down: false
            }]
        ));
        assert_eq!(current, Modifiers::none());
    }

    #[test]
    fn ctrl_c_is_not_sent_as_unicode_character() {
        let mut current = Modifiers::none();
        let key = Keystroke {
            key: "c".into(),
            key_char: Some("с".into()),
            modifiers: Modifiers::control(),
        };
        let down = keyboard_events(&mut current, &key, true);
        assert!(matches!(
            down.as_slice(),
            [
                Input::Key {
                    keysym: 0xffe3,
                    down: true
                },
                Input::Key {
                    keysym: 0x63,
                    down: true
                },
            ]
        ));
    }

    #[test]
    fn mouse_wheel_emits_press_release_without_losing_held_click() {
        let mut remainder = (0.0, 0.0);
        let events = scroll_inputs(
            ScrollDelta::Lines(gpui::point(0.0, -2.0)),
            &mut remainder,
            1,
            (100, 200),
        );
        assert_eq!(events.len(), 4);
        assert!(matches!(
            events[0],
            Input::Button {
                buttons: 17,
                x: 100,
                y: 200
            }
        ));
        assert!(matches!(
            events[1],
            Input::Button {
                buttons: 1,
                x: 100,
                y: 200
            }
        ));
        assert_eq!(remainder, (0.0, 0.0));
    }

    #[test]
    fn precise_wheel_accumulates_small_steps() {
        let mut remainder = (0.0, 0.0);
        assert!(
            scroll_inputs(
                ScrollDelta::Pixels(gpui::point(px(0.), px(10.))),
                &mut remainder,
                0,
                (1, 1),
            )
            .is_empty()
        );
        assert_eq!(
            scroll_inputs(
                ScrollDelta::Pixels(gpui::point(px(0.), px(10.))),
                &mut remainder,
                0,
                (1, 1),
            )
            .len(),
            2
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
    #[test]
    fn shifted_ascii_uses_base_keysym_even_with_precomposed_character() {
        let mut current = Modifiers::none();
        let stroke = Keystroke {
            key: "2".into(),
            key_char: Some("@".into()),
            modifiers: Modifiers::shift(),
        };
        let events = keyboard_events(&mut current, &stroke, true);
        assert!(matches!(
            events.as_slice(),
            [
                Input::Key {
                    keysym: 0xffe1,
                    down: true
                },
                Input::Key {
                    keysym: 0x32,
                    down: true
                }
            ]
        ));
    }

    #[test]
    fn shifted_punctuation_uses_original_physical_key() {
        let mut current = Modifiers::none();
        let stroke = Keystroke {
            key: "!".into(),
            key_char: Some("!".into()),
            modifiers: Modifiers::shift(),
        };
        let events = keyboard_events(&mut current, &stroke, true);
        assert!(matches!(
            events.last(),
            Some(Input::Key {
                keysym: 0x31,
                down: true
            })
        ));
    }
}
