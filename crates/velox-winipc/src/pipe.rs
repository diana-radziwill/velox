//! Низкоуровневая FFI-граница; наружу не выходят raw handles или указатели.

use std::{
    ffi::c_void,
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, RawHandle},
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use velox_protocol::{
    Frame, Message,
    display::{DisplayRequest, DisplayResult},
    layout::LayoutSnapshot,
    read_frame, write_frame,
};
use windows_sys::Win32::{
    Foundation::{ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SE_KERNEL_OBJECT,
        },
        IsWellKnownSid, OWNER_SECURITY_INFORMATION, SECURITY_ATTRIBUTES, WinLocalSystemSid,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    },
    System::{
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientSessionId,
            PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, PeekNamedPipe,
        },
        RemoteDesktop::WTSGetActiveConsoleSessionId,
    },
};

const NAME: &str = r"\\.\pipe\Velox.SessionHeartbeat.v1";
const HEARTBEAT: u8 = 1;
const CLIPBOARD_HEARTBEAT: u8 = 2;
const DISPLAY_HEARTBEAT: u8 = 3;
const LAYOUT_HEARTBEAT: u8 = 4;
const LAYOUT_SET_HEARTBEAT: u8 = 5;
const LEASE: Duration = Duration::from_secs(8);

// SYSTEM владеет сервером. Клиенту доступны запись данных, атрибуты,
// READ_CONTROL и SYNCHRONIZE, но не FILE_CREATE_PIPE_INSTANCE (0x4).
// Medium integrity разрешает обычному интерактивному процессу запись.
const CLIENT_ACCESS: u32 = 0x0012_019b;
const SDDL: &str = "O:SYD:P(A;;GA;;;SY)(A;;0x0012019b;;;IU)S:(ML;;NW;;;ME)";

/// Проверяет владельца pipe до передачи clipboard: SYSTEM, не обычный пользователь.
fn verify_owner(pipe: &File) -> io::Result<()> {
    let mut owner = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: out-pointers действительны; SD освобождается LocalFree.
    let result = unsafe {
        GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    // SAFETY: owner указывает внутрь живого security descriptor.
    let trusted = !owner.is_null() && unsafe { IsWellKnownSid(owner, WinLocalSystemSid) } != 0;
    unsafe { LocalFree(descriptor) };
    if trusted {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "pipe owner is not SYSTEM",
        ))
    }
}

/// Открывает только локальный pipe с явной маской доступа.
fn open_client(access: u32) -> io::Result<File> {
    let name: Vec<u16> = NAME.encode_utf16().chain([0]).collect();
    // SAFETY: NUL-terminated name, no inherited handle or template. Explicit
    // access and sharing avoid implicit file flags from std::fs::OpenOptions.
    let raw = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::other(format!(
            "Open pipe (access 0x{access:08x}): {}",
            io::Error::last_os_error()
        )));
    }
    // SAFETY: successful CreateFileW returns a uniquely owned handle.
    Ok(unsafe { File::from_raw_handle(raw) })
}

/// Совместимый heartbeat без обмена содержимым.
pub fn heartbeat() -> io::Result<()> {
    let mut pipe = open_client(CLIENT_ACCESS & !1)?;
    pipe.write_all(&[HEARTBEAT])?;
    thread::sleep(Duration::from_millis(500));
    Ok(())
}

/// Один короткий обмен. Callback получает None при выключенной интеграции;
/// clipboard читается только после явного запроса от проверенного сервера.
pub fn clipboard_heartbeat(
    handle: impl FnOnce(Option<Option<String>>) -> Option<String>,
    display: impl FnOnce(DisplayRequest) -> DisplayResult,
) -> io::Result<()> {
    let mut pipe = open_client(CLIENT_ACCESS)?;
    verify_owner(&pipe)?;
    pipe.write_all(&[LAYOUT_SET_HEARTBEAT])?;
    write_frame(
        &mut pipe,
        &Frame {
            request_id: 3,
            message: Message::LayoutState(crate::layout::snapshot()),
        },
    )?;
    let request = read_frame(&mut PipeReader::new(pipe.as_raw_handle()))?;
    let Message::LayoutSet(target) = request.message else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid layout request",
        ));
    };
    write_frame(
        &mut pipe,
        &Frame {
            request_id: request.request_id,
            message: Message::LayoutSetAck(target.is_none_or(crate::layout::request)),
        },
    )?;
    let request = read_frame(&mut PipeReader::new(pipe.as_raw_handle()))?;
    let message = match request.message {
        Message::ClipboardSync(text) => Message::ClipboardState(handle(Some(text))),
        Message::ClipboardOff => {
            handle(None);
            Message::ClipboardOff
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid clipboard request",
            ));
        }
    };
    write_frame(
        &mut pipe,
        &Frame {
            request_id: request.request_id,
            message,
        },
    )?;
    let request = read_frame(&mut PipeReader::new(pipe.as_raw_handle()))?;
    let Message::DisplayExchange(value) = request.message else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid display request",
        ));
    };
    write_frame(
        &mut pipe,
        &Frame {
            request_id: request.request_id,
            message: Message::DisplayReply(value.map(display)),
        },
    )?;
    thread::sleep(Duration::from_millis(200));
    Ok(())
}

