//! Синхронный QMP-клиент поверх локального Unix domain socket.
//!
//! Сокет QMP даёт административный доступ к гостю; путь должен находиться
//! внутри приватного каталога, доступного только владельцу процесса.

use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

const MAX_MESSAGE_BYTES: u64 = 1024 * 1024;

/// Ошибка транспорта, протокола или выполнения команды QMP.
#[derive(Debug)]
pub enum QmpError {
    /// Ошибка чтения или записи соединения.
    Io(io::Error),
    /// Некорректное JSON-сообщение.
    Json(serde_json::Error),
    /// Нарушен формат QMP или протокол обмена.
    Protocol(&'static str),
    /// QEMU вернул ошибку выполнения команды.
    Remote { class: String, description: String },
}

impl fmt::Display for QmpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "ошибка QMP I/O: {error}"),
            Self::Json(error) => write!(f, "ошибка QMP JSON: {error}"),
            Self::Protocol(error) => write!(f, "ошибка протокола QMP: {error}"),
            Self::Remote { class, description } => {
                write!(f, "QEMU отклонил команду ({class}): {description}")
            }
        }
    }
}

impl std::error::Error for QmpError {}

impl From<io::Error> for QmpError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for QmpError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// Соединение с QEMU Machine Protocol.
///
/// Асинхронные события, приходящие во время команды, накапливаются в очереди.
/// Отдельного фонового чтения пока нет, поэтому события между командами
/// будут прочитаны при следующем запросе.
pub struct QmpClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
    events: VecDeque<Value>,
}

