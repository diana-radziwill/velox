//! Дополнительные аппаратные параметры Windows 11.
//!
//! TPM предоставляется внешним swtpm, которому принадлежит жизненный цикл
//! и защищённое состояние. Здесь создаются только аргументы QEMU.

use crate::{QemuCommand, WindowsPlanError};
use std::path::{Path, PathBuf};

/// Параметры внешнего эмулятора TPM 2.0.
///
/// Сокет должен уже обслуживаться процессом swtpm. Velox пока не запускает
/// swtpm и не инициализирует его постоянное состояние.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TpmEmulator {
    /// Путь к Unix domain socket эмулятора.
    pub socket: PathBuf,
}

/// Настройки аппаратной защиты гостевой системы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsSecurity {
    /// Включение профиля UEFI Secure Boot с SMM.
    pub secure_boot: bool,
    /// Необязательный виртуальный TPM.
    pub tpm: Option<TpmEmulator>,
}

/// Дополняет ранее созданную команду QEMU параметрами защиты.
///
/// Не доказывает, что OVMF поддерживает Secure Boot или что внутри VARS
/// зарегистрированы доверенные ключи: эти свойства зависят от поставщика
/// прошивки и проверяются отдельно при запуске гостевой системы.
///
/// # Ошибки
/// Возвращает ошибку неподдерживаемого транспорта или некорректного пути.
pub fn apply_windows_security(
    command: &mut QemuCommand,
    security: &WindowsSecurity,
) -> Result<(), WindowsPlanError> {
    let machine_index = if security.secure_boot {
        // Q35 с SMM и защищённый pflash требуются сборкам OVMF Secure Boot.
        Some(
            command
                .args
                .windows(2)
                .position(|args| args[0] == "-machine" && args[1] == "q35")
                .ok_or(WindowsPlanError::MissingMachine)?,
        )
    } else {
        None
    };
    // Проводим проверку до изменения команды, чтобы не оставить частичный результат.
    let socket = match &security.tpm {
        Some(tpm) => Some(validate_socket(&tpm.socket)?),
        None => None,
    };

    if let Some(index) = machine_index {
        command.args[index + 1] = "q35,smm=on".into();
        command.args.extend([
            "-global".into(),
            "driver=cfi.pflash01,property=secure,value=on".into(),
        ]);
    }
    if let Some(socket) = socket {
        command.args.extend([
            "-chardev".into(),
            format!("socket,id=chrtpm,path={socket}").into(),
            "-tpmdev".into(),
            "emulator,id=tpm0,chardev=chrtpm".into(),
            "-device".into(),
            "tpm-tis,tpmdev=tpm0".into(),
        ]);
    }
    Ok(())
}

/// Проверяет пригодность пути к UNIX-сокету для параметра QEMU.
fn validate_socket(path: &Path) -> Result<String, WindowsPlanError> {
    let raw = path
        .to_str()
        .ok_or(WindowsPlanError::InvalidPath("tpm_socket"))?;
    if raw.is_empty() || raw.chars().any(|c| matches!(c, '\0' | '\n' | '\r' | '=')) {
        return Err(WindowsPlanError::InvalidPath("tpm_socket"));
    }
    // В синтаксисе параметров QEMU запятая внутри значения дублируется.
    Ok(raw.replace(',', ",,"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Accelerator, build_command};
    use velox_domain::{GuestOs, VmConfig, VmId};

    fn sample() -> QemuCommand {
        let config = VmConfig {
            id: VmId("test-secure".into()),
            name: "Test".into(),
            guest: GuestOs::Windows,
            vcpus: 4,
            memory_mib: 8192,
        };
        build_command(&config, Accelerator::Tcg).unwrap()
    }

    #[test]
    fn secure_boot_enables_smm_and_pflash() {
        let mut command = sample();
        apply_windows_security(
            &mut command,
            &WindowsSecurity {
                secure_boot: true,
                tpm: None,
            },
        )
        .unwrap();
        assert!(command.args.iter().any(|x| x == "q35,smm=on"));
        assert!(
            command
                .args
                .iter()
                .any(|x| x == "driver=cfi.pflash01,property=secure,value=on")
        );
    }

    #[test]
    fn emulator_uses_tpm_tis_and_unix_socket() {
        let mut command = sample();
        apply_windows_security(
            &mut command,
            &WindowsSecurity {
                secure_boot: false,
                tpm: Some(TpmEmulator {
                    socket: PathBuf::from("/tmp/test,swtpm.sock"),
                }),
            },
        )
        .unwrap();
        assert!(
            command
                .args
                .iter()
                .any(|x| x == "socket,id=chrtpm,path=/tmp/test,,swtpm.sock")
        );
        assert!(command.args.iter().any(|x| x == "tpm-tis,tpmdev=tpm0"));
    }

    #[test]
    fn invalid_tpm_socket_does_not_mutate_command() {
        let mut command = sample();
        let initial = command.clone();
        let result = apply_windows_security(
            &mut command,
            &WindowsSecurity {
                secure_boot: true,
                tpm: Some(TpmEmulator {
                    socket: PathBuf::new(),
                }),
            },
        );
        assert!(matches!(
            result,
            Err(WindowsPlanError::InvalidPath("tpm_socket"))
        ));
        assert_eq!(initial, command);
    }
}
