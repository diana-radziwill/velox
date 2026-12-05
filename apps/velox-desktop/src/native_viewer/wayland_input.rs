//! Дополнительная очередь Wayland на соединении GPUI.
//! Не читает /dev/input, не создаёт глобальный grab и не управляет чужими окнами.

use super::CaptureState;
use super::keyboard::PressedKeys;
use super::side_mouse::{SIDE_BUTTONS, SideButton, SideMouse};
use crate::rfb::{Input, Viewer};
use gpui::Window;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1 as manager,
    zwp_keyboard_shortcuts_inhibitor_v1 as inhibitor,
};

const MAX_PENDING: usize = 512;

/// Передача возможна только при запросе и фокусе указателя и клавиатуры на поверхности Viewer.
fn input_allowed(requested: bool, focused: bool, pointer_inside: bool, failed: bool) -> bool {
    requested && focused && pointer_inside && !failed
}

/// Собственный wl_keyboard на том же seat и том же клиентском соединении.
pub(super) struct WaylandKeyboard {
    queue: EventQueue<State>,
    state: State,
    connection: Connection,
    side_mouse: SideMouse,
}

struct State {
    surface: wl_surface::WlSurface,
    seat: Option<(u32, wl_seat::WlSeat)>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    pointer_inside: bool,
    manager: Option<(u32, manager::ZwpKeyboardShortcutsInhibitManagerV1)>,
    inhibitor: Option<inhibitor::ZwpKeyboardShortcutsInhibitorV1>,
    requested: bool,
    keyboard_enabled: bool,
    focused: bool,
    inhibited: bool,
    failed: bool,
    surface_lost: bool,
    pressed: PressedKeys,
    pending: Vec<(u32, bool)>,
    received_keys: u64,
    sent_keys: u64,
    side_held: [bool; 2],
    side_pending: Vec<(SideButton, bool)>,
}

impl WaylandKeyboard {
    /// Подключается к существующему wl_display, не забирая его у GPUI.
    pub(super) fn new(window: &Window, vm_id: &str) -> Result<Self, String> {
        let display = window.display_handle().map_err(|error| error.to_string())?;
        let handle = HasWindowHandle::window_handle(window).map_err(|error| error.to_string())?;
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) =
            (display.as_raw(), handle.as_raw())
        else {
            return Err("окно не Wayland".into());
        };

