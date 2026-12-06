//! Управление диагностическими и Windows-сессиями из velox-daemon.
//!
//! Дочерние процессы живут, пока работает демон. После рестарта демона
//! восстановление сессий пока не реализовано.

use crate::guest_connection::GuestConnection;
use crate::swtpm::SwtpmProcess;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;
use velox_domain::VmConfig;
use velox_qemu::{
    Accelerator, QemuProcess, TpmEmulator, WindowsIdentity, WindowsMedia, WindowsSecurity,
    WindowsVideo, apply_windows_identity, apply_windows_security, build_windows_command_with_video,
};

/// Тип запущенной сессии, чтобы тестовые команды не выключали Windows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionKind {
    Smoke,
    Windows,
}

/// Действие над подтверждённым состоянием QMP.
#[derive(Debug, PartialEq, Eq)]
enum PauseAction {
    None,
    Stop,
    Continue,
    Wake,
}

/// Различает остановку vCPU и гостевой ACPI S3; неизвестные состояния
/// не меняются даже при запросе через CLI.
fn pause_action(state: &str, pause: bool) -> Result<PauseAction, &'static str> {
    match (state, pause) {
        ("running", true) => Ok(PauseAction::Stop),
        ("running", false) | ("paused" | "prelaunch", true) => Ok(PauseAction::None),
        ("paused" | "prelaunch", false) => Ok(PauseAction::Continue),
        ("suspended", false) => Ok(PauseAction::Wake),
        _ => Err("команда недоступна для текущего состояния QMP"),
    }
}

/// Активный дочерний процесс и его назначение.
struct Session {
    kind: SessionKind,
    process: QemuProcess,
    /// Процесс swtpm освобождается только после завершения QEMU.
    _tpm: Option<SwtpmProcess>,
    guest: Option<GuestConnection>,
}

/// Параметры аппаратного профиля, сохраняемые отдельно для каждой ВМ.
#[derive(Default)]
pub struct WindowsLaunchOptions<'a> {
    pub tpm2_enabled: bool,
    pub secure_boot_enabled: bool,
    pub identity: Option<&'a WindowsIdentity>,
    pub video: WindowsVideo,
}

/// Владелец процессов QEMU на протяжении жизни пользовательского демона.
#[derive(Default)]
pub struct Supervisor {
    sessions: BTreeMap<String, Session>,
}

impl Supervisor {
    /// Проверяет отсутствие живой сессии с указанным ID.
    fn ensure_stopped(&mut self, id: &str) -> Result<(), String> {
        if let Some(session) = self.sessions.get_mut(id) {
            if session
                .process
                .is_alive()
                .map_err(|error| error.to_string())?
            {
                return Err("сессия этой ВМ уже запущена".into());
            }
            self.sessions.remove(id);
        }
        Ok(())
    }

    /// Запускает диагностическую KVM-сессию без гостевой ОС.
    ///
    /// # Ошибки
    /// Возвращает ошибку, если ВМ уже работает или QEMU недоступен.
    pub fn start_smoke(&mut self, id: &str) -> Result<(), String> {
        self.ensure_stopped(id)?;
        let process =
            QemuProcess::start_kvm_smoke(Path::new("qemu-system-x86_64"), Duration::from_secs(8))
                .map_err(|error| error.to_string())?;
        self.sessions.insert(
            id.to_owned(),
            Session {
                kind: SessionKind::Smoke,
                process,
                _tpm: None,
                guest: None,
            },
        );
        Ok(())
    }