/// Ограничивает общее время чтения локального кадра, включая неполные данные.
struct PipeReader {
    raw: RawHandle,
    deadline: Instant,
}
impl PipeReader {
    fn new(raw: RawHandle) -> Self {
        Self {
            raw,
            deadline: Instant::now() + Duration::from_secs(2),
        }
    }
}
impl Read for PipeReader {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        while Instant::now() < self.deadline {
            let mut available = 0_u32;
            // SAFETY: handle живёт в вызывающей функции; out-pointer валиден.
            if unsafe {
                PeekNamedPipe(
                    self.raw,
                    null_mut(),
                    0,
                    null_mut(),
                    &mut available,
                    null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            if available != 0 {
                let mut count = 0;
                let wanted = data.len().min(available as usize) as u32;
                // SAFETY: единственный читатель, буфер не меньше wanted.
                if unsafe { ReadFile(self.raw, data.as_mut_ptr(), wanted, &mut count, null_mut()) }
                    == 0
                {
                    return Err(io::Error::last_os_error());
                }
                return Ok(count as usize);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "pipe deadline"))
    }
}

#[derive(Default)]
struct State {
    available: bool,
    last: Option<(u32, Instant)>,
    clip_lease: Option<(u32, Instant)>,
    to_guest: Option<String>,
    to_host: Option<String>,
    display_pending: Option<(u32, Instant, DisplayRequest)>,
    display_result: Option<(u32, DisplayResult)>,
    layout: Option<(u32, Instant, LayoutSnapshot)>,
    layout_set_capable: bool,
    layout_pending: Option<(u32, Instant, u64)>,
}

/// Монитор с ограниченным состоянием; живёт в VGP worker, не в UI.
pub struct Monitor(Arc<Mutex<State>>);

impl Monitor {
    /// Запускает локальный сервер, повторяя создание после отказа.
    pub fn start() -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let worker = Arc::clone(&state);
        thread::spawn(move || {
            loop {
                match Server::new() {
                    Ok(server) => {
                        report("Pipe created; interactive ACL + medium integrity; listening");
                        update(&worker, |s| s.available = true);
                        server.run(&worker);
                        thread::sleep(Duration::from_secs(2));
                    }
                    Err(error) => {
                        report(&format!("Create pipe failed: {error}"));
                        update(&worker, |s| *s = State::default());
                        thread::sleep(Duration::from_secs(2));
                    }
                }
            }
        });
        Self(state)
    }

    /// Обновляет краткосрочное разрешение хоста; содержимое не сохраняется на диск.
    pub fn clipboard(&self, request: Option<Option<String>>) -> Option<String> {
        let session = self.snapshot().flatten();
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (Some(text), Some(id)) = (request, session) else {
            state.clear_clipboard();
            return None;
        };
        if !state.clip_active(id) {
            state.clear_clipboard();
        }
        state.clip_lease = Some((id, Instant::now()));
        if text.is_some() {
            state.to_guest = text;
            state.to_host = None;
        }
        state.to_host.take()
    }

    /// Принимает последнее задание только для живой консольной сессии.
    pub fn display(&self, request: Option<DisplayRequest>) -> Option<DisplayResult> {
        let session = self.snapshot().flatten();
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(id) = session else {
            state.display_pending = None;
            state.display_result = None;
            return request.map(|value| DisplayResult::failure(value.serial, 4));
        };
        if let Some(value) = request {
            state.display_pending = Some((id, Instant::now(), value));
            state.display_result = None;
        }
        state
            .display_result
            .take()
            .filter(|(sid, _)| *sid == id)
            .map(|(_, value)| value)
    }

    /// Принимает одно короткоживущее задание для активной сессии.
    pub fn request_layout(&self, target: u64) -> bool {
        let Some(id) = self.snapshot().flatten() else {
            return false;
        };
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !state.layout_set_capable
            || !state.layout.as_ref().is_some_and(|(sid, at, value)| {
                *sid == id && at.elapsed() < LEASE && value.loaded.contains(&target)
            })
        {
            return false;
        }
        state.layout_pending = Some((id, Instant::now(), target));
        true
    }

