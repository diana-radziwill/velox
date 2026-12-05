//! Изменение только основного дисплея в интерактивном агенте.
use std::{fs, path::PathBuf, ptr::null};
use velox_protocol::display::{DisplayRequest, DisplayResult, score, valid_size};
use windows_sys::Win32::Graphics::Gdi::{
    CDS_TEST, ChangeDisplaySettingsW, DEVMODEW, DISP_CHANGE_SUCCESSFUL, ENUM_CURRENT_SETTINGS,
    EnumDisplaySettingsW,
};

/// Читает режим, возвращённый драйвером, без изменения реестра.
fn mode(index: u32) -> Option<DEVMODEW> {
    // SAFETY: DEVMODEW содержит POD-поля; размер задан до вызова.
    let mut value: DEVMODEW = unsafe { std::mem::zeroed() };
    value.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    // SAFETY: null означает основной дисплей, out-pointer валиден.
    (unsafe { EnumDisplaySettingsW(null(), index, &mut value) } != 0).then_some(value)
}

fn dimensions(mode: &DEVMODEW) -> Option<(u16, u16)> {
    let w = u16::try_from(mode.dmPelsWidth).ok()?;
    let h = u16::try_from(mode.dmPelsHeight).ok()?;
    valid_size(w, h).then_some((w, h))
}

/// Повторно считывает фактический размер основного дисплея.
fn dimensions_current() -> Option<(u16, u16)> {
    mode(ENUM_CURRENT_SETTINGS).as_ref().and_then(dimensions)
}

/// Формирует положительный ответ только после проверки размера Windows.
fn applied(serial: u32, size: (u16, u16)) -> DisplayResult {
    DisplayResult {
        serial,
        width: size.0,
        height: size.1,
        code: 1,
    }
}

/// Сохраняет последние этапы одного запроса в пользовательском профиле.
fn report(message: &str) {
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        let path = PathBuf::from(dir).join("VeloxDisplay-status.txt");
        let _ = fs::write(path, message);
    }
}

/// Пробует точный режим VirtIO, затем проверенные стандартные режимы драйвера.
pub fn apply_display(request: DisplayRequest) -> DisplayResult {
    let mut trace = format!(
        "Request #{}: {}x{}; nearest={}\n",
        request.serial, request.width, request.height, request.nearest
    );
    report(&trace);
    if !request.valid() {
        return DisplayResult::failure(request.serial, 2);
    }
    let Some(current) = mode(ENUM_CURRENT_SETTINGS) else {
        trace.push_str("EnumDisplaySettings CURRENT failed\n");
        report(&trace);
        return DisplayResult::failure(request.serial, 3);
    };
    trace.push_str(&format!(
        "Current: {}x{} @ {} Hz\n",
        current.dmPelsWidth, current.dmPelsHeight, current.dmDisplayFrequency
    ));
    let target = (request.width, request.height);
    if dimensions(&current) == Some(target) {
        trace.push_str("Requested resolution already active\n");
        report(&trace);
        return applied(request.serial, target);
    }

    match crate::virtio_display::set_custom(target) {
        Ok(()) => {
            // Драйвер принял режим, но Windows может обновить его не сразу.
            for attempt in 0..6 {
                if dimensions_current() == Some(target) {
                    trace.push_str("VirtIO custom resolution: exact mode confirmed\n");
                    report(&trace);
                    return applied(request.serial, target);
                }
                if attempt < 5 {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
            }
            trace.push_str("VirtIO custom resolution: Windows size not confirmed\n");
        }
        Err(error) => {
            trace.push_str(&format!("VirtIO custom resolution: {error}\n"));
        }
    }
    trace.push_str("Fallback: enumerated display modes\n");
    report(&trace);
    // Escape может изменить текущую конфигурацию даже при отказе Windows.
    let Some(current) = mode(ENUM_CURRENT_SETTINGS) else {
        return DisplayResult::failure(request.serial, 3);
    };
    let mut candidates = Vec::new();
    let mut sizes = std::collections::BTreeSet::new();
    for index in 0..512 {
        let Some(candidate) = mode(index) else {
            break;
        };
        let Some((w, h)) = dimensions(&candidate) else {
            continue;
        };
        if candidate.dmBitsPerPel >= 32 {
            sizes.insert((w, h));
        }
        if candidate.dmBitsPerPel < 32
            || (!request.nearest && (w, h) != (request.width, request.height))
        {
            continue;
        }
        // Сохраняем текущую частоту при равенстве геометрии.
        let rank = score(request, w, h) * 1024
            + u64::from(
                candidate
                    .dmDisplayFrequency
                    .abs_diff(current.dmDisplayFrequency)
                    .min(1023),
            );
        candidates.push((rank, candidate));
    }
    trace.push_str(&format!("Supported modes (bounded, 32 bpp): {sizes:?}\n"));
    report(&trace);
    if sizes.iter().all(|size| Some(*size) == dimensions(&current))
        && dimensions(&current) != Some((request.width, request.height))
    {
        trace.push_str("No alternative display mode; check the Windows VGA driver\n");
        report(&trace);
        return DisplayResult::failure(request.serial, 2);
    }
    candidates.sort_by_key(|(rank, _)| *rank);
    for (_, chosen) in candidates {
        let Some(expected) = dimensions(&chosen) else {
            continue;
        };
        if dimensions(&current) != Some(expected) {
            // SAFETY: DEVMODEW returned by the driver; CDS_TEST does not change it.
            let test = unsafe { ChangeDisplaySettingsW(&chosen, CDS_TEST) };
            trace.push_str(&format!("CDS_TEST {}x{}: {test}\n", expected.0, expected.1));
            report(&trace);
            if test != DISP_CHANGE_SUCCESSFUL {
                continue;
            }
            // SAFETY: only a tested driver mode, without registry persistence.
            let result = unsafe { ChangeDisplaySettingsW(&chosen, 0) };
            trace.push_str(&format!("ChangeDisplaySettings: {result}\n"));
            report(&trace);
            if result != DISP_CHANGE_SUCCESSFUL {
                return DisplayResult::failure(request.serial, 3);
            }
        }
        let actual = mode(ENUM_CURRENT_SETTINGS).as_ref().and_then(dimensions);
        trace.push_str(&format!("Selected: {expected:?}; actual: {actual:?}\n"));
        report(&trace);
        if actual == Some(expected) {
            return applied(request.serial, expected);
        }
        return DisplayResult::failure(request.serial, 3);
    }
    trace.push_str("No tested mode accepted by the driver\n");
    report(&trace);
    DisplayResult::failure(request.serial, 2)
}
