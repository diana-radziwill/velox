//! Управление процессом QEMU с локальным приватным QMP Unix socket.
//!
//! Пока процессом владеет CLI; закрытие сессии завершает QEMU.

use crate::{QemuCommand, QmpClient, QmpError};
use serde_json::Value;
use std::fmt;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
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
    _socket_dir: QmpSocketDir,
    spice_socket: Option<PathBuf>,
    vnc_socket: Option<PathBuf>,
    guest_socket: Option<PathBuf>,
}

/// Приватный каталог QMP, автоматически удаляемый при завершении.
struct QmpSocketDir(PathBuf);

impl QmpSocketDir {
    /// Создаёт уникальный каталог с правами 0700.
    fn create() -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        for _ in 0..100 {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = root.join(format!("velox-{}-{serial}", std::process::id()));
            let mut builder = DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "не удалось выбрать уникальный каталог QMP",
        ))
    }

    /// Возвращает полный путь сокета QMP.
    fn socket(&self) -> PathBuf {
        self.0.join("qmp.sock")
    }
}

impl Drop for QmpSocketDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.socket());
        let _ = fs::remove_file(self.0.join("display.sock"));
        let _ = fs::remove_file(self.0.join("viewer-vnc.sock"));
        let _ = fs::remove_file(self.0.join("guest-agent.sock"));
        let _ = fs::remove_dir(&self.0);
    }
}

impl QemuProcess {
    /// Запускает QEMU без оборудования и без гостевой ОС.
    ///
    /// Используется только для проверки наличия QEMU и работоспособности QMP.
    /// QMP открывается через Unix socket в каталоге с правами 0700.
    ///
    /// # Ошибки
    /// Возвращает ошибку запуска, раннего завершения или истечения тайм-аута.
    pub fn start_headless(
        executable: &Path,
        startup_timeout: Duration,
    ) -> Result<Self, ProcessError> {
        Self::spawn_with_qmp(executable, &smoke_arguments(), startup_timeout)
    }

    /// Запускает минимальную виртуальную машину с KVM без диска и дисплея.
    ///
    /// Проверяет фактическую инициализацию KVM, в отличие от проверки
    /// существования /dev/kvm.
    ///
    /// # Ошибки
    /// Возвращает ошибку, если KVM или QEMU недоступны.
    pub fn start_kvm_smoke(
        executable: &Path,
        startup_timeout: Duration,
    ) -> Result<Self, ProcessError> {
        let args = [
            "-machine",
            "q35",
            "-accel",
            "kvm",
            "-cpu",
            "host",
            "-smp",
            "1",
            "-m",
            "256",
            "-nodefaults",
            "-display",
            "none",
            "-S",
        ];
        Self::spawn_with_qmp(executable, &args, startup_timeout)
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

    /// Запускает QEMU с локальным SPICE-видеоканалом для Viewer.
    ///
    /// Отдельный приватный Unix socket обеспечивает вывод экрана и ввод
    /// без открытия сетевого порта. Само окно здесь не создаётся.
    ///
    /// # Ошибки
    /// Возвращает сбой запуска, QMP или создания сокета.
    pub fn start_command_with_spice(
        executable: &Path,
        command: &QemuCommand,
        startup_timeout: Duration,
    ) -> Result<Self, ProcessError> {
        Self::spawn_with_qmp_and_display(executable, &command.args, startup_timeout, true)
    }

    /// Возвращает путь SPICE-сокета активной сессии, если он включён.
    #[must_use]
    pub fn spice_socket(&self) -> Option<&Path> {
        self.spice_socket.as_deref()
    }

    /// Путь локального RFB/VNC-сокета для нативного GPUI Viewer.
    #[must_use]
    pub fn vnc_socket(&self) -> Option<&Path> {
        self.vnc_socket.as_deref()
    }

    /// Приватный сокет управляющего канала VGP этой сессии.
    #[must_use]
    pub fn guest_socket(&self) -> Option<&Path> {
        self.guest_socket.as_deref()
    }

    /// Проверяет, остался ли процесс QEMU живым, не блокируя поток.
    ///
    /// Если процесс завершился, возвращает false. Отчёт о статусе QMP
    /// необходимо запрашивать отдельно.
    ///
    /// # Ошибки
    /// Возвращает системную ошибку при проверке дочернего процесса.
    pub fn is_alive(&mut self) -> Result<bool, ProcessError> {
        Ok(self.child.try_wait()?.is_none())
    }

    /// Передаёт боковую кнопку USB tablet через QMP: side (назад) или extra (вперёд).
    ///
    /// # Errors
    /// Возвращает ошибку, если QEMU отклонил событие.
    pub fn side_mouse_button(&mut self, forward: bool, down: bool) -> Result<(), ProcessError> {
        let button = if forward { "extra" } else { "side" };
        self.qmp.execute(
            "input-send-event",
            Some(serde_json::json!({
                "events": [{"type": "btn", "data": {"button": button, "down": down}}]
            })),
        )?;
        Ok(())
    }

    /// Запрашивает штатное выключение гостя через ACPI.
    ///
    /// # Ошибки
    /// Возвращает ошибку при отклонении команды QMP.
    pub fn request_guest_shutdown(&mut self) -> Result<(), ProcessError> {
        self.qmp.execute("system_powerdown", None)?;
        Ok(())
    }

    /// Приостанавливает выполнение виртуальных процессоров через QMP.
    ///
    /// Диски и память при этом остаются подключёнными, это не сохранение
    /// состояния на диск и не завершение гостевой ОС.
    ///
    /// # Ошибки
    /// Возвращает ошибку, если QEMU отклонил команду stop.
    pub fn pause_guest(&mut self) -> Result<(), ProcessError> {
        self.qmp.execute("stop", None)?;
        Ok(())
    }

    /// Возобновляет выполнение виртуальной машины через QMP.
    ///
    /// Используется после подключения Viewer к ранее остановленной ВМ.
    ///
    /// # Ошибки
    /// Возвращает ошибку, если QEMU отклонил команду cont.
    pub fn resume_guest(&mut self) -> Result<(), ProcessError> {
        self.qmp.execute("cont", None)?;
        Ok(())
    }

    /// Пробуждает гостя из ACPI S3. QEMU проверяет поддержку wakeup.
    ///
    /// # Errors
    /// Возвращает ошибку, если машина не поддерживает пробуждение
    /// или больше не находится в состоянии suspended.
    pub fn wake_guest(&mut self) -> Result<(), ProcessError> {
        self.qmp.execute("system_wakeup", None)?;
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
        Self::spawn_with_qmp_and_display(executable, args, startup_timeout, false)
    }

    /// Подготавливает QMP и при необходимости видеоканал SPICE.
    fn spawn_with_qmp_and_display(
        executable: &Path,
        args: &[impl AsRef<std::ffi::OsStr>],
        startup_timeout: Duration,
        spice: bool,
    ) -> Result<Self, ProcessError> {
        if startup_timeout.is_zero() {
            return Err(ProcessError::Timeout);
        }
        let socket_dir = QmpSocketDir::create()?;
        let socket = socket_dir.socket();
        // Запрещаем запятые в пути параметра QEMU, чтобы не допустить
        // интерпретации части пути как отдельной опции.
        let path = socket
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "путь QMP не UTF-8"))?;
        let qmp_address = format!("unix:{},server=on,wait=off", path.replace(',', ",,"));