    /// Свежий снимок раскладок только от текущей консольной сессии.
    pub fn layout(&self) -> Option<LayoutSnapshot> {
        let id = self.snapshot().flatten()?;
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state
            .layout
            .as_ref()
            .filter(|(session, at, _)| *session == id && at.elapsed() < LEASE)
            .map(|(_, _, value)| value.clone())
    }

    /// None означает отказ сервера; Some(None) — ожидание интерактивного клиента.
    pub fn snapshot(&self) -> Option<Option<u32>> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !state.available {
            return None;
        }
        // SAFETY: функция не принимает указатели и возвращает ID консоли.
        let active = unsafe { WTSGetActiveConsoleSessionId() };
        Some(
            state
                .last
                .filter(|(id, at)| *id == active && at.elapsed() < LEASE)
                .map(|(id, _)| id),
        )
    }
}

impl State {
    fn clear_clipboard(&mut self) {
        self.clip_lease = None;
        self.to_guest = None;
        self.to_host = None;
    }

    fn clip_active(&self, id: u32) -> bool {
        self.clip_lease
            .is_some_and(|(session, at)| session == id && at.elapsed() < LEASE)
    }

    fn next_clipboard(&mut self, id: u32) -> Message {
        if self.clip_active(id) {
            Message::ClipboardSync(self.to_guest.take())
        } else {
            self.clear_clipboard();
            Message::ClipboardOff
        }
    }
}

/// Обновляет только короткий снимок без I/O под mutex.
fn update(state: &Mutex<State>, f: impl FnOnce(&mut State)) {
    f(&mut state.lock().unwrap_or_else(|e| e.into_inner()));
}

struct Server(File);

