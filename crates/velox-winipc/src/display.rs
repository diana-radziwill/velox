//! Изменение только основного дисплея в интерактивном агенте.
use std::ptr::null;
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

/// Выбирает только режим из списка драйвера, проверяет CDS_TEST и фактический размер.
pub fn apply_display(request: DisplayRequest) -> DisplayResult {
    if !request.valid() {
        return DisplayResult::failure(request.serial, 2);
    }
    let Some(current) = mode(ENUM_CURRENT_SETTINGS) else {
        return DisplayResult::failure(request.serial, 3);
    };
    let mut best: Option<(u64, DEVMODEW)> = None;
    for index in 0..512 {
        let Some(candidate) = mode(index) else {
            break;
        };
        let Some((w, h)) = dimensions(&candidate) else {
            continue;
        };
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
        if best.as_ref().is_none_or(|(old, _)| rank < *old) {
            best = Some((rank, candidate));
        }
    }
    let Some((_, chosen)) = best else {
        return DisplayResult::failure(request.serial, 2);
    };
    let Some(expected) = dimensions(&chosen) else {
        return DisplayResult::failure(request.serial, 2);
    };
    if dimensions(&current) != Some(expected) {
        // SAFETY: DEVMODEW получен от драйвера; CDS_TEST не изменяет режим.
        if unsafe { ChangeDisplaySettingsW(&chosen, CDS_TEST) } != DISP_CHANGE_SUCCESSFUL {
            return DisplayResult::failure(request.serial, 2);
        }
        // SAFETY: режим протестирован; flags=0 меняет только текущий режим.
        if unsafe { ChangeDisplaySettingsW(&chosen, 0) } != DISP_CHANGE_SUCCESSFUL {
            return DisplayResult::failure(request.serial, 3);
        }
    }
    if mode(ENUM_CURRENT_SETTINGS).as_ref().and_then(dimensions) == Some(expected) {
        DisplayResult {
            serial: request.serial,
            width: expected.0,
            height: expected.1,
            code: 1,
        }
    } else {
        DisplayResult::failure(request.serial, 3)
    }
}
