//! Синхронный QMP-клиент для первого этапа интеграции с QEMU.
//!
//! TCP допускается только для тестирования на loopback. Производственная реализация
//! должна использовать локальный сокет, не выставляя QMP в сеть.

use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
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
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    next_id: u64,
    events: VecDeque<Value>,
}

impl QmpClient {
    /// Подключается к QMP на локальном TCP-порту и выполняет handshake.
    ///
    /// Используйте только loopback: QMP предоставляет административный доступ к ВМ.
    ///
    /// # Ошибки
    /// Возвращает ошибку соединения, тайм-аута, приветствия или QMP capabilities.
    pub fn connect_tcp(address: SocketAddr, timeout: Duration) -> Result<Self, QmpError> {
        if !address.ip().is_loopback() {
            return Err(QmpError::Protocol("QMP TCP разрешён только через loopback"));
        }
        let stream = TcpStream::connect_timeout(&address, timeout)?;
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
    use std::net::TcpListener;
    use std::thread;

    fn mock_server(
        handler: impl FnOnce(BufReader<TcpStream>, TcpStream) + Send + 'static,
    ) -> (SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let reader = BufReader::new(stream.try_clone().unwrap());
            handler(reader, stream);
        });
        (address, handle)
    }

    fn greeting(writer: &mut TcpStream) {
        writer
            .write_all(b"{\"QMP\":{\"version\":{},\"capabilities\":[]}}\r\n")
            .unwrap();
    }

    fn read_command(reader: &mut BufReader<TcpStream>) -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn handshake_and_status_query() {
        let (address, server) = mock_server(|mut reader, mut writer| {
            greeting(&mut writer);
            let capabilities = read_command(&mut reader);
            assert_eq!(capabilities["execute"], "qmp_capabilities");
            let reply = json!({"return": {}, "id": capabilities["id"]});
            writeln!(writer, "{reply}").unwrap();

            let request = read_command(&mut reader);
            assert_eq!(request["execute"], "query-status");
            writeln!(writer, "{}", json!({"event": "STOP", "data": {}})).unwrap();
            writeln!(
                writer,
                "{}",
                json!({"return": {"status": "running"}, "id": request["id"]})
            )
            .unwrap();
        });

        let mut client = QmpClient::connect_tcp(address, Duration::from_secs(3)).unwrap();
        let result = client.execute("query-status", None).unwrap();
        assert_eq!(result["status"], "running");
        let events = client.drain_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["event"], "STOP");
        server.join().unwrap();
    }

    #[test]
    fn rejects_non_loopback() {
        let address = "192.0.2.1:4444".parse().unwrap();
        assert!(matches!(
            QmpClient::connect_tcp(address, Duration::from_millis(10)),
            Err(QmpError::Protocol(_))
        ));
    }

    #[test]
    fn rejects_invalid_greeting() {
        let (address, server) = mock_server(|_reader, mut writer| {
            writer.write_all(b"{\"unexpected\":true}\n").unwrap();
        });
        assert!(matches!(
            QmpClient::connect_tcp(address, Duration::from_secs(3)),
            Err(QmpError::Protocol(_))
        ));
        server.join().unwrap();
    }

    #[test]
    fn propagates_remote_errors() {
        let (address, server) = mock_server(|mut reader, mut writer| {
            greeting(&mut writer);
            let capabilities = read_command(&mut reader);
            writeln!(
                writer,
                "{}",
                json!({"return": {}, "id": capabilities["id"]})
            )
            .unwrap();
            let request = read_command(&mut reader);
            writeln!(
                writer,
                "{}",
                json!({"error": {"class": "CommandNotFound", "desc": "unknown"}, "id": request["id"]})
            )
            .unwrap();
        });
        let mut client = QmpClient::connect_tcp(address, Duration::from_secs(3)).unwrap();
        assert!(matches!(
            client.execute("unsupported-command", None),
            Err(QmpError::Remote { class, .. }) if class == "CommandNotFound"
        ));
        server.join().unwrap();
    }
}
