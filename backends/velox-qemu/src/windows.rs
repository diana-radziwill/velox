//! Подготовка загрузочного профиля Windows с SATA-диском и UEFI.
//!
//! Первый профиль предназначен для проверки запуска установочного ISO.
//! TPM 2.0 и Secure Boot пока не подключены: профиль не соответствует
//! полным требованиям официальной установки Windows 11.

use crate::{Accelerator, QemuCommand};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use velox_config::validate;
use velox_domain::VmConfig;

/// Пути к заранее подготовленным носителям виртуальной машины.
#[derive(Debug, Clone)]
pub struct WindowsMedia {
    /// Созданный QCOW2-диск для Windows.
    pub disk: PathBuf,
    /// Сменный ISO CD/DVD; пустой путь означает пустой привод.
    pub installer_iso: PathBuf,
    /// Неизменяемый образ кода OVMF.
    pub ovmf_code: PathBuf,
    /// Собственная записываемая копия OVMF_VARS для этой ВМ.
    pub ovmf_vars: PathBuf,
}

/// Ошибка подготовки профиля оборудования Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsPlanError {
    /// Конфигурация виртуальной машины не прошла проверку.
    InvalidVm,
    /// Ожидался файл, но он отсутствует или недоступен.
    MissingFile(&'static str),
    /// Путь не может быть корректно передан QEMU.
    InvalidPath(&'static str),
    /// В QEMU-команде нет ожидаемой машины Q35.
    MissingMachine,
}

impl fmt::Display for WindowsPlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidVm => write!(f, "неверная конфигурация виртуальной машины"),
            Self::MissingFile(name) => write!(f, "отсутствует файл: {name}"),
            Self::InvalidPath(name) => write!(f, "некорректный путь к файлу: {name}"),
            Self::MissingMachine => write!(f, "команда не содержит ожидаемый Q35"),
        }
    }
}

impl std::error::Error for WindowsPlanError {}

/// Модель одного основного виртуального дисплея; VGA остаётся безопасным default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WindowsVideo {
    /// QEMU Standard VGA.
    #[default]
    Std,
    /// Экспериментальный VirtIO VGA (2D, без virgl).
    Virtio,
}

impl WindowsVideo {
    /// Разбирает строго ограниченное значение конфигурации.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "std" => Some(Self::Std),
            "virtio" => Some(Self::Virtio),
            _ => None,
        }
    }

    /// Возвращает допустимый аргумент QEMU -vga.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Std => "std",
            Self::Virtio => "virtio",
        }
    }
}

/// Создаёт аргументы QEMU для первого загрузочного профиля Windows.
///
/// Для совместимости без дополнительных драйверов диск подключается через
/// AHCI/SATA, а сеть — через e1000. Дисплей использует стандартный VGA.
/// Клавиатура и абсолютный указатель — виртуальные USB HID на xHCI.
/// Команда сама по себе не создаёт файлы и не запускает процесс.
///
/// # Ошибки
/// Возвращает ошибку при недопустимых параметрах или отсутствии носителей.
pub fn build_windows_command(
    config: &VmConfig,
    media: &WindowsMedia,
    accelerator: Accelerator,
) -> Result<QemuCommand, WindowsPlanError> {
    build_windows_command_with_video(config, media, accelerator, WindowsVideo::Std)
}

