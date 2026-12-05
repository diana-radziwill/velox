//! Фоновый VGP-канал одной Windows-сессии. IPC не ждёт гостевой ОС.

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
    Frame, Message, SESSION_EXTENSION, SessionStatus, VERSION, read_frame, write_frame,
};

const TIMEOUT: Duration = Duration::from_secs(3);
const INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Default)]
enum Status {
    #[default]
    Waiting,
    Connected {
        agent_version: String,
        rtt_ms: u64,
        session: Option<SessionStatus>,
    },
}

/// Владелец фонового worker, связанного с жизненным циклом QEMU.
pub struct GuestConnection {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<Status>>,
}

impl GuestConnection {
    /// Запускает повторное подключение в отдельном потоке.
    pub fn start(path: PathBuf) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(Status::Waiting));
        let worker_stop = Arc::clone(&stop);
        let worker_status = Arc::clone(&status);
        thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                if let Ok(mut stream) = UnixStream::connect(&path) {
                    let _ = run_session(&mut stream, &worker_stop, &worker_status);
                }
                set_status(&worker_status, Status::Waiting);
                wait(&worker_stop, INTERVAL);
            }
        });
        Self { stop, status }
    }

    /// Возвращает только подтверждённое handshake/heartbeat состояние.
    pub fn snapshot(&self) -> Value {
        match &*self.status.lock().unwrap_or_else(|e| e.into_inner()) {
            Status::Waiting => json!({"status": "waiting", "protocol": VERSION}),
            Status::Connected {
                agent_version,
                rtt_ms,
                session,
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

/// Host инициирует handshake, затем проверяет живость гостя каждые две секунды.
fn run_session(
    stream: &mut UnixStream,
    stop: &AtomicBool,
    status: &Mutex<Status>,
) -> io::Result<()> {
    let Message::HelloAck { agent_version } = exchange(stream, stop, 1, Message::Hello)? else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "VGP HelloAck"));
    };
    let supports_session = agent_version.ends_with(SESSION_EXTENSION);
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
        set_status(
            status,
            Status::Connected {
                agent_version: agent_version.clone(),
                rtt_ms,
                session,
            },
        );
        wait(stop, INTERVAL);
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
        let result = run_session(&mut host, &AtomicBool::new(false), &status);
        worker.join().unwrap();
        assert!(result.is_err());
        assert!(matches!(
            &*status.lock().unwrap(),
            Status::Connected { agent_version, .. } if agent_version == "0.1.0"
        ));
    }
}
