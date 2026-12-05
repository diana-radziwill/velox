//! Низкоуровневая FFI-граница; наружу не выходят raw handles или указатели.

use std::{
    ffi::c_void,
    fs::{self, File},
    io::{self, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_INBOUND, ReadFile,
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
const TICK: Duration = Duration::from_millis(100);
const LEASE: Duration = Duration::from_secs(8);

// SYSTEM владеет сервером. Клиенту доступны запись данных, атрибуты,
// READ_CONTROL и SYNCHRONIZE, но не FILE_CREATE_PIPE_INSTANCE (0x4).
// Medium integrity разрешает обычному интерактивному процессу запись.
const CLIENT_ACCESS: u32 = 0x0012_019a;
const SDDL: &str = "D:P(A;;GA;;;SY)(A;;0x0012019a;;;IU)S:(ML;;NW;;;ME)";

/// Отправляет единственный байт; клиент не передаёт серверу токен impersonation.
pub fn heartbeat() -> io::Result<()> {
    let name: Vec<u16> = NAME.encode_utf16().chain([0]).collect();
    // SAFETY: NUL-terminated name, no inherited handle or template. Explicit
    // access and sharing avoid implicit file flags from std::fs::OpenOptions.
    let raw = unsafe {
        CreateFileW(
            name.as_ptr(),
            CLIENT_ACCESS,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::other(format!(
            "Open pipe (access 0x{CLIENT_ACCESS:08x}): {}",
            io::Error::last_os_error()
        )));
    }
    // SAFETY: successful CreateFileW returns a uniquely owned handle.
    let mut pipe = unsafe { File::from_raw_handle(raw) };
    pipe.write_all(&[HEARTBEAT])
        .map_err(|error| io::Error::other(format!("Write heartbeat: {error}")))?;
    // Сервер опрашивает pipe с ограниченным интервалом.
    thread::sleep(Duration::from_millis(500));
    Ok(())
}

#[derive(Default)]
struct State {
    available: bool,
    last: Option<(u32, Instant)>,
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

/// Обновляет только короткий снимок без I/O под mutex.
fn update(state: &Mutex<State>, f: impl FnOnce(&mut State)) {
    f(&mut state.lock().unwrap_or_else(|e| e.into_inner()));
}

struct Server(OwnedHandle);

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
                PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                64,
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
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(raw) }))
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
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            let mut available = 0_u32;
            // SAFETY: Peek не потребляет данные; out-pointer валиден.
            let ok = unsafe {
                PeekNamedPipe(raw, null_mut(), 0, null_mut(), &mut available, null_mut())
            };
            if ok == 0 {
                report(&format!("Peek pipe failed: {}", io::Error::last_os_error()));
                return;
            }
            if available > 0 {
                let mut byte = 0_u8;
                let mut read = 0_u32;
                // SAFETY: один читатель, Peek подтвердил доступность байта.
                let ok = unsafe { ReadFile(raw, &mut byte, 1, &mut read, null_mut()) };
                if ok != 0 && read == 1 && byte == HEARTBEAT {
                    update(state, |s| s.last = Some((session, Instant::now())));
                    report(&format!("Heartbeat accepted; session {session}"));
                } else {
                    report("Invalid or interrupted heartbeat");
                }
                return;
            }
            thread::sleep(TICK);
        }
        report("Heartbeat read deadline expired");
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