impl Server {
    /// Создаёт единственный локальный pipe с явной DACL.
    fn new() -> io::Result<Self> {
        let name: Vec<u16> = NAME.encode_utf16().chain([0]).collect();
        let sddl: Vec<u16> = SDDL.encode_utf16().chain([0]).collect();
        let mut descriptor: *mut c_void = null_mut();
        // SAFETY: строки NUL-terminated, out-pointer валиден; Windows выделяет SD.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        // SAFETY: SD живёт до возврата CreateNamedPipeW, имена и структура валидны.
        let raw = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                16384,
                16384,
                0,
                &attributes,
            )
        };
        let error = io::Error::last_os_error();
        // SAFETY: SD выделен API через LocalAlloc, освобождается ровно один раз.
        unsafe { LocalFree(descriptor) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(error);
        }
        // SAFETY: успешный CreateNamedPipeW передал уникальное владение handle.
        Ok(Self(unsafe { File::from_raw_handle(raw) }))
    }

    /// Блокирующий ConnectNamedPipe выполняется только в выделенном потоке.
    /// Успех означает реальное подключение (PIPE_WAIT), а не готовность слушать.
    fn run(&self, state: &Mutex<State>) {
        loop {
            let raw = self.0.as_raw_handle();
            // SAFETY: handle принадлежит self, synchronous PIPE_WAIT.
            let connected = unsafe { ConnectNamedPipe(raw, null_mut()) } != 0;
            if !connected {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                    report(&format!("Connect pipe failed: {error}"));
                    update(state, |s| *s = State::default());
                    return;
                }
            }
            self.receive(state);
            // SAFETY: закрывает только подключение, не сам handle.
            unsafe { DisconnectNamedPipe(raw) };
        }
    }

    /// Проверяет ID клиента через ядро и принимает только heartbeat.
    fn receive(&self, state: &Mutex<State>) {
        let raw = self.0.as_raw_handle();
        let mut session = 0;
        // SAFETY: session — валидный out-pointer, handle живой.
        if unsafe { GetNamedPipeClientSessionId(raw, &mut session) } == 0 {
            report(&format!(
                "Get client session failed: {}",
                io::Error::last_os_error()
            ));
            return;
        }
        // SAFETY: функция без указателей.
        let active = unsafe { WTSGetActiveConsoleSessionId() };
        if session == 0 || session == u32::MAX || session != active {
            report(&format!(
                "Rejected session {session}; active console {active}"
            ));
            return;
        }
        let mut reader = PipeReader::new(raw);
        let mut byte = [0];
        if reader.read_exact(&mut byte).is_err()
            || !matches!(
                byte[0],
                HEARTBEAT
                    | CLIPBOARD_HEARTBEAT
                    | DISPLAY_HEARTBEAT
                    | LAYOUT_HEARTBEAT
                    | LAYOUT_SET_HEARTBEAT
            )
        {
            report("Invalid or interrupted heartbeat");
            return;
        }
        let layout = if matches!(byte[0], LAYOUT_HEARTBEAT | LAYOUT_SET_HEARTBEAT) {
            match read_frame(&mut reader) {
                Ok(Frame {
                    request_id: 3,
                    message: Message::LayoutState(value),
                }) => value,
                _ => {
                    report("Invalid layout heartbeat");
                    return;
                }
            }
        } else {
            None
        };
        // SAFETY: сессия могла смениться во время чтения.
        if unsafe { WTSGetActiveConsoleSessionId() } != session {
            return;
        }
        update(state, |s| {
            if s.last.is_some_and(|(id, _)| id != session) {
                s.clear_clipboard();
                s.display_pending = None;
                s.display_result = None;
                s.layout_pending = None;
            }
            s.last = Some((session, Instant::now()));
            s.layout = layout.map(|value| (session, Instant::now(), value));
            s.layout_set_capable = byte[0] == LAYOUT_SET_HEARTBEAT;
            if !s.layout_set_capable {
                s.layout_pending = None;
            }
        });
        if byte[0] == LAYOUT_SET_HEARTBEAT {
            // SAFETY: повторная проверка активной консоли перед передачей команды.
            let active = unsafe { WTSGetActiveConsoleSessionId() };
            let target = {
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                s.layout_pending
                    .take()
                    .filter(|(sid, at, target)| {
                        *sid == session
                            && active == session
                            && at.elapsed() < Duration::from_secs(4)
                            && s.layout
                                .as_ref()
                                .is_some_and(|(_, _, v)| v.loaded.contains(target))
                    })
                    .map(|(_, _, target)| target)
            };
            let result = write_frame(
                &mut &self.0,
                &Frame {
                    request_id: 4,
                    message: Message::LayoutSet(target),
                },
            )
            .and_then(|_| read_frame(&mut PipeReader::new(raw)));
            match result {
                Ok(Frame {
                    request_id: 4,
                    message: Message::LayoutSetAck(confirmed),
                }) => {
                    if let Some(target) = target {
                        report(&format!(
                            "Layout target {target:016X}; confirmed={confirmed}"
                        ));
                    }
                }
                _ => {
                    report("Layout exchange failed");
                    return;
                }
            }
        }
        if matches!(
            byte[0],
            CLIPBOARD_HEARTBEAT | DISPLAY_HEARTBEAT | LAYOUT_HEARTBEAT | LAYOUT_SET_HEARTBEAT
        ) {
            let message = state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .next_clipboard(session);
            let enabled = matches!(&message, Message::ClipboardSync(_));
            let result = write_frame(
                &mut &self.0,
                &Frame {
                    request_id: 1,
                    message,
                },
            )
            .and_then(|_| read_frame(&mut PipeReader::new(raw)));
            match result {
                Ok(Frame {
                    request_id: 1,
                    message: Message::ClipboardState(text),
                }) if enabled => {
                    update(state, |s| {
                        if s.clip_active(session) && text.is_some() {
                            s.to_host = text;
                        }
                    });
                }
                Ok(Frame {
                    request_id: 1,
                    message: Message::ClipboardOff,
                }) if !enabled => {}
                _ => {
                    report("Heartbeat accepted; clipboard exchange failed");
                    return;
                }
            }
        }
        if matches!(
            byte[0],
            DISPLAY_HEARTBEAT | LAYOUT_HEARTBEAT | LAYOUT_SET_HEARTBEAT
        ) {
            // SAFETY: функция не принимает указатели.
            let active = unsafe { WTSGetActiveConsoleSessionId() };
            let request = state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .display_pending
                .take()
                .filter(|(id, at, _)| *id == session && session == active && at.elapsed() < LEASE)
                .map(|(_, _, value)| value);
            let result = write_frame(
                &mut &self.0,
                &Frame {
                    request_id: 2,
                    message: Message::DisplayExchange(request),
                },
            )
            .and_then(|_| read_frame(&mut PipeReader::new(raw)));
            if let Some(request) = request {
                let value = match result {
                    Ok(Frame {
                        request_id: 2,
                        message: Message::DisplayReply(Some(value)),
                    }) if value.serial == request.serial => value,
                    _ => DisplayResult::failure(request.serial, 3),
                };
                update(state, |s| s.display_result = Some((session, value)));
                report(&format!(
                    "Display request {}; result {} ({}x{})",
                    value.serial, value.code, value.width, value.height
                ));
                return;
            }
        }
        report(&format!("Heartbeat accepted; session {session}"));
    }
}

/// Сохраняет один диагностический снимок в защищённом каталоге службы.
fn report(message: &str) {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let _ = fs::write(dir.join("pipe-status.txt"), format!("{message}\n"));
    }
}