/// Создаёт тот же профиль Windows с явно выбранной моделью дисплея.
///
/// Не изменяет диск, UEFI, TPM, USB или сетевые параметры.
pub fn build_windows_command_with_video(
    config: &VmConfig,
    media: &WindowsMedia,
    accelerator: Accelerator,
    video: WindowsVideo,
) -> Result<QemuCommand, WindowsPlanError> {
    validate(config).map_err(|_| WindowsPlanError::InvalidVm)?;
    let disk = checked_file(&media.disk, "disk")?;
    let optical = optical_drive(&media.installer_iso)?;
    let code = checked_file(&media.ovmf_code, "ovmf_code")?;
    let vars = checked_file(&media.ovmf_vars, "ovmf_vars")?;

    let args = vec![
        "-machine".into(),
        "q35".into(),
        "-accel".into(),
        accelerator.as_str().into(),
        "-cpu".into(),
        cpu_model(accelerator).into(),
        "-smp".into(),
        config.vcpus.to_string().into(),
        "-m".into(),
        config.memory_mib.to_string().into(),
        "-name".into(),
        OsString::from(config.name.as_str()),
        "-drive".into(),
        format!("if=pflash,unit=0,format=raw,readonly=on,file={code}").into(),
        "-drive".into(),
        format!("if=pflash,unit=1,format=raw,file={vars}").into(),
        "-device".into(),
        "ich9-ahci,id=sata".into(),
        "-drive".into(),
        format!("if=none,id=system,format=qcow2,file={disk}").into(),
        "-device".into(),
        "ide-hd,drive=system,bus=sata.0".into(),
        "-drive".into(),
        optical.into(),
        "-device".into(),
        "ide-cd,drive=installer,bus=sata.1".into(),
        "-boot".into(),
        "order=cd,menu=on".into(),
        "-vga".into(),
        video.as_str().into(),
        "-device".into(),
        "qemu-xhci".into(),
        "-device".into(),
        "usb-tablet".into(),
        "-device".into(),
        "usb-kbd,id=velox-keyboard".into(),
        "-netdev".into(),
        "user,id=net0".into(),
        "-device".into(),
        "e1000,netdev=net0".into(),
    ];
    Ok(QemuCommand {
        executable: "qemu-system-x86_64".into(),
        args,
    })
}

/// Формирует независимый привод CD/DVD, включая пустой лоток.
///
/// Приоритет загрузки задаётся отдельно; ISO не обязан быть загрузочным.
fn optical_drive(path: &Path) -> Result<String, WindowsPlanError> {
    let base = "if=none,id=installer,media=cdrom,readonly=on";
    if path.as_os_str().is_empty() {
        Ok(base.into())
    } else {
        Ok(format!(
            "{base},file={}",
            checked_file(path, "installer_iso")?
        ))
    }
}

/// Выбирает модель CPU с инструкциями для современных версий Windows.
fn cpu_model(accelerator: Accelerator) -> &'static str {
    match accelerator {
        Accelerator::Tcg => "max",
        Accelerator::Kvm => "host",
    }
}

/// Проверяет наличие файла и экранирует запятые в значении опции QEMU.
fn checked_file(path: &Path, label: &'static str) -> Result<String, WindowsPlanError> {
    if !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err(WindowsPlanError::MissingFile(label));
    }
    let value = path.to_str().ok_or(WindowsPlanError::InvalidPath(label))?;
    if value.contains('\0') || value.contains('\n') || value.contains('\r') {
        return Err(WindowsPlanError::InvalidPath(label));
    }
    Ok(value.replace(',', ",,"))
}

