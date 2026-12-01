//! Управление временным headless-процессом QEMU для smoke-тестов.
//!
//! Этот модуль пока не запускает Windows: он проверяет запуск, QMP и завершение.
//! Временный QMP TCP-порт слушает только loopback и не предназначен для production.

use crate::{QemuCommand, QmpClient, QmpError};
use serde_json::Value;
use std::fmt;
use std::io;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Ошибка запуска или управления процессом QEMU.
#[derive(Debug)]
pub enum ProcessError {
    /// Сбой ОС при работе с процессом или сокетом.
    Io(io::Error),
    /// Ошибка при обмене QMP.
    Qmp(QmpError),
    /// Процесс завершился до успешного QMP handshake.
    Exited,
    /// Превышено время ожидания готовности или остановки процесса.
    Timeout,
}

impl fmt::Display for ProcessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "ошибка процесса QEMU: {error}"),
            Self::Qmp(error) => write!(f, "ошибка QMP: {error}"),
            Self::Exited => write!(f, "QEMU завершился до готовности QMP"),
            Self::Timeout => write!(f, "превышено время ожидания QEMU"),
        }
    }
}

impl std::error::Error for ProcessError {}

impl From<io::Error> for ProcessError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<QmpError> for ProcessError {
    fn from(error: QmpError) -> Self {
        Self::Qmp(error)
    }
}

/// Временная сессия QEMU с управляемым дочерним процессом.
///
/// При уничтожении сессии процесс принудительно завершается, если ещё работает.
/// Для будущего демона потребуется другое правило владения процессами.
pub struct QemuProcess {
    child: Child,
    qmp: QmpClient,
}

impl QemuProcess {
    /// Запускает QEMU без оборудования и без гостевой ОС.
    ///
    /// Используется только для проверки наличия QEMU и работоспособности QMP.
    /// QMP прослушивает временный TCP-порт исключительно на 127.0.0.1.
    ///
    /// # Ошибки
    /// Возвращает ошибку запуска, раннего завершения или истечения тайм-аута.
    pub fn start_headless(
        executable: &Path,
        startup_timeout: Duration,
    ) -> Result<Self, ProcessError> {
        Self::spawn_with_qmp(executable, &smoke_arguments(), startup_timeout)
    }

    /// Запускает QEMU по проверенному плану и подключается к локальному QMP.
    ///
    /// Не меняет переданный набор аргументов, кроме добавления собственного
    /// loopback QMP. При закрытии CLI процесс будет остановлен.
    ///
    /// # Ошибки
    /// Возвращает ошибку при сбое запуска или недоступности QMP.
    pub fn start_command(
        executable: &Path,
        command: &QemuCommand,
        startup_timeout: Duration,
    ) -> Result<Self, ProcessError> {
        Self::spawn_with_qmp(executable, &command.args, startup_timeout)
    }

    /// Запрашивает штатное выключение гостя через ACPI.
    ///
    /// # Ошибки
    /// Возвращает ошибку при отклонении команды QMP.
    pub fn request_guest_shutdown(&mut self) -> Result<(), ProcessError> {
        self.qmp.execute("system_powerdown", None)?;
        Ok(())
    }

    /// Ожидает окончания процесса; после тайм-аута аварийно завершает его.
    ///
    /// # Ошибки
    /// Возвращает Timeout, если штатное завершение не произошло вовремя.
    pub fn wait_for_exit(&mut self, timeout: Duration) -> Result<(), ProcessError> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.child.try_wait()?.is_some() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                terminate(&mut self.child);
                return Err(ProcessError::Timeout);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Создаёт управляемый процесс и устанавливает отдельный канал QMP.
    fn spawn_with_qmp(
        executable: &Path,
        args: &[impl AsRef<std::ffi::OsStr>],
        startup_timeout: Duration,
    ) -> Result<Self, ProcessError> {
        if startup_timeout.is_zero() {
            return Err(ProcessError::Timeout);
        }
        // Порт освобождается перед запуском QEMU; здесь остаётся небольшое
        // окно гонки, которое уберём с Unix Socket в Linux-бэкенде.
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        drop(listener);

        let mut child = Command::new(executable)
            .args(args)
            .arg("-qmp")
            .arg(format!("tcp:{address},server=on,wait=off"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;

        let deadline = Instant::now() + startup_timeout;
        loop {
            if child.try_wait()?.is_some() {
                return Err(ProcessError::Exited);
            }
            if Instant::now() >= deadline {
                terminate(&mut child);
                return Err(ProcessError::Timeout);
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            let attempt = remaining.min(Duration::from_millis(250));
            match QmpClient::connect_tcp(address, attempt) {
                Ok(qmp) => return Ok(Self { child, qmp }),
                Err(_) => thread::sleep(Duration::from_millis(25)),
            }
        }
    }

    /// Запрашивает текущее состояние исполнения через QMP.
    ///
    /// # Ошибки
    /// Возвращает сбой QMP или некорректный ответ.
    pub fn query_status(&mut self) -> Result<Value, ProcessError> {
        self.qmp.execute("query-status", None).map_err(Into::into)
    }

    /// Завершает QEMU командой QMP quit с ограниченным ожиданием.
    ///
    /// Если QEMU не завершился вовремя, процесс принудительно останавливается.
    ///
    /// # Ошибки
    /// Возвращает ошибку QMP или истечение времени ожидания.
    pub fn shutdown(mut self, timeout: Duration) -> Result<(), ProcessError> {
        // QEMU может закрыть сокет до ответа quit, поэтому успешное
        // завершение процесса является главным критерием.
        let _ = self.qmp.execute("quit", None);
        let deadline = Instant::now() + timeout;
        loop {
            if self.child.try_wait()?.is_some() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                terminate(&mut self.child);
                return Err(ProcessError::Timeout);
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for QemuProcess {
    fn drop(&mut self) {
        terminate(&mut self.child);
    }
}

/// Формирует аргументы временного headless QEMU, без командной оболочки.
fn smoke_arguments() -> Vec<String> {
    vec![
        "-machine".into(),
        "none".into(),
        "-accel".into(),
        "tcg".into(),
        "-nodefaults".into(),
        "-display".into(),
        "none".into(),
        "-S".into(),
    ]
}

/// Освобождает ресурс дочернего процесса, если он ещё выполняется.
fn terminate(child: &mut Child) {
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoke_profile_is_headless_and_local() {
        let args = smoke_arguments();
        assert!(args.contains(&"none".to_owned()));
        assert!(args.contains(&"tcg".to_owned()));
        assert!(!args.contains(&"-qmp".to_owned()));
        assert!(args.contains(&"-S".to_owned()));
    }

    #[test]
    fn missing_executable_returns_io_error() {
        let path = Path::new("velox-no-such-qemu-binary-2039");
        let result = QemuProcess::start_headless(path, Duration::from_secs(1));
        assert!(matches!(result, Err(ProcessError::Io(_))));
    }

    #[test]
    fn zero_timeout_is_rejected() {
        let result = QemuProcess::start_headless(Path::new("qemu-system-x86_64"), Duration::ZERO);
        assert!(matches!(result, Err(ProcessError::Timeout)));
    }
}