    /// Запускает гостевую Windows через KVM с сохранёнными дисками и UEFI.
    ///
    /// Используется локальный SPICE-видеоканал; загрузка начинается на паузе.
    /// Выделенная ранее копия OVMF_VARS будет изменяться гостевой системой.
    ///
    /// # Ошибки
    /// Возвращает ошибку при отсутствии файлов, занятой ВМ или сбое QEMU.
    pub fn start_windows(
        &mut self,
        config: &VmConfig,
        media: &WindowsMedia,
        options: WindowsLaunchOptions<'_>,
        state_dir: &Path,
    ) -> Result<(), String> {
        if config.memory_mib < 4096 {
            return Err("Windows 11 требует не менее 4096 МиБ RAM".into());
        }
        let id = &config.id.0;
        self.ensure_stopped(id)?;
        let mut command =
            build_windows_command_with_video(config, media, Accelerator::Kvm, options.video)
                .map_err(|error| error.to_string())?;
        if let Some(identity) = options.identity {
            apply_windows_identity(&mut command, identity)?;
        }
        let tpm = if options.tpm2_enabled {
            Some(SwtpmProcess::start(id, state_dir)?)
        } else {
            None
        };
        if options.secure_boot_enabled || tpm.is_some() {
            apply_windows_security(
                &mut command,
                &WindowsSecurity {
                    secure_boot: options.secure_boot_enabled,
                    tpm: tpm.as_ref().map(|process| TpmEmulator {
                        socket: process.socket().to_path_buf(),
                    }),
                },
            )
            .map_err(|error| error.to_string())?;
        }
        // У демона нет зависимости от Wayland/DISPLAY; экран доступен через
        // приватный SPICE-сокет, без локального окна QEMU.
        command.args.extend([
            OsString::from("-display"),
            OsString::from("none"),
            OsString::from("-S"),
        ]);
        let process = QemuProcess::start_command_with_spice(
            Path::new("qemu-system-x86_64"),
            &command,
            Duration::from_secs(15),
        )
        .map_err(|error| error.to_string())?;
        let guest = process
            .guest_socket()
            .map(|path| GuestConnection::start(path.to_path_buf()));
        self.sessions.insert(
            id.clone(),
            Session {
                kind: SessionKind::Windows,
                process,
                _tpm: tpm,
                guest,
            },
        );
        Ok(())
    }

    /// Не допускает одновременный обмен с несколькими ВМ.
    pub fn clipboard(
        &self,
        id: &str,
        owner: &str,
        enabled: bool,
        text: Option<String>,
    ) -> Result<Option<String>, String> {
        let guest = self
            .sessions
            .get(id)
            .and_then(|session| session.guest.as_ref())
            .ok_or("Guest Agent offline")?;
        if enabled {
            for (other_id, session) in &self.sessions {
                if other_id != id
                    && let Some(other) = &session.guest
                {
                    other.revoke_clipboard(None);
                }
            }
            guest.renew_clipboard(owner, text)
        } else {
            guest.revoke_clipboard(Some(owner));
            Ok(None)
        }
    }

    /// Ставит один запрос дисплея в фоновый VGP worker.
    pub fn request_display(
        &self,
        id: &str,
        width: u16,
        height: u16,
        nearest: bool,
    ) -> Result<u32, String> {
        self.sessions
            .get(id)
            .and_then(|s| s.guest.as_ref())
            .ok_or("Guest Agent offline")?
            .request_display(width, height, nearest)
    }

    /// Читает результат без ожидания Windows.
    pub fn display_status(&self, id: &str, serial: u32) -> Result<serde_json::Value, String> {
        Ok(self
            .sessions
            .get(id)
            .and_then(|s| s.guest.as_ref())
            .ok_or("Guest Agent offline")?
            .display_status(serial))
    }

    /// Ставит одно задание раскладки в VGP worker.
    pub fn request_layout(&self, id: &str, target: u64) -> Result<(), String> {
        self.sessions
            .get(id)
            .and_then(|s| s.guest.as_ref())
            .ok_or("Guest Agent offline")?
            .request_layout(target)
    }

    /// Возвращает состояние VGP без обращения к QMP или ожидания гостя.
    pub fn guest_status(&self, id: &str) -> serde_json::Value {
        match self
            .sessions
            .get(id)
            .and_then(|session| session.guest.as_ref())
        {
            Some(guest) => guest.snapshot(),
            None => serde_json::json!({"status": "offline"}),
        }
    }