/// Создаёт отдельную копию UEFI NVRAM без перезаписи имеющихся данных.
///
/// # Ошибки
/// Возвращает ошибку файловой системы; уже существующий файл не изменяется.
pub fn initialize_uefi_vars(template: &Path, destination: &Path) -> std::io::Result<()> {
    let mut source = fs::File::open(template)?;
    let mut target = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    if let Err(error) = std::io::copy(&mut source, &mut target) {
        drop(target);
        let _ = fs::remove_file(destination);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use velox_domain::{GuestOs, VmId};

    fn sample() -> VmConfig {
        VmConfig {
            id: VmId("win-test".into()),
            name: "Windows Test".into(),
            guest: GuestOs::Windows,
            vcpus: 4,
            memory_mib: 8192,
        }
    }

    #[test]
    fn tcg_uses_cpu_max_for_newer_windows() {
        assert_eq!(cpu_model(Accelerator::Tcg), "max");
        assert_eq!(cpu_model(Accelerator::Kvm), "host");
    }

    #[test]
    fn windows_profile_uses_usb_hid_keyboard_and_tablet() {
        // План проверяет только наличие файлов, не читает их содержимое.
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let media = WindowsMedia {
            disk: fixture.clone(),
            installer_iso: PathBuf::new(),
            ovmf_code: fixture.clone(),
            ovmf_vars: fixture,
        };
        for accelerator in [Accelerator::Kvm, Accelerator::Tcg] {
            let command = build_windows_command(&sample(), &media, accelerator).unwrap();
            let devices: Vec<_> = command
                .args
                .windows(2)
                .filter(|pair| pair[0] == "-device")
                .map(|pair| pair[1].as_os_str())
                .collect();
            let controller = devices.iter().position(|device| *device == "qemu-xhci");
            let keyboard = devices
                .iter()
                .position(|device| *device == "usb-kbd,id=velox-keyboard");
            assert!(controller.is_some());
            assert!(keyboard.is_some());
            assert!(controller < keyboard);
            assert!(devices.contains(&std::ffi::OsStr::new("usb-tablet")));
            assert_eq!(
                devices
                    .iter()
                    .filter(|device| **device == "usb-kbd,id=velox-keyboard")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn virtio_video_is_opt_in_and_only_changes_vga_argument() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let media = WindowsMedia {
            disk: fixture.clone(),
            installer_iso: PathBuf::new(),
            ovmf_code: fixture.clone(),
            ovmf_vars: fixture,
        };
        let default = build_windows_command(&sample(), &media, Accelerator::Kvm).unwrap();
        let virtio = build_windows_command_with_video(
            &sample(),
            &media,
            Accelerator::Kvm,
            WindowsVideo::Virtio,
        )
        .unwrap();
        let mut expected = default.args;
        let index = expected.iter().position(|arg| arg == "-vga").unwrap() + 1;
        assert_eq!(expected[index], "std");
        expected[index] = "virtio".into();
        assert_eq!(virtio.args, expected);
        assert_eq!(WindowsVideo::parse("virtio"), Some(WindowsVideo::Virtio));
        assert_eq!(WindowsVideo::parse("other"), None);
    }

    #[test]
    fn rejects_missing_media() {
        let media = WindowsMedia {
            disk: "missing-system-disk-velox.qcow2".into(),
            installer_iso: "missing-windows-velox.iso".into(),
            ovmf_code: "missing-ovmf-code.fd".into(),
            ovmf_vars: "missing-ovmf-vars.fd".into(),
        };
        assert_eq!(
            build_windows_command(&sample(), &media, Accelerator::Tcg),
            Err(WindowsPlanError::MissingFile("disk"))
        );
    }

    #[test]
    fn empty_optical_drive_does_not_require_iso() {
        assert_eq!(
            optical_drive(Path::new("")).unwrap(),
            "if=none,id=installer,media=cdrom,readonly=on"
        );
        assert_eq!(
            optical_drive(Path::new("velox-missing-tools.iso")),
            Err(WindowsPlanError::MissingFile("installer_iso"))
        );
    }

    #[test]
    fn escapes_commas_in_paths() {
        let file = Path::new("windows,install.iso");
        assert_eq!(
            "windows,,install.iso",
            file.to_str().unwrap().replace(',', ",,")
        );
    }

    #[test]
    fn rejects_invalid_vm_before_accessing_files() {
        let mut config = sample();
        config.vcpus = 0;
        let media = WindowsMedia {
            disk: PathBuf::new(),
            installer_iso: PathBuf::new(),
            ovmf_code: PathBuf::new(),
            ovmf_vars: PathBuf::new(),
        };
        assert_eq!(
            build_windows_command(&config, &media, Accelerator::Tcg),
            Err(WindowsPlanError::InvalidVm)
        );
    }
}
