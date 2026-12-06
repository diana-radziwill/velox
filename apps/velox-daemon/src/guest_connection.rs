//! Фоновый VGP-канал одной Windows-сессии. IPC не ждёт гостевой ОС.

use crate::clipboard::Clipboard;
use crate::display::Display;
use serde_json::{Value, json};
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};
use velox_protocol::{
    CLIPBOARD_EXTENSION, DISPLAY_EXTENSION, Frame, LAYOUT_EXTENSION, LAYOUT_SET_EXTENSION, Message,
    SESSION_EXTENSION, SessionStatus, VERSION, layout::LayoutSnapshot, read_frame, write_frame,
};

const TIMEOUT: Duration = Duration::from_secs(3);
const INTERVAL: Duration = Duration::from_secs(2);
const LAYOUT_INTERVAL: Duration = Duration::from_millis(350);
type LayoutPending = Option<(u32, Instant, u64)>;

#[derive(Clone, Default)]
enum Status {
    #[default]
    Waiting,
    Connected {
        agent_version: String,
        rtt_ms: u64,
        session: Option<SessionStatus>,
        layout: Option<LayoutSnapshot>,
        layout_delivery: Option<(u64, bool)>,
    },
}

/// Владелец фонового worker, связанного с жизненным циклом QEMU.
pub struct GuestConnection {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<Status>>,
    clipboard: Arc<Mutex<Clipboard>>,
    display: Arc<Mutex<Display>>,
    layout_pending: Arc<Mutex<LayoutPending>>,
}

impl GuestConnection {
    /// Запускает повторное подключение в отдельном потоке.
    pub fn start(path: PathBuf) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(Status::Waiting));
        let clipboard = Arc::new(Mutex::new(Clipboard::default()));
        let worker_clipboard = Arc::clone(&clipboard);
        let display = Arc::new(Mutex::new(Display::default()));
        let worker_display = Arc::clone(&display);
        let layout_pending = Arc::new(Mutex::new(None));
        let worker_layout = Arc::clone(&layout_pending);
        let worker_stop = Arc::clone(&stop);
        let worker_status = Arc::clone(&status);
        thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                if let Ok(mut stream) = UnixStream::connect(&path) {
                    let _ = run_session(
                        &mut stream,
                        &worker_stop,
                        &worker_status,
                        &worker_clipboard,
                        &worker_display,
                        &worker_layout,
                    );
                }
                worker_clipboard
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .revoke(None);
                worker_display
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .cancel();
                set_status(&worker_status, Status::Waiting);
                *worker_layout.lock().unwrap_or_else(|e| e.into_inner()) = None;
                wait(&worker_stop, INTERVAL);
            }
        });
        Self {
            stop,
            status,
            clipboard,
            display,
            layout_pending,
        }
    }

    /// Разрешает обмен только при согласованном extension и живой сессии.
    pub fn renew_clipboard(
        &self,
        owner: &str,
        text: Option<String>,
    ) -> Result<Option<String>, String> {
        let connected = matches!(
            &*self.status.lock().unwrap_or_else(|e| e.into_inner()),
            Status::Connected { agent_version, session: Some(SessionStatus::Connected(_)), .. }
                if agent_version.contains(CLIPBOARD_EXTENSION)
        );
        if !connected {
            return Err("Clipboard extension or Session Agent unavailable".into());
        }
        Ok(self
            .clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .renew(owner, text))
    }

    /// Отзывает разрешение без ожидания VGP.
    pub fn revoke_clipboard(&self, owner: Option<&str>) {
        self.clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .revoke(owner);
    }

    /// Запрашивает режим только при подтверждённой интерактивной сессии.
    pub fn request_display(&self, width: u16, height: u16, nearest: bool) -> Result<u32, String> {
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        let Status::Connected {
            agent_version,
            session: Some(SessionStatus::Connected(session)),
            ..
        } = &*status
        else {
            return Err("Session Agent unavailable".into());
        };
        if !agent_version.contains(DISPLAY_EXTENSION) {
            return Err("Display extension unavailable; update Guest Tools".into());
        }
        self.display
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue(width, height, nearest, *session)
    }

    /// Снимок результата по serial, не блокирует UI на VGP.
    pub fn display_status(&self, serial: u32) -> Value {
        self.display
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot(serial)
    }

    /// Принимает запрос только для загруженного HKL текущей сессии.
    pub fn request_layout(&self, target: u64) -> Result<(), String> {
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        let Status::Connected {
            agent_version,
            session: Some(SessionStatus::Connected(session)),
            layout: Some(value),
            ..
        } = &*status
        else {
            return Err("Layout snapshot unavailable".into());
        };
        if !agent_version.contains(LAYOUT_SET_EXTENSION) {
            return Err("Layout set extension unavailable; update Guest Tools".into());
        }
        if !value.loaded.contains(&target) {
            return Err("HKL not loaded in Windows".into());
        }
        *self
            .layout_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((*session, Instant::now(), target));
        Ok(())
    }

    /// Возвращает только подтверждённое handshake/heartbeat состояние.
    pub fn snapshot(&self) -> Value {
        match &*self.status.lock().unwrap_or_else(|e| e.into_inner()) {
            Status::Waiting => json!({"status": "waiting", "protocol": VERSION}),
            Status::Connected {
                agent_version,
                rtt_ms,
                session,
                layout,
                layout_delivery,
            } => json!({
                "status": "connected",
                "protocol": VERSION,
                "agent_version": agent_version,
                "rtt_ms": rtt_ms,
                "session_agent": match session {
                    None => "unsupported",
                    Some(SessionStatus::Unavailable) => "unavailable",
                    Some(SessionStatus::Waiting) => "waiting",
                    Some(SessionStatus::Connected(_)) => "connected",
                },
                "layout": layout.as_ref().map(|value| json!({
                    "active_hkl": format!("{:016X}", value.active),
                    "loaded_hkl": value.loaded.iter().map(|id| format!("{id:016X}")).collect::<Vec<_>>(),
                })),
                "layout_delivery": layout_delivery.map(|(target, accepted)| json!({
                    "target_hkl": format!("{target:016X}"),
                    "service_accepted": accepted,
                })),
                "session_id": match session {
                    Some(SessionStatus::Connected(id)) => Some(*id),
                    _ => None,
                }
            }),
        }
    }
}

