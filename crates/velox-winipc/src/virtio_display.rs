//! Нативный private escape только для основного активного VirtIO GPU.
//! Windows FFI остаётся в интерактивной сессии, без повышения привилегий.
use crate::virtio_payload::resolution_payload;
use std::ptr::{null, null_mut};
use velox_protocol::display::valid_size;
use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMT_CLOSEADAPTER, D3DKMT_ESCAPE, D3DKMT_ESCAPE_DRIVERPRIVATE, D3DKMT_OPENADAPTERFROMHDC,
    D3DKMTCloseAdapter, D3DKMTEscape, D3DKMTOpenAdapterFromHdc,
};
use windows_sys::Win32::Devices::Display::{
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig, SDC_ALLOW_CHANGES,
    SDC_APPLY, SDC_USE_SUPPLIED_DISPLAY_CONFIG, SetDisplayConfig,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateDCW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW,
    DeleteDC, EnumDisplayDevicesW, HDC,
};

/// Владеет DC и открытым D3DKMT-адаптером до завершения операции.
struct Adapter {
    dc: HDC,
    open: D3DKMT_OPENADAPTERFROMHDC,
}

impl Drop for Adapter {
    fn drop(&mut self) {
        // SAFETY: дескрипторы принадлежат только этому объекту.
        unsafe {
            if self.open.hAdapter != 0 {
                D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER {
                    hAdapter: self.open.hAdapter,
                });
            }
            DeleteDC(self.dc);
        }
    }
}

/// Не отправляет private escape неизвестному драйверу.
fn primary_device() -> Result<DISPLAY_DEVICEW, String> {
    for index in 0..32 {
        let mut device = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: структура и её размер заданы, указатель действителен.
        if unsafe { EnumDisplayDevicesW(null(), index, &mut device, 0) } == 0 {
            break;
        }
        let required = DISPLAY_DEVICE_ATTACHED_TO_DESKTOP | DISPLAY_DEVICE_PRIMARY_DEVICE;
        if device.StateFlags & required != required {
            continue;
        }
        let id = String::from_utf16_lossy(&device.DeviceID).to_ascii_uppercase();
        if id.starts_with("PCI\\VEN_1AF4&DEV_1050") {
            return Ok(device);
        }
        return Err("primary adapter is not VirtIO GPU".into());
    }
    Err("active primary adapter not found".into())
}

impl Adapter {
    /// Открывает только проверенный основной адаптер.
    fn open() -> Result<Self, String> {
        let device = primary_device()?;
        // SAFETY: DeviceName — NUL-terminated имя от EnumDisplayDevicesW.
        let dc = unsafe { CreateDCW(null(), device.DeviceName.as_ptr(), null(), null()) };
        if dc.is_null() {
            return Err(format!("CreateDCW: {}", std::io::Error::last_os_error()));
        }
        let mut adapter = Self {
            dc,
            open: D3DKMT_OPENADAPTERFROMHDC {
                hDc: dc,
                ..Default::default()
            },
        };
        // SAFETY: DC принадлежит adapter, выходная структура действительна.
        let status = unsafe { D3DKMTOpenAdapterFromHdc(&mut adapter.open) };
        if status < 0 || adapter.open.hAdapter == 0 {
            adapter.open.hAdapter = 0;
            return Err(format!("D3DKMTOpenAdapterFromHdc: 0x{status:08X}"));
        }
        Ok(adapter)
    }

    /// Обменивается ровно восемью байтами с драйвером VirtIO.
    fn escape(&self, data: &mut [u16; 4]) -> Result<(), String> {
        let call = D3DKMT_ESCAPE {
            hAdapter: self.open.hAdapter,
            Type: D3DKMT_ESCAPE_DRIVERPRIVATE,
            pPrivateDriverData: data.as_mut_ptr().cast(),
            PrivateDriverDataSize: std::mem::size_of_val(data) as u32,
            ..Default::default()
        };
        // SAFETY: адаптер открыт, буфер ABI фиксированного размера жив до возврата.
        let status = unsafe { D3DKMTEscape(&call) };
        if status < 0 {
            return Err(format!("D3DKMTEscape: 0x{status:08X}"));
        }
        Ok(())
    }
}

/// Считывает ограниченную конфигурацию активного дисплея.
fn active_config() -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), String> {
    let (mut paths, mut modes) = (0, 0);
    // SAFETY: оба выходных указателя действительны.
    let status =
        unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths, &mut modes) };
    if status != 0 {
        return Err(format!("GetDisplayConfigBufferSizes: {status}"));
    }
    if paths == 0 || paths > 64 || modes == 0 || modes > 128 {
        return Err("display configuration outside bounds".into());
    }
    let mut path_info = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
    let mut mode_info = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
    // SAFETY: размеры соответствуют выделенным массивам; topology не используется.
    let status = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths,
            path_info.as_mut_ptr(),
            &mut modes,
            mode_info.as_mut_ptr(),
            null_mut(),
        )
    };
    if status != 0 {
        return Err(format!("QueryDisplayConfig: {status}"));
    }
    path_info.truncate(paths as usize);
    mode_info.truncate(modes as usize);
    Ok((path_info, mode_info))
}

/// Задаёт custom mode, считывает его из драйвера и применяет через CCD.
/// Не меняет топологию, не сохраняет CCD в базе и не повышает привилегии.
/// Сам драйвер может сохранять custom mode в своём реестре.
pub(super) fn set_custom(size: (u16, u16)) -> Result<(), String> {
    if !valid_size(size.0, size.1) {
        return Err("invalid VirtIO resolution".into());
    }
    let adapter = Adapter::open()?;
    let (paths, mut modes) = active_config()?;
    // MVP: один активный выход. Сохраняем конфигурацию других мониторов.
    let [path] = paths.as_slice() else {
        return Err("custom resolution requires a single active display".into());
    };
    let source = &path.sourceInfo;
    let luid = adapter.open.AdapterLuid;
    if source.adapterId.LowPart != luid.LowPart
        || source.adapterId.HighPart != luid.HighPart
        || source.id != adapter.open.VidPnSourceId
    {
        return Err("active display does not match the VirtIO adapter".into());
    }
    // SAFETY: QDC_ONLY_ACTIVE_PATHS без VIRTUAL_MODE_AWARE использует modeInfoIdx.
    let index = unsafe { source.Anonymous.modeInfoIdx } as usize;
    let mode = modes
        .get_mut(index)
        .filter(|mode| mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
        .ok_or("missing source display mode")?;
    if mode.id != source.id
        || mode.adapterId.LowPart != luid.LowPart
        || mode.adapterId.HighPart != luid.HighPart
    {
        return Err("source display mode does not match active adapter".into());
    }

    adapter.escape(&mut resolution_payload(true, size))?;
    let mut data = resolution_payload(false, (0, 0));
    adapter.escape(&mut data)?;
    let actual = (data[2], data[3]);
    if actual != size {
        return Err(format!("driver returned {}x{}", actual.0, actual.1));
    }

    // SAFETY: infoType проверен выше, поэтому активное поле — sourceMode.
    unsafe {
        mode.Anonymous.sourceMode.width = u32::from(actual.0);
        mode.Anonymous.sourceMode.height = u32::from(actual.1);
    }
    // SAFETY: передаём проверенные массивы, изменён только размер source mode.
    let status = unsafe {
        SetDisplayConfig(
            paths.len() as u32,
            paths.as_ptr(),
            modes.len() as u32,
            modes.as_ptr(),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    };
    if status != 0 {
        return Err(format!("SetDisplayConfig: {status}"));
    }
    Ok(())
}