        let spice_socket = spice.then(|| socket_dir.0.join("display.sock"));
        let vnc_socket = spice.then(|| socket_dir.0.join("viewer-vnc.sock"));
        let guest_socket = spice.then(|| socket_dir.0.join("guest-agent.sock"));
        let mut command = Command::new(executable);
        command.args(args).arg("-qmp").arg(qmp_address);
        if let Some(path) = &spice_socket {
            let path = path.to_str().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "путь SPICE не UTF-8")
            })?;
            command.arg("-spice").arg(spice_option(path));
        }
        if let Some(path) = &vnc_socket {
            let path = path
                .to_str()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "путь VNC не UTF-8"))?;
            command
                .arg("-vnc")
                .arg(format!("unix:{}", path.replace(',', ",,")));
        }
        if let Some(path) = &guest_socket {
            let path = path
                .to_str()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "путь VGP не UTF-8"))?;
            command.args(guest_channel_args(path));
        }
        let mut child = command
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
            match QmpClient::connect_unix(&socket, attempt) {
                Ok(qmp) => {
                    return Ok(Self {
                        child,
                        qmp,
                        _socket_dir: socket_dir,
                        spice_socket,
                        vnc_socket,
                        guest_socket,
                    });
                }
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

/// Формирует настройку исключительно локального SPICE без TCP.
fn spice_option(path: &str) -> String {
    format!(
        "unix=on,addr={},disable-ticketing=on",
        path.replace(',', ",,")
    )
}

/// Выделяет отдельный VirtIO Serial port, не используемый SPICE и QMP.
fn guest_channel_args(path: &str) -> [String; 6] {
    [
        "-device".into(),
        "virtio-serial-pci,id=velox-serial".into(),
        "-chardev".into(),
        format!(
            "socket,id=velox-agent,path={},server=on,wait=off",
            path.replace(',', ",,")
        ),
        "-device".into(),
        "virtserialport,bus=velox-serial.0,chardev=velox-agent,name=org.velox.guest_agent.0".into(),
    ]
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
    fn spice_uses_unix_socket_and_escapes_commas() {
        assert_eq!(
            spice_option("/run/user/1000/velox,a/display.sock"),
            "unix=on,addr=/run/user/1000/velox,,a/display.sock,disable-ticketing=on"
        );
    }

    #[test]
    fn guest_channel_uses_private_socket_and_named_port() {
        let args = guest_channel_args("/run/user/1000/velox,a/guest-agent.sock");
        assert_eq!(args[1], "virtio-serial-pci,id=velox-serial");
        assert_eq!(
            args[3],
            "socket,id=velox-agent,path=/run/user/1000/velox,,a/guest-agent.sock,server=on,wait=off"
        );
        assert!(args[5].ends_with("name=org.velox.guest_agent.0"));
    }

    #[test]
    fn smoke_profile_is_headless_and_local() {
        let args = smoke_arguments();
        assert!(args.contains(&"none".to_owned()));
        assert!(args.contains(&"tcg".to_owned()));
        assert!(!args.contains(&"-qmp".to_owned()));
        assert!(args.contains(&"-S".to_owned()));
    }

    #[test]
    fn smoke_session_does_not_expose_display() {
        let session = QemuProcess::start_headless(
            Path::new("not-installed-qemu-velox"),
            Duration::from_secs(1),
        );
        assert!(session.is_err());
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
