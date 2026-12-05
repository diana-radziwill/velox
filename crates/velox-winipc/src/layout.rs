//! Снимок активного input locale без изменения раскладки или фокуса.
use std::ptr::null_mut;
use velox_protocol::layout::{LayoutSnapshot, MAX_LAYOUTS};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList},
    WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

/// Читает HKL foreground-потока, а не фонового Session Agent.
/// Не интерпретирует HKL как постоянный KLID и не трогает IME.
pub(super) fn snapshot() -> Option<LayoutSnapshot> {
    // SAFETY: чтение HWND текущего рабочего стола, без владения дескриптором.
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    // SAFETY: необязательный PID не запрашиваем, HWND получен от Windows.
    let thread = unsafe { GetWindowThreadProcessId(window, null_mut()) };
    if thread == 0 {
        return None;
    }
    // SAFETY: функции только читают HKL и число элементов.
    let active = unsafe { GetKeyboardLayout(thread) } as usize as u64;
    let count = unsafe { GetKeyboardLayoutList(0, null_mut()) };
    if count <= 0 || count as usize > MAX_LAYOUTS {
        return None;
    }
    let mut handles = [null_mut(); MAX_LAYOUTS];
    // SAFETY: буфер вмещает MAX_LAYOUTS дескрипторов HKL.
    let read = unsafe { GetKeyboardLayoutList(MAX_LAYOUTS as i32, handles.as_mut_ptr()) };
    // SAFETY: проверяем, что окно, раскладка и размер списка не изменились.
    if read != count
        || unsafe { GetForegroundWindow() } != window
        || unsafe { GetKeyboardLayout(thread) } as usize as u64 != active
        || unsafe { GetKeyboardLayoutList(0, null_mut()) } != count
    {
        return None;
    }
    let value = LayoutSnapshot {
        active,
        loaded: handles[..read as usize]
            .iter()
            .map(|&handle| handle as usize as u64)
            .collect(),
    };
    value.valid().then_some(value)
}
