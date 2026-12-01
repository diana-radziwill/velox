//! Бэкенд QEMU: построение аргументов и взаимодействие по QMP.
//!
//! Временный headless smoke-тест QEMU реализован; запуск Windows ещё не поддерживается.

mod disk;
mod process;
mod qmp;
mod security;
mod windows;

pub use disk::{DiskError, create_qcow2};
pub use process::{ProcessError, QemuProcess};
pub use qmp::{QmpClient, QmpError};
pub use security::{TpmEmulator, WindowsSecurity, apply_windows_security};
pub use windows::{WindowsMedia, WindowsPlanError, build_windows_command, initialize_uefi_vars};

use std::ffi::OsString;
use velox_config::{ValidationError, validate};
use velox_domain::VmConfig;

/// Ускоритель; доступность должен проверить будущий модуль хоста.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accelerator {
    /// Linux KVM.
    Kvm,
    /// Windows Hypervisor Platform.
    Whpx,
    /// Программная эмуляция.
    Tcg,
}

impl Accelerator {
    /// Возвращает имя ускорителя в QEMU.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kvm => "kvm",
            Self::Whpx => "whpx",
            Self::Tcg => "tcg",
        }
    }
}

/// Команда, не интерпретируемая командной оболочкой.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QemuCommand {
    pub executable: OsString,
    pub args: Vec<OsString>,
}

/// Строит базовые аргументы QEMU, но не запускает процесс.
///
/// # Ошибки
/// Возвращает нарушения конфигурации.
pub fn build_command(
    config: &VmConfig,
    accelerator: Accelerator,
) -> Result<QemuCommand, Vec<ValidationError>> {
    validate(config)?;
    let args = vec![
        OsString::from("-machine"),
        OsString::from("q35"),
        OsString::from("-accel"),
        OsString::from(accelerator.as_str()),
        OsString::from("-smp"),
        OsString::from(config.vcpus.to_string()),
        OsString::from("-m"),
        OsString::from(config.memory_mib.to_string()),
        OsString::from("-name"),
        OsString::from(config.name.as_str()),
        OsString::from("-nodefaults"),
        OsString::from("-display"),
        OsString::from("none"),
    ];
    Ok(QemuCommand {
        executable: OsString::from("qemu-system-x86_64"),
        args,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use velox_domain::{GuestOs, VmId};

    fn config() -> VmConfig {
        VmConfig {
            id: VmId("vm1".into()),
            name: "Test Windows".into(),
            guest: GuestOs::Windows,
            vcpus: 4,
            memory_mib: 8192,
        }
    }

    #[test]
    fn builds_individual_arguments_not_shell_command() {
        let command = build_command(&config(), Accelerator::Kvm).unwrap();
        assert_eq!(command.executable, OsString::from("qemu-system-x86_64"));
        assert_eq!(command.args[3], OsString::from("kvm"));
        assert_eq!(command.args[5], OsString::from("4"));
        assert_eq!(command.args[7], OsString::from("8192"));
        assert_eq!(command.args[9], OsString::from("Test Windows"));
    }

    #[test]
    fn selects_windows_development_accelerator() {
        let command = build_command(&config(), Accelerator::Whpx).unwrap();
        assert_eq!(command.args[3], OsString::from("whpx"));
    }

    #[test]
    fn rejects_bad_config() {
        let mut vm = config();
        vm.vcpus = 0;
        assert_eq!(
            build_command(&vm, Accelerator::Tcg),
            Err(vec![ValidationError::ZeroVcpus])
        );
    }
}
