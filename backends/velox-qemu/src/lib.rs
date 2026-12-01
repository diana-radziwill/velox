//! Построение аргументов запуска QEMU без запуска процесса.
//!
//! Это ранний строитель команд: пока отсутствуют OVMF, TPM, диски, QMP и GPU.

use std::ffi::OsString;
use velox_config::{ValidationError, validate};
use velox_domain::VmConfig;

/// Ускоритель процессора, доступность которого проверит будущий host backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accelerator {
    /// Linux Kernel Virtual Machine.
    Kvm,
    /// Windows Hypervisor Platform (только для временной разработки).
    Whpx,
    /// Программная эмуляция QEMU.
    Tcg,
}

impl Accelerator {
    /// Возвращает строковый идентификатор QEMU.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kvm => "kvm",
            Self::Whpx => "whpx",
            Self::Tcg => "tcg",
        }
    }
}

/// Результат формирования команды: исполняемый файл и отдельные аргументы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QemuCommand {
    pub executable: OsString,
    pub args: Vec<OsString>,
}

/// Формирует базовую команду запуска без выполнения.
///
/// Не проверяет наличие исполняемого файла и поддержку ускорителя.
///
/// # Ошибки
/// Возвращает нарушения конфигурации до построения команды.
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
