//! Диагностика Linux-хоста перед запуском виртуальных машин.
//!
//! Проверки не изменяют настройки системы и не запрашивают root-доступ.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Результат одной проверки возможностей хоста.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCheck {
    /// Возможность обнаружена.
    Available(String),
    /// Возможность отсутствует или пока недоступна.
    Unavailable(String),
}

impl HostCheck {
    /// Возвращает `true`, если проверка завершилась успешно.
    #[must_use]
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available(_))
    }
}

/// Возможности Linux-хоста, необходимые на раннем этапе Velox.
#[derive(Debug, Clone)]
pub struct HostReport {
    /// Доступ к устройству аппаратной виртуализации.
    pub kvm: HostCheck,
    /// Доступность системного эмулятора QEMU.
    pub qemu: HostCheck,
    /// Доступность утилиты создания дисков.
    pub qemu_img: HostCheck,
    /// Наличие пары прошивок OVMF для x86_64.
    pub firmware: HostCheck,
}

/// Собирает базовую диагностику Linux без изменения настроек.
///
/// Наличие доступа к /dev/kvm не гарантирует, что конкретная ВМ сможет
/// запуститься: окончательную проверку проводит QEMU при открытии KVM.
#[must_use]
pub fn probe_host() -> HostReport {
    HostReport {
        kvm: probe_kvm(),
        qemu: probe_binary("qemu-system-x86_64"),
        qemu_img: probe_binary("qemu-img"),
        firmware: probe_firmware(),
    }
}

/// Проверяет, может ли текущий пользователь открыть KVM для чтения и записи.
fn probe_kvm() -> HostCheck {
    match OpenOptions::new().read(true).write(true).open("/dev/kvm") {
        Ok(_) => HostCheck::Available("/dev/kvm доступен текущему пользователю".into()),
        Err(error) => HostCheck::Unavailable(format!(
            "/dev/kvm недоступен: {error}. Проверь поддержку CPU, модули KVM и права"
        )),
    }
}

/// Проверяет запуск установленной утилиты без использования оболочки.
fn probe_binary(name: &str) -> HostCheck {
    match Command::new(name)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
    {
        Ok(output) if output.status.success() => HostCheck::Available(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .next()
                .unwrap_or(name)
                .to_owned(),
        ),
        Ok(output) => HostCheck::Unavailable(format!(
            "{name} найден, но завершился с кодом {:?}",
            output.status.code()
        )),
        Err(error) => HostCheck::Unavailable(format!("{name}: {error}")),
    }
}

/// Ищет совместимую пару CODE/VARS в стандартных пакетах Arch Linux.
fn probe_firmware() -> HostCheck {
    const CANDIDATES: &[(&str, &str)] = &[
        (
            "/usr/share/edk2/x64/OVMF_CODE.4m.fd",
            "/usr/share/edk2/x64/OVMF_VARS.4m.fd",
        ),
        (
            "/usr/share/edk2/x64/OVMF_CODE.fd",
            "/usr/share/edk2/x64/OVMF_VARS.fd",
        ),
        (
            "/usr/share/OVMF/OVMF_CODE_4M.fd",
            "/usr/share/OVMF/OVMF_VARS_4M.fd",
        ),
    ];
    find_firmware_pair(CANDIDATES).map_or_else(
        || {
            HostCheck::Unavailable(
                "пара OVMF не найдена в стандартных путях; проверь пакет edk2-ovmf".into(),
            )
        },
        |(code, vars)| {
            HostCheck::Available(format!(
                "CODE: {}; VARS: {}",
                code.display(),
                vars.display()
            ))
        },
    )
}

/// Возвращает первую пару существующих файлов прошивки.
fn find_firmware_pair(candidates: &[(&str, &str)]) -> Option<(PathBuf, PathBuf)> {
    candidates.iter().find_map(|(code, vars)| {
        if Path::new(code).is_file() && Path::new(vars).is_file() {
            Some((PathBuf::from(*code), PathBuf::from(*vars)))
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_check_is_not_available() {
        assert!(!HostCheck::Unavailable("отсутствует".into()).is_available());
        assert!(HostCheck::Available("готово".into()).is_available());
    }

    #[test]
    fn empty_firmware_list_is_not_detected() {
        assert!(find_firmware_pair(&[]).is_none());
    }

    #[test]
    fn firmware_pair_requires_both_files() {
        let missing = [
            ("/velox/not-present-code.fd", "/dev/null"),
            ("/dev/null", "/velox/not-present-vars.fd"),
        ];
        assert!(find_firmware_pair(&missing).is_none());
    }
}
