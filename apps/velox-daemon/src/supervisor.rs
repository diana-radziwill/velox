//! Временный supervisor тестовых KVM-сессий, живущих внутри velox-daemon.
//!
//! Сессии не сохраняются после завершения демона. Это только первый этап
//! управления процессами, без дисков, UEFI и гостевых систем.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use velox_qemu::QemuProcess;

/// Отдельный владелец процессов QEMU на протяжении жизни демона.
#[derive(Default)]
pub struct Supervisor {
    sessions: BTreeMap<String, QemuProcess>,
}

impl Supervisor {
    /// Запускает для зарегистрированной ВМ диагностический KVM-процесс.
    ///
    /// Созданный QEMU не содержит гостевой ОС и занимает 256 МиБ RAM.
    ///
    /// # Ошибки
    /// Возвращает ошибку, если сессия уже существует либо QEMU недоступен.
    pub fn start_smoke(&mut self, id: &str) -> Result<(), String> {
        if let Some(session) = self.sessions.get_mut(id) {
            if session.is_alive().map_err(|error| error.to_string())? {
                return Err("сессия этой ВМ уже запущена".into());
            }
            self.sessions.remove(id);
        }
        let process =
            QemuProcess::start_kvm_smoke(Path::new("qemu-system-x86_64"), Duration::from_secs(8))
                .map_err(|error| error.to_string())?;
        self.sessions.insert(id.to_owned(), process);
        Ok(())
    }

    /// Возвращает действительное состояние дочернего процесса и QMP.
    ///
    /// # Ошибки
    /// Возвращает ошибку при сбое проверки процесса или QMP.
    pub fn status(&mut self, id: &str) -> Result<String, String> {
        let Some(session) = self.sessions.get_mut(id) else {
            return Ok("stopped".into());
        };
        if !session.is_alive().map_err(|error| error.to_string())? {
            self.sessions.remove(id);
            return Ok("stopped".into());
        }
        let state = session.query_status().map_err(|error| error.to_string())?;
        Ok(state["status"].as_str().unwrap_or("unknown").to_owned())
    }

    /// Останавливает исключительно принадлежащую демону тестовую сессию.
    ///
    /// # Ошибки
    /// Возвращает ошибку, если сессия отсутствует или QEMU не завершился.
    pub fn stop(&mut self, id: &str) -> Result<(), String> {
        let session = self
            .sessions
            .remove(id)
            .ok_or("сессия ВМ не запущена")?;
        session
            .shutdown(Duration::from_secs(3))
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_session_reports_stopped() {
        let mut supervisor = Supervisor::default();
        assert_eq!(supervisor.status("missing").unwrap(), "stopped");
    }

    #[test]
    fn unknown_session_cannot_be_stopped() {
        let mut supervisor = Supervisor::default();
        assert!(supervisor.stop("missing").is_err());
    }
}