    /// Возвращает актуальное состояние QEMU, а не только запись в реестре.
    ///
    /// # Ошибки
    /// Возвращает ошибку при сбое проверки процесса или QMP.
    pub fn status(&mut self, id: &str) -> Result<String, String> {
        let Some(session) = self.sessions.get_mut(id) else {
            return Ok("stopped".into());
        };
        if !session
            .process
            .is_alive()
            .map_err(|error| error.to_string())?
        {
            self.sessions.remove(id);
            return Ok("stopped".into());
        }
        let state = session
            .process
            .query_status()
            .map_err(|error| error.to_string())?;
        Ok(state["status"].as_str().unwrap_or("unknown").to_owned())
    }

    /// Изменяет состояние гостевых vCPU без завершения QEMU.
    ///
    /// ВМ остается подключённой к диску и SPICE. Операции разрешены
    /// только для Windows-сессий, чтобы не менять smoke-тесты.
    ///
    /// # Ошибки
    /// Возвращает ошибку для отсутствующей сессии, отказа QMP или
    /// повторной операции над уже остановленным/работающим гостем.
    pub fn set_windows_paused(&mut self, id: &str, pause: bool) -> Result<String, String> {
        let session = self.sessions.get_mut(id).ok_or("Windows не запущена")?;
        if session.kind != SessionKind::Windows {
            return Err("команда доступна только для Windows-сессии".into());
        }
        if !session
            .process
            .is_alive()
            .map_err(|error| error.to_string())?
        {
            self.sessions.remove(id);
            return Err("процесс QEMU уже завершился".into());
        }
        let status = session
            .process
            .query_status()
            .map_err(|error| error.to_string())?;
        let state = status["status"]
            .as_str()
            .ok_or("QMP не вернул поле status")?;
        match pause_action(state, pause)? {
            PauseAction::None => return Ok(state.to_owned()),
            PauseAction::Stop => session.process.pause_guest(),
            PauseAction::Continue => session.process.resume_guest(),
            PauseAction::Wake => session.process.wake_guest(),
        }
        .map_err(|error| error.to_string())?;
        let status = session
            .process
            .query_status()
            .map_err(|error| error.to_string())?;
        Ok(status["status"].as_str().unwrap_or("unknown").to_owned())
    }

    /// Возвращает путь к приватному SPICE-сокету работающей Windows.
    ///
    /// Клиент подключается напрямую к дисплейному сокету без промежуточного
    /// рендеринга в демоне. Сокет действителен только пока работает QEMU.
    ///
    /// # Ошибки
    /// Возвращает ошибку, если Windows не запущена или видеоканал отсутствует.
    pub fn viewer_socket(&mut self, id: &str) -> Result<String, String> {
        let session = self.sessions.get_mut(id).ok_or("ВМ не запущена")?;
        if session.kind != SessionKind::Windows {
            return Err("Viewer доступен только для Windows-сессии".into());
        }
        if !session
            .process
            .is_alive()
            .map_err(|error| error.to_string())?
        {
            self.sessions.remove(id);
            return Err("QEMU уже завершился".into());
        }
        let socket = session
            .process
            .spice_socket()
            .ok_or("SPICE не подключён к этой сессии")?;
        Ok(socket.to_string_lossy().into_owned())
    }

    /// Возвращает путь к приватному VNC-сокету для собственного GPUI Viewer.
    ///
    /// # Ошибки
    /// Возвращает ошибку, если ВМ не запущена или видеоканал отсутствует.
    pub fn native_viewer_socket(&mut self, id: &str) -> Result<String, String> {
        let session = self.sessions.get_mut(id).ok_or("ВМ не запущена")?;
        if session.kind != SessionKind::Windows {
            return Err("Viewer доступен только для Windows-сессии".into());
        }
        if !session
            .process
            .is_alive()
            .map_err(|error| error.to_string())?
        {
            self.sessions.remove(id);
            return Err("QEMU уже завершился".into());
        }
        let socket = session
            .process
            .vnc_socket()
            .ok_or("VNC не подключён к этой сессии")?;
        Ok(socket.to_string_lossy().into_owned())
    }

    /// Передаёт только боковую кнопку существующей Windows-сессии.
    pub fn side_mouse_button(&mut self, id: &str, forward: bool, down: bool) -> Result<(), String> {
        let session = self.sessions.get_mut(id).ok_or("ВМ не запущена")?;
        if session.kind != SessionKind::Windows {
            return Err("команда доступна только для Windows-сессии".into());
        }
        session
            .process
            .side_mouse_button(forward, down)
            .map_err(|error| error.to_string())
    }

