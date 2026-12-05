//! Наблюдение и запрос раскладки реального фокусного потока Windows.
use std::{ptr::null_mut, sync::Mutex, thread, time::Duration};
use velox_protocol::layout::{LayoutSnapshot, MAX_LAYOUTS};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList},
        WindowsAndMessaging::{
            GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
            PostMessageW, WM_INPUTLANGCHANGEREQUEST,
        },
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Focus {
    foreground: HWND,
    window: HWND,
    thread: u32,
    foreground_thread: u32,
}

/// Получает реальный фокус активной очереди, даже если его поток отличается.
fn focus() -> Option<Focus> {
    // SAFETY: HWND принадлежат ОС; мы не меняем фокус.
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_null() {
        return None;
    }
    let foreground_thread = unsafe { GetWindowThreadProcessId(foreground, null_mut()) };
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: id 0 запрашивает активную очередь, структура имеет правильный размер.
    if foreground_thread == 0 || unsafe { GetGUIThreadInfo(0, &mut info) } == 0 {
        return None;
    }
    let window = if info.hwndFocus.is_null() {
        foreground
    } else {
        info.hwndFocus
    };
    // SAFETY: HWND получен от Windows; PID не запрашиваем.
    let thread = unsafe { GetWindowThreadProcessId(window, null_mut()) };
    if thread == 0 || unsafe { GetForegroundWindow() } != foreground {
        return None;
    }
    Some(Focus {
        foreground,
        window,
        thread,
        foreground_thread,
    })
}

impl Focus {
    /// Читает раскладку именно владельца фокуса.
    fn hkl(self) -> u64 {
        // SAFETY: ненулевой ID потока получен от Windows.
        unsafe { GetKeyboardLayout(self.thread) as usize as u64 }
    }
}

/// Снимок активного фокусного потока; HKL не является постоянным KLID.
pub(super) fn snapshot() -> Option<LayoutSnapshot> {
    let Some(current) = focus() else {
        report("VeloxLayout-observe.txt", "Foreground/focus unavailable");
        return None;
    };
    let active = current.hkl();
    // SAFETY: только чтение количества загруженных HKL.
    let count = unsafe { GetKeyboardLayoutList(0, null_mut()) };
    if count <= 0 || count as usize > MAX_LAYOUTS {
        report("VeloxLayout-observe.txt", "Invalid loaded layout count");
        return None;
    }
    let mut handles = [null_mut(); MAX_LAYOUTS];
    // SAFETY: буфер вмещает MAX_LAYOUTS дескрипторов HKL.
    let read = unsafe { GetKeyboardLayoutList(MAX_LAYOUTS as i32, handles.as_mut_ptr()) };
    if read != count
        || focus() != Some(current)
        || current.hkl() != active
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
    // SAFETY: читаем HKL для сравнения двух потоков, без переключения.
    let foreground_hkl = unsafe { GetKeyboardLayout(current.foreground_thread) } as usize as u64;
    report(
        "VeloxLayout-observe.txt",
        &format!(
            "Focus thread: {}; HKL: {active:016X}\nForeground thread: {}; HKL: {foreground_hkl:016X}\nLoaded: {:X?}",
            current.thread, current.foreground_thread, value.loaded
        ),
    );
    value.valid().then_some(value)
}

/// Отправляет запрос одному окну и ограниченно ждёт фактического HKL.
fn post_and_confirm(current: Focus, window: HWND, target: usize) -> Result<bool, String> {
    if focus() != Some(current) {
        return Err("Focus changed before request".into());
    }
    // SAFETY: проверенный HWND, загруженный HKL как LPARAM; указатель не разыменовывается.
    if unsafe { PostMessageW(window, WM_INPUTLANGCHANGEREQUEST, 0, target as isize) } == 0 {
        return Err(format!("PostMessageW: {}", std::io::Error::last_os_error()));
    }
    for _ in 0..6 {
        thread::sleep(Duration::from_millis(40));
        if focus() != Some(current) {
            return Err("Focus changed during confirmation".into());
        }
        if current.hkl() == target as u64 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Пробует фокусное окно, затем foreground, если фокус не изменился.
/// Не повышает права, не инжектирует клавиши и не меняет конфигурацию языков.
pub(super) fn request(target: u64) -> bool {
    let result = request_inner(target);
    let confirmed = matches!(&result, Ok(message) if message.starts_with("confirmed"));
    report(
        "VeloxLayout-request.txt",
        &format!(
            "Target: {target:016X}\nResult: {}",
            result.unwrap_or_else(|e| e)
        ),
    );
    confirmed
}

/// Проверяет, что целевой HKL загружен, и фиксирует фактический результат.
fn request_inner(target: u64) -> Result<String, String> {
    let current = focus().ok_or("Foreground/focus unavailable")?;
    let value = snapshot().ok_or("Layout snapshot unavailable")?;
    if focus() != Some(current) || current.hkl() != value.active {
        return Err("Focus or layout changed before request".into());
    }
    if !value.loaded.contains(&target) {
        return Err("Target HKL not loaded".into());
    }
    if value.active == target {
        return Ok("confirmed: already active".into());
    }
    let target = usize::try_from(target).map_err(|_| "HKL outside pointer width")?;
    let first = post_and_confirm(current, current.window, target);
    if matches!(first, Ok(true)) {
        return Ok("confirmed: focus window".into());
    }
    if current.foreground != current.window && focus() == Some(current) {
        let second = post_and_confirm(current, current.foreground, target);
        if matches!(second, Ok(true)) {
            return Ok("confirmed: foreground window".into());
        }
        return Err(format!(
            "Focus request: {first:?}; foreground request: {second:?}; actual HKL: {:016X}",
            current.hkl()
        ));
    }
    Err(format!(
        "Focus request: {first:?}; actual HKL: {:016X}",
        current.hkl()
    ))
}

/// Перезаписывает короткий диагностический снимок только при изменении.
/// Не записывает названия окон, нажатия или текст.
fn report(name: &str, message: &str) {
    static LAST: Mutex<Option<String>> = Mutex::new(None);
    let Some(dir) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let path = std::path::PathBuf::from(dir).join(name);
    if name == "VeloxLayout-observe.txt" {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_deref() == Some(message) {
            return;
        }
        if std::fs::write(path, message).is_ok() {
            *last = Some(message.to_owned());
        }
    } else {
        let _ = std::fs::write(path, message);
    }
}