impl Drop for GuestConnection {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Обновляет небольшой snapshot, не удерживая lock при вводе-выводе.
fn set_status(status: &Mutex<Status>, value: Status) {
    *status.lock().unwrap_or_else(|e| e.into_inner()) = value;
}

/// Ожидание с быстрой отменой при завершении ВМ.
fn wait(stop: &AtomicBool, duration: Duration) {
    let deadline = Instant::now() + duration;
    while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
}

/// Ограничивает общее время чтения кадра, а не каждого отдельного байта.
struct DeadlineReader<'a> {
    stream: &'a mut UnixStream,
    deadline: Instant,
    stop: &'a AtomicBool,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if self.stop.load(Ordering::Acquire) || remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "VGP deadline"));
        }
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(data)
    }
}

/// Отправляет один запрос и проверяет корреляцию ответа.
fn exchange(
    stream: &mut UnixStream,
    stop: &AtomicBool,
    id: u32,
    message: Message,
) -> io::Result<Message> {
    stream.set_write_timeout(Some(TIMEOUT))?;
    write_frame(
        stream,
        &Frame {
            request_id: id,
            message,
        },
    )?;
    let reply = read_frame(&mut DeadlineReader {
        stream,
        deadline: Instant::now() + TIMEOUT,
        stop,
    })?;
    if reply.request_id != id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "VGP request ID mismatch",
        ));
    }
    Ok(reply.message)
}