        // SAFETY: GPUI владеет display до завершения приложения; экземпляр
        // создаётся и уничтожается в его UI-потоке вместе с NativeViewer.
        // Backend в guest mode не закрывает соединение и не читает сокет.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        // SAFETY: handle предоставлен живым окном GPUI и указывает на wl_surface.
        // Только заимствуем proxy: не меняем его listener/queue и не уничтожаем.
        let id = unsafe {
            ObjectId::from_ptr(
                wl_surface::WlSurface::interface(),
                handle.surface.as_ptr().cast(),
            )
        }
        .map_err(|error| error.to_string())?;
        let surface =
            wl_surface::WlSurface::from_id(&connection, id).map_err(|error| error.to_string())?;
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let state = State {
            surface,
            seat: None,
            keyboard: None,
            pointer: None,
            pointer_inside: false,
            manager: None,
            inhibitor: None,
            requested: false,
            keyboard_enabled: false,
            focused: false,
            inhibited: false,
            failed: false,
            surface_lost: false,
            pressed: PressedKeys::default(),
            pending: Vec::new(),
            received_keys: 0,
            sent_keys: 0,
            side_held: [false; 2],
            side_pending: Vec::new(),
        };
        let _ = connection.flush();
        Ok(Self {
            queue,
            state,
            connection,
            side_mouse: SideMouse::new(vm_id.to_owned()),
        })
    }

    /// Синхронизирует запрос захвата с фокусом и областью изображения.
    pub(super) fn set_capture(
        &mut self,
        requested: bool,
        keyboard_enabled: bool,
        transport: &Viewer,
    ) {
        let keyboard_enabled = keyboard_enabled && transport.extended_keyboard_enabled();
        if self.state.requested == requested && self.state.keyboard_enabled == keyboard_enabled {
            return;
        }
        self.state.requested = requested;
        self.state.keyboard_enabled = keyboard_enabled;
        self.state.refresh(&self.queue.handle());
        self.deliver(transport);
        self.deliver_side_mouse();
        let _ = self.connection.flush();
    }

    /// Реальный фокус и указатель Wayland, независимо от GPUI FocusHandle.
    pub(super) fn surface_active(&self) -> bool {
        self.state.focused && self.state.pointer_inside && !self.state.failed
    }

    /// Готовность физического канала: не требует уже активного inhibitor.
    pub(super) fn keyboard_ready(&self) -> bool {
        self.surface_active() && self.state.keyboard.is_some()
    }

    /// Только один путь передачи клавиш может быть активен.
    pub(super) fn keyboard_forwarding(&self) -> bool {
        self.state.requested && self.state.keyboard_enabled && self.keyboard_ready()
    }

    /// Обрабатывает уже прочитанные GPUI события без блокирующего чтения.
    pub(super) fn poll(&mut self, transport: &Viewer) -> bool {
        if self.state.failed {
            return false;
        }
        if self.queue.dispatch_pending(&mut self.state).is_err() {
            self.state.failed = true;
            self.state.lose_surface();
        }
        self.state.refresh(&self.queue.handle());
        self.deliver(transport);
        self.deliver_side_mouse();
        let _ = self.connection.flush();
        std::mem::take(&mut self.state.surface_lost)
    }

    /// Передаёт только физические события, без RFB keysym fallback.
    fn deliver(&mut self, transport: &Viewer) {
        for (scancode, down) in self.state.pending.drain(..) {
            self.state.sent_keys = self.state.sent_keys.saturating_add(1);
            transport.send(Input::ScanKey {
                keysym: 0,
                scancode,
                down,
            });
        }
    }

    /// Передаёт боковые кнопки через QMP, отдельно от RFB клавиатуры.
    fn deliver_side_mouse(&mut self) {
        for (button, down) in self.state.side_pending.drain(..) {
            self.side_mouse.send(button, down);
        }
    }

    /// Краткое состояние для UI; Active от compositor обязателен для полного захвата.
    pub(super) fn capture_state(&self) -> CaptureState {
        let state = &self.state;
        if state.failed {
            CaptureState::Error
        } else if !state.requested || !state.focused || !state.pointer_inside {
            CaptureState::Free
        } else if !state.keyboard_enabled {
            CaptureState::Limited
        } else if state.inhibited {
            CaptureState::Captured
        } else if state.keyboard.is_none() || state.inhibitor.is_some() {
            CaptureState::Pending
        } else {
            CaptureState::Limited
        }
    }

    /// Отображает фактическое подтверждение compositor, а не только запрос.
    pub(super) fn status(&self) -> String {
        let state = &self.state;
        let capture = if state.failed {
            "ошибка"
        } else if state.keyboard.is_none() {
            "ожидание seat"
        } else if state.inhibited {
            "захват активен"
        } else if state.inhibitor.is_some() {
            "запрошен"
        } else if state.manager.is_none() {
            "inhibit недоступен"
        } else {
            "свободно"
        };
        format!(
            "WL: {capture} · F{} P{} R{} K{} · key {}/{} · held {}",
            u8::from(state.focused),
            u8::from(state.pointer_inside),
            u8::from(state.requested),
            u8::from(state.keyboard_enabled),
            state.received_keys,
            state.sent_keys,
            state.pressed.len()
        )
    }
}

impl State {
    /// Не позволяет повторно включить ввод из старого hover после native leave.
    fn lose_surface(&mut self) {
        self.requested = false;
        self.surface_lost = true;
    }

    /// Сбрасывает нажатые клавиши и отключает inhibitor при выходе из гостя.
    fn refresh(&mut self, qh: &QueueHandle<Self>) {
        if !input_allowed(
            self.requested,
            self.focused,
            self.pointer_inside,
            self.failed,
        ) || self.keyboard.is_none()
        {
            self.pending.extend(self.pressed.release());
            self.release_side_mouse();
            self.clear_inhibitor();
            return;
        }
        if !self.keyboard_enabled {
            self.pending.extend(self.pressed.release());
            self.clear_inhibitor();
            return;
        }
        if self.inhibitor.is_none()
            && let (Some((_, manager)), Some((_, seat))) = (&self.manager, &self.seat)
        {
            self.inhibitor = Some(manager.inhibit_shortcuts(&self.surface, seat, qh, ()));
        }
    }

    /// Отпускает боковые кнопки при выходе из области гостя.
    fn release_side_mouse(&mut self) {
        for button in SIDE_BUTTONS {
            if std::mem::take(&mut self.side_held[button.index()]) {
                self.side_pending.push((button, false));
            }
        }
    }

    /// Уничтожает только собственный inhibitor и возвращает хоткеи хосту.
    fn clear_inhibitor(&mut self) {
        if let Some(inhibitor) = self.inhibitor.take() {
            inhibitor.destroy();
        }
        self.inhibited = false;
    }

    /// Освобождает указатель при исчезновении seat или завершении окна.
    fn clear_pointer(&mut self) {
        if self.pointer_inside {
            self.lose_surface();
        }
        self.pointer_inside = false;
        if let Some(pointer) = self.pointer.take()
            && pointer.version() >= 3
        {
            pointer.release();
        }
    }

    /// Освобождает состояние при исчезновении физической клавиатуры.
    fn clear_keyboard(&mut self) {
        if self.focused {
            self.lose_surface();
        }
        self.focused = false;
        self.pending.extend(self.pressed.release());
        self.clear_inhibitor();
        if let Some(keyboard) = self.keyboard.take()
            && keyboard.version() >= 3
        {
            keyboard.release();
        }
    }
}