impl QmpClient {
    /// Подключается к локальному QMP Unix socket и выполняет handshake.
    ///
    /// Для безопасности сокет должен размещаться в приватном каталоге.
    ///
    /// # Ошибки
    /// Возвращает ошибку соединения, тайм-аута, приветствия или QMP capabilities.
    pub fn connect_unix(path: &Path, timeout: Duration) -> Result<Self, QmpError> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let writer = stream.try_clone()?;
        let mut client = Self {
            reader: BufReader::new(stream),
            writer,
            next_id: 0,
            events: VecDeque::new(),
        };
        let greeting = client.read_message()?;
        if !greeting.get("QMP").is_some_and(Value::is_object) {
            return Err(QmpError::Protocol("не получено приветствие QMP"));
        }
        client.execute("qmp_capabilities", None)?;
        Ok(client)
    }

    /// Отправляет QMP-команду и возвращает поле `return` ответа.
    ///
    /// События `event` перед ответом складываются в очередь и не теряются.
    ///
    /// # Ошибки
    /// Возвращает ошибку транспорта, протокола или ответ `error` от QEMU.
    pub fn execute(&mut self, name: &str, arguments: Option<Value>) -> Result<Value, QmpError> {
        if name.is_empty() {
            return Err(QmpError::Protocol("пустое имя команды"));
        }
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(QmpError::Protocol("переполнение идентификатора команды"))?;
        let id = self.next_id;
        let mut command = json!({"execute": name, "id": id});
        if let Some(arguments) = arguments {
            if !arguments.is_object() {
                return Err(QmpError::Protocol("аргументы команды должны быть объектом"));
            }
            command["arguments"] = arguments;
        }
        serde_json::to_writer(&mut self.writer, &command)?;
        self.writer.write_all(b"\r\n")?;
        self.writer.flush()?;

        loop {
            let message = self.read_message()?;
            if message.get("event").is_some() {
                self.events.push_back(message);
                continue;
            }
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                return Err(QmpError::Protocol("несовпадение идентификатора ответа"));
            }
            if let Some(error) = message.get("error") {
                return Err(QmpError::Remote {
                    class: error
                        .get("class")
                        .and_then(Value::as_str)
                        .unwrap_or("Unknown")
                        .to_owned(),
                    description: error
                        .get("desc")
                        .and_then(Value::as_str)
                        .unwrap_or("ошибка без описания")
                        .to_owned(),
                });
            }
            return message
                .get("return")
                .cloned()
                .ok_or(QmpError::Protocol("в ответе отсутствует return или error"));
        }
    }

    /// Извлекает события, полученные во время последнего выполнения команд.
    #[must_use]
    pub fn drain_events(&mut self) -> Vec<Value> {
        self.events.drain(..).collect()
    }

    /// Читает одно ограниченное по размеру JSON-сообщение.
    fn read_message(&mut self) -> Result<Value, QmpError> {
        let mut bytes = Vec::new();
        let size = self
            .reader
            .by_ref()
            .take(MAX_MESSAGE_BYTES + 1)
            .read_until(b'\n', &mut bytes)?;
        if size == 0 {
            return Err(QmpError::Protocol("QMP-соединение закрыто"));
        }
        if size as u64 > MAX_MESSAGE_BYTES {
            return Err(QmpError::Protocol("превышен лимит размера QMP-сообщения"));
        }
        if bytes.last() != Some(&b'\n') {
            return Err(QmpError::Protocol("незавершённое QMP-сообщение"));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::thread;

    /// Приватный каталог тестового Unix-сокета.
    struct TestSocketDir(std::path::PathBuf);

    impl TestSocketDir {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let root = std::env::temp_dir();
            for _ in 0..100 {
                let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let path = root.join(format!("velox-qmp-test-{}-{serial}", std::process::id()));
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => panic!("нельзя создать тестовый каталог: {error}"),
                }
            }
            panic!("не найден свободный тестовый каталог");
        }

        fn socket(&self) -> std::path::PathBuf {
            self.0.join("qmp.sock")
        }
    }

    impl Drop for TestSocketDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.socket());
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    fn mock_server(
        handler: impl FnOnce(BufReader<UnixStream>, UnixStream) + Send + 'static,
    ) -> (TestSocketDir, thread::JoinHandle<()>) {
        let dir = TestSocketDir::new();
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let reader = BufReader::new(stream.try_clone().unwrap());
            handler(reader, stream);
        });
        (dir, handle)
    }

    fn greeting(writer: &mut UnixStream) {
        writer
            .write_all(b"{\"QMP\":{\"version\":{},\"capabilities\":[]}}\r\n")
            .unwrap();
    }

    fn read_command(reader: &mut BufReader<UnixStream>) -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn handshake_and_status_query() {
        let (dir, server) = mock_server(|mut reader, mut writer| {
            greeting(&mut writer);
            let caps = read_command(&mut reader);
            assert_eq!(caps["execute"], "qmp_capabilities");
            writeln!(writer, "{}", json!({"return": {}, "id": caps["id"]})).unwrap();
            let command = read_command(&mut reader);
            assert_eq!(command["execute"], "query-status");
            writeln!(writer, "{}", json!({"event": "STOP", "data": {}})).unwrap();
            writeln!(
                writer,
                "{}",
                json!({"return": {"status": "running"}, "id": command["id"]})
            )
            .unwrap();
        });
        let mut client = QmpClient::connect_unix(&dir.socket(), Duration::from_secs(3)).unwrap();
        assert_eq!(
            client.execute("query-status", None).unwrap()["status"],
            "running"
        );
        assert_eq!(client.drain_events()[0]["event"], "STOP");
        server.join().unwrap();
    }

    #[test]
    fn rejects_invalid_greeting() {
        let (dir, server) = mock_server(|_reader, mut writer| {
            writer.write_all(b"{\"unexpected\":true}\n").unwrap();
        });
        assert!(matches!(
            QmpClient::connect_unix(&dir.socket(), Duration::from_secs(3)),
            Err(QmpError::Protocol(_))
        ));
        server.join().unwrap();
    }

    #[test]
    fn propagates_remote_errors() {
        let (dir, server) = mock_server(|mut reader, mut writer| {
            greeting(&mut writer);
            let caps = read_command(&mut reader);
            writeln!(writer, "{}", json!({"return": {}, "id": caps["id"]})).unwrap();
            let command = read_command(&mut reader);
            writeln!(
                writer,
                "{}",
                json!({"error": {"class": "CommandNotFound", "desc": "unknown"}, "id": command["id"]})
            )
            .unwrap();
        });
        let mut client = QmpClient::connect_unix(&dir.socket(), Duration::from_secs(3)).unwrap();
        assert!(matches!(
            client.execute("unsupported-command", None),
            Err(QmpError::Remote { class, .. }) if class == "CommandNotFound"
        ));
        server.join().unwrap();
    }

    #[test]
    fn missing_socket_returns_io_error() {
        let dir = TestSocketDir::new();
        assert!(matches!(
            QmpClient::connect_unix(&dir.socket(), Duration::from_millis(100)),
            Err(QmpError::Io(_))
        ));
    }
}