/// Host инициирует handshake; при поддержке layout использует быстрый цикл.
fn run_session(
    stream: &mut UnixStream,
    stop: &AtomicBool,
    status: &Mutex<Status>,
    clipboard: &Mutex<Clipboard>,
    display: &Mutex<Display>,
    layout_pending: &Mutex<LayoutPending>,
) -> io::Result<()> {
    let Message::HelloAck { agent_version } = exchange(stream, stop, 1, Message::Hello)? else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "VGP HelloAck"));
    };
    let supports_session = agent_version.ends_with(SESSION_EXTENSION);
    let supports_clipboard = agent_version.contains(CLIPBOARD_EXTENSION);
    let supports_display = agent_version.contains(DISPLAY_EXTENSION);
    let supports_layout = agent_version.contains(LAYOUT_EXTENSION);
    let supports_layout_set = agent_version.contains(LAYOUT_SET_EXTENSION);
    let mut previous_session = None;
    let mut layout_session = None;
    let mut layout_delivery = None;
    let mut id = 2_u32;
    while !stop.load(Ordering::Acquire) {
        let started = Instant::now();
        if exchange(stream, stop, id, Message::Ping)? != Message::Pong {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "VGP Pong"));
        }
        let rtt_ms = started.elapsed().as_millis() as u64;
        id = id.checked_add(1).unwrap_or(2);
        let session = if supports_session {
            let Message::SessionStatusAck(value) =
                exchange(stream, stop, id, Message::SessionStatus)?
            else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "VGP SessionStatusAck",
                ));
            };
            id = id.checked_add(1).unwrap_or(2);
            Some(value)
        } else {
            None
        };
        let layout = if supports_layout && matches!(session, Some(SessionStatus::Connected(_))) {
            let Message::LayoutState(value) = exchange(stream, stop, id, Message::LayoutQuery)?
            else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "VGP layout reply",
                ));
            };
            id = id.checked_add(1).unwrap_or(2);
            value
        } else {
            None
        };
        if layout_session != session {
            layout_session = session;
            layout_delivery = None;
        }
        let pending = layout_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some((sid, at, target)) = pending
            && supports_layout_set
            && session == Some(SessionStatus::Connected(sid))
            && at.elapsed() < Duration::from_secs(4)
            && layout
                .as_ref()
                .is_some_and(|value| value.loaded.contains(&target) && value.active != target)
        {
            let Message::LayoutSetAck(accepted) =
                exchange(stream, stop, id, Message::LayoutSet(Some(target)))?
            else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "VGP layout set reply",
                ));
            };
            layout_delivery = Some((target, accepted));
            id = id.checked_add(1).unwrap_or(2);
        }
        set_status(
            status,
            Status::Connected {
                agent_version: agent_version.clone(),
                rtt_ms,
                session,
                layout,
                layout_delivery,
            },
        );
        if supports_clipboard {
            if previous_session != session {
                clipboard
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .revoke(None);
                previous_session = session;
            }
            let (request, owner) = clipboard
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .next(matches!(session, Some(SessionStatus::Connected(_))));
            let enabled = matches!(&request, Message::ClipboardSync(_));
            match exchange(stream, stop, id, request)? {
                Message::ClipboardState(text) if enabled => {
                    clipboard
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .accept(owner.as_deref(), text);
                }
                Message::ClipboardOff if !enabled => {}
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "VGP clipboard reply",
                    ));
                }
            }
            id = id.checked_add(1).unwrap_or(2);
        }
        if supports_display {
            let session_id = match session {
                Some(SessionStatus::Connected(id)) => Some(id),
                _ => None,
            };
            let request = display
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .next(session_id);
            let Message::DisplayReply(result) =
                exchange(stream, stop, id, Message::DisplayExchange(request))?
            else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "VGP display reply",
                ));
            };
            if let Some(result) = result {
                display
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .accept(result);
            }
            id = id.checked_add(1).unwrap_or(2);
        }
        wait(
            stop,
            if supports_layout && matches!(session, Some(SessionStatus::Connected(_))) {
                LAYOUT_INTERVAL
            } else {
                INTERVAL
            },
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_rejects_mismatched_response() {
        let (mut host, mut guest) = UnixStream::pair().unwrap();
        let worker = thread::spawn(move || {
            assert_eq!(read_frame(&mut guest).unwrap().message, Message::Ping);
            write_frame(
                &mut guest,
                &Frame {
                    request_id: 9,
                    message: Message::Pong,
                },
            )
            .unwrap();
        });
        assert_eq!(
            exchange(&mut host, &AtomicBool::new(false), 2, Message::Ping)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        worker.join().unwrap();
    }

    #[test]
    fn session_confirms_handshake_and_heartbeat() {
        let (mut host, mut guest) = UnixStream::pair().unwrap();
        let worker = thread::spawn(move || {
            let hello = read_frame(&mut guest).unwrap();
            assert_eq!(hello.message, Message::Hello);
            write_frame(
                &mut guest,
                &Frame {
                    request_id: hello.request_id,
                    message: Message::HelloAck {
                        agent_version: "0.1.0".into(),
                    },
                },
            )
            .unwrap();
            let ping = read_frame(&mut guest).unwrap();
            assert_eq!(ping.message, Message::Ping);
            write_frame(
                &mut guest,
                &Frame {
                    request_id: ping.request_id,
                    message: Message::Pong,
                },
            )
            .unwrap();
        });
        let status = Mutex::new(Status::Waiting);
        // После первого Pong peer закрывается; следующий heartbeat завершается ошибкой.
        let result = run_session(
            &mut host,
            &AtomicBool::new(false),
            &status,
            &Mutex::new(Clipboard::default()),
            &Mutex::new(Display::default()),
            &Mutex::new(None),
        );
        worker.join().unwrap();
        assert!(result.is_err());
        assert!(matches!(
            &*status.lock().unwrap(),
            Status::Connected { agent_version, .. } if agent_version == "0.1.0"
        ));
    }
}