    /// Останавливает исключительно тестовую сессию без гостевой ОС.
    ///
    /// # Ошибки
    /// Возвращает ошибку при отсутствии тестовой сессии или сбое остановки.
    pub fn stop_smoke(&mut self, id: &str) -> Result<(), String> {
        if self
            .sessions
            .get(id)
            .is_some_and(|session| session.kind != SessionKind::Smoke)
        {
            return Err("Windows нельзя выключать командой smoke-stop".into());
        }
        let session = self.sessions.remove(id).ok_or("сессия ВМ не запущена")?;
        session
            .process
            .shutdown(Duration::from_secs(3))
            .map_err(|error| error.to_string())
    }

    /// Отправляет Windows запрос ACPI-выключения, не убивая QEMU по тайм-ауту.
    ///
    /// # Ошибки
    /// Возвращает ошибку, если Windows не запущена либо QMP недоступен.
    pub fn request_windows_shutdown(&mut self, id: &str) -> Result<(), String> {
        let session = self.sessions.get_mut(id).ok_or("Windows не запущена")?;
        if session.kind != SessionKind::Windows {
            return Err("для тестовой сессии используй vm-smoke-stop".into());
        }
        if !session
            .process
            .is_alive()
            .map_err(|error| error.to_string())?
        {
            self.sessions.remove(id);
            return Ok(());
        }
        session
            .process
            .request_guest_shutdown()
            .map_err(|error| error.to_string())
    }

    /// Аварийно завершает Windows по явному запросу пользователя.
    ///
    /// Это может повредить открытые данные внутри гостя.
    ///
    /// # Ошибки
    /// Возвращает ошибку, если Windows не запущена либо процесс не остановился.
    pub fn force_stop_windows(&mut self, id: &str) -> Result<(), String> {
        if self
            .sessions
            .get(id)
            .is_some_and(|session| session.kind != SessionKind::Windows)
        {
            return Err("тестовую сессию останавливай через vm-smoke-stop".into());
        }
        let session = self.sessions.remove(id).ok_or("Windows не запущена")?;
        session
            .process
            .shutdown(Duration::from_secs(3))
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_and_guest_sleep_use_distinct_qmp_operations() {
        assert_eq!(pause_action("running", true), Ok(PauseAction::Stop));
        assert_eq!(pause_action("running", false), Ok(PauseAction::None));
        assert_eq!(pause_action("paused", true), Ok(PauseAction::None));
        assert_eq!(pause_action("paused", false), Ok(PauseAction::Continue));
        assert_eq!(pause_action("prelaunch", false), Ok(PauseAction::Continue));
        assert_eq!(pause_action("suspended", false), Ok(PauseAction::Wake));
        assert!(pause_action("suspended", true).is_err());
        for state in ["unknown", "io-error", "internal-error", "shutdown"] {
            assert!(pause_action(state, true).is_err());
            assert!(pause_action(state, false).is_err());
        }
    }

    #[test]
    fn unknown_session_reports_stopped() {
        let mut supervisor = Supervisor::default();
        assert_eq!(supervisor.status("missing").unwrap(), "stopped");
    }

    #[test]
    fn unknown_session_cannot_be_stopped() {
        let mut supervisor = Supervisor::default();
        assert!(supervisor.stop_smoke("missing").is_err());
    }

    #[test]
    fn start_windows_rejects_insufficient_memory() {
        use velox_domain::{GuestOs, VmId};
        let config = VmConfig {
            id: VmId("windows".into()),
            name: "Windows".into(),
            guest: GuestOs::Windows,
            vcpus: 4,
            memory_mib: 2048,
        };
        let media = WindowsMedia {
            disk: "".into(),
            installer_iso: "".into(),
            ovmf_code: "".into(),
            ovmf_vars: "".into(),
        };
        let mut supervisor = Supervisor::default();
        assert!(
            supervisor
                .start_windows(
                    &config,
                    &media,
                    WindowsLaunchOptions::default(),
                    Path::new("/nonexistent")
                )
                .is_err()
        );
    }
}