impl Drop for WaylandKeyboard {
    fn drop(&mut self) {
        self.state.clear_keyboard();
        self.state.clear_pointer();
        if let Some((_, manager)) = self.state.manager.take() {
            manager.destroy();
        }
        if let Some((_, seat)) = self.state.seat.take()
            && seat.version() >= 5
        {
            seat.release();
        }
        let _ = self.connection.flush();
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_seat" && state.seat.is_none() => {
                state.seat = Some((name, registry.bind(name, version.min(7), qh, ())));
            }
            wl_registry::Event::Global {
                name, interface, ..
            } if interface == "zwp_keyboard_shortcuts_inhibit_manager_v1"
                && state.manager.is_none() =>
            {
                state.manager = Some((name, registry.bind(name, 1, qh, ())));
            }
            wl_registry::Event::GlobalRemove { name } => {
                if state.seat.as_ref().is_some_and(|(id, _)| *id == name) {
                    state.clear_keyboard();
                    state.clear_pointer();
                    if let Some((_, seat)) = state.seat.take()
                        && seat.version() >= 5
                    {
                        seat.release();
                    }
                }
                if state.manager.as_ref().is_some_and(|(id, _)| *id == name) {
                    state.clear_inhibitor();
                    if let Some((_, manager)) = state.manager.take() {
                        manager.destroy();
                    }
                }
            }
            _ => {}
        }
        state.refresh(qh);
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            if capabilities.contains(wl_seat::Capability::Keyboard) {
                if state.keyboard.is_none() {
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else {
                state.clear_keyboard();
            }
            if capabilities.contains(wl_seat::Capability::Pointer) {
                if state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else {
                state.clear_pointer();
            }
        }
        state.refresh(qh);
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if state.pointer.as_ref() != Some(pointer) {
            return;
        }
        match event {
            wl_pointer::Event::Enter { surface, .. } => {
                let inside = surface.id() == state.surface.id();
                if state.pointer_inside && !inside {
                    state.lose_surface();
                }
                state.pointer_inside = inside;
            }
            wl_pointer::Event::Leave { .. } => {
                if state.pointer_inside {
                    state.lose_surface();
                }
                state.pointer_inside = false;
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(button_state),
                ..
            } if input_allowed(
                state.requested,
                state.focused,
                state.pointer_inside,
                state.failed,
            ) =>
            {
                if let Some(button) = SideButton::from_evdev(button) {
                    let down = button_state == wl_pointer::ButtonState::Pressed;
                    let held = &mut state.side_held[button.index()];
                    if *held != down {
                        if state.side_pending.len() >= 32 {
                            state.release_side_mouse();
                            state.failed = true;
                        } else {
                            *held = down;
                            state.side_pending.push((button, down));
                        }
                    }
                }
            }
            _ => return,
        }
        state.refresh(qh);
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if state.keyboard.as_ref() != Some(keyboard) {
            return;
        }
        match event {
            wl_keyboard::Event::Enter { surface, .. } => {
                let focused = surface.id() == state.surface.id();
                if state.focused && !focused {
                    state.lose_surface();
                }
                state.focused = focused;
            }
            wl_keyboard::Event::Leave { .. } => {
                if state.focused {
                    state.lose_surface();
                }
                state.focused = false;
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } if input_allowed(
                state.requested,
                state.focused,
                state.pointer_inside,
                state.failed,
            ) =>
            {
                state.received_keys = state.received_keys.saturating_add(1);
                if !state.keyboard_enabled {
                    return;
                }
                // Не храним и не обрабатываем клавиши вне захваченного изображения.
                if state.pending.len() >= MAX_PENDING {
                    state.failed = true;
                } else if let Some(event) = state
                    .pressed
                    .change(key, key_state == wl_keyboard::KeyState::Pressed)
                {
                    state.pending.push(event);
                }
            }
            _ => {}
        }
        state.refresh(qh);
    }
}

impl Dispatch<manager::ZwpKeyboardShortcutsInhibitManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &manager::ZwpKeyboardShortcutsInhibitManagerV1,
        _: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<inhibitor::ZwpKeyboardShortcutsInhibitorV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &inhibitor::ZwpKeyboardShortcutsInhibitorV1,
        event: inhibitor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.inhibitor.as_ref() == Some(proxy) {
            state.inhibited = matches!(event, inhibitor::Event::Active);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_requires_request_focus_and_pointer() {
        assert!(input_allowed(true, true, true, false));
        assert!(!input_allowed(false, true, true, false));
        assert!(!input_allowed(true, false, true, false));
        assert!(!input_allowed(true, true, false, false));
        assert!(!input_allowed(true, true, true, true));
    }
}
