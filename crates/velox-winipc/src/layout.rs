//! Снимок активного input locale без изменения раскладки или фокуса.
use std::ptr::null_mut;
use velox_protocol::layout::{LayoutSnapshot, MAX_LAYOUTS};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList},
    WindowsAndMessaging::{
        GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
        PostMessageW, WM_INPUTLANGCHANGEREQUEST,
    },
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

/// Просит активное приложение переключиться на уже загруженный HKL.
/// Успешный PostMessage не доказывает применение; это проверяет следующий снимок.
pub(super) fn request(target: u64) -> bool {
    let Some(value) = snapshot() else {
        return false;
    };
    if !value.loaded.contains(&target) {
        return false;
    }
    if value.active == target {
        return true;
    }
    let Ok(target) = usize::try_from(target) else {
        return false;
    };
    // SAFETY: читаем текущий foreground HWND и его поток.
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return false;
    }
    let thread = unsafe { GetWindowThreadProcessId(window, null_mut()) };
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: буфер GUI thread info и его размер валидны.
    if thread == 0 || unsafe { GetGUIThreadInfo(thread, &mut info) } == 0 {
        return false;
    }
    let focus = if info.hwndFocus.is_null() {
        window
    } else {
        info.hwndFocus
    };
    // SAFETY: не меняем фокус и не прикрепляем поток; перепроверяем HWND.
    if unsafe { GetForegroundWindow() } != window
        || unsafe { GetWindowThreadProcessId(focus, null_mut()) } != thread
    {
        return false;
    }
    // SAFETY: HKL взят из списка текущей сессии, LPARAM не является буфером.
    unsafe { PostMessageW(focus, WM_INPUTLANGCHANGEREQUEST, 0, target as isize) != 0 }
}
