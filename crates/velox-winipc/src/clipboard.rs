//! CF_UNICODETEXT в интерактивной сессии; никакого clipboard в LocalSystem.

use std::{
    io,
    ptr::{null, null_mut},
};
use velox_protocol::{MAX_CLIPBOARD, clipboard::valid};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HWND},
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::CF_UNICODETEXT,
    },
    UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        TranslateMessage,
    },
};

/// Скрытое окно — владелец clipboard при EmptyClipboard/SetClipboardData.
pub struct Clipboard(HWND);

impl Clipboard {
    /// Создаёт окно в потоке интерактивного агента, не отображая его.
    pub fn new() -> io::Result<Self> {
        let class: Vec<u16> = "STATIC".encode_utf16().chain([0]).collect();
        // SAFETY: класс Windows, NUL-terminated имя; окно принадлежит этому потоку.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if hwnd.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(hwnd))
        }
    }

    /// Обрабатывает сообщения скрытого владельца clipboard, не блокируя агент.
    pub fn pump(&self) {
        // SAFETY: MSG состоит из Win32 POD полей; PeekMessageW заполняет структуру.
        let mut message: MSG = unsafe { std::mem::zeroed() };
        for _ in 0..64 {
            // SAFETY: HWND принадлежит текущему потоку; message живёт до Dispatch.
            if unsafe { PeekMessageW(&mut message, self.0, 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    /// Читает ограниченный UTF-16 буфер и валидирует UTF-8.
    pub fn read(&self) -> io::Result<Option<String>> {
        let _guard = self.open()?;
        // SAFETY: clipboard открыт; память принадлежит системе, не освобождаем.
        let data = unsafe { GetClipboardData(CF_UNICODETEXT as u32) };
        if data.is_null() {
            return Ok(None);
        }
        // SAFETY: HANDLE для CF_UNICODETEXT является HGLOBAL.
        let size = unsafe { GlobalSize(data) };
        if size == 0 {
            return Ok(None);
        }
        let max_units = MAX_CLIPBOARD + 1;
        let count = (size / 2).min(max_units);
        // SAFETY: память блокируется до копирования и имеет минимум count u16.
        let pointer = unsafe { GlobalLock(data) };
        if pointer.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = {
            let units = unsafe { std::slice::from_raw_parts(pointer.cast::<u16>(), count) };
            units
                .iter()
                .position(|&n| n == 0)
                .and_then(|end| String::from_utf16(&units[..end]).ok())
                .filter(|text| valid(text))
        };
        // SAFETY: баланс одного успешного GlobalLock.
        unsafe { GlobalUnlock(data) };
        Ok(result)
    }

    /// Устанавливает текст; после успеха HGLOBAL принадлежит Windows.
    pub fn write(&self, text: &str) -> io::Result<()> {
        if !valid(text) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "clipboard limit",
            ));
        }
        let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let _guard = self.open()?;
        // SAFETY: размер ограничен, выделение movable HGLOBAL для Clipboard API.
        let data = unsafe { GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) };
        if data.is_null() {
            return Err(io::Error::last_os_error());
        }
        let pointer = unsafe { GlobalLock(data) };
        if pointer.is_null() {
            let error = io::Error::last_os_error();
            unsafe { GlobalFree(data) };
            return Err(error);
        }
        // SAFETY: выделено units.len()*2 байт, буферы не пересекаются.
        unsafe {
            std::ptr::copy_nonoverlapping(units.as_ptr(), pointer.cast::<u16>(), units.len());
            GlobalUnlock(data);
        }
        // SAFETY: clipboard открыт с ненулевым HWND, передаём выделенный HGLOBAL.
        if unsafe { EmptyClipboard() } == 0
            || unsafe { SetClipboardData(CF_UNICODETEXT as u32, data) }.is_null()
        {
            let error = io::Error::last_os_error();
            unsafe { GlobalFree(data) };
            return Err(error);
        }
        Ok(())
    }

    fn open(&self) -> io::Result<OpenGuard> {
        // SAFETY: HWND живёт до Drop self; операции выполняются одним потоком.
        if unsafe { OpenClipboard(self.0) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(OpenGuard)
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: окно создано этим потоком и уничтожается ровно один раз.
        unsafe { DestroyWindow(self.0) };
    }
}

struct OpenGuard;
impl Drop for OpenGuard {
    fn drop(&mut self) {
        // SAFETY: баланс успешного OpenClipboard.
        unsafe { CloseClipboard() };
    }
}
