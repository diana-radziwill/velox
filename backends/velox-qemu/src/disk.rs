//! Создание новых дисков QCOW2 с помощью установленного qemu-img.

use std::fmt;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

/// Ошибка создания виртуального диска.
#[derive(Debug)]
pub enum DiskError {
    /// Неподдерживаемый размер диска.
    InvalidSize,
    /// Целевой файл уже существует и не должен перезаписываться.
    AlreadyExists,
    /// Невозможно запустить qemu-img.
    Io(io::Error),
    /// qemu-img завершился с ошибкой.
    ToolFailed(String),
}

impl fmt::Display for DiskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize => write!(f, "размер диска должен быть от 1 до 2048 ГиБ"),
            Self::AlreadyExists => write!(f, "диск уже существует; перезапись запрещена"),
            Self::Io(error) => write!(f, "невозможно выполнить qemu-img: {error}"),
            Self::ToolFailed(message) => write!(f, "qemu-img завершился с ошибкой: {message}"),
        }
    }
}

impl std::error::Error for DiskError {}

/// Создаёт новый виртуальный диск формата QCOW2.
///
/// Эта операция не использует командную оболочку и не должна перезаписывать
/// имеющийся файл. Не предназначена для одновременных операций с одним путём.
///
/// # Ошибки
/// Возвращает ошибку при неправильном размере, существующем файле,
/// недоступном qemu-img или ошибке утилиты.
pub fn create_qcow2(tool: &Path, destination: &Path, size_gib: u32) -> Result<(), DiskError> {
    if !(1..=2048).contains(&size_gib) {
        return Err(DiskError::InvalidSize);
    }
    if destination.exists() {
        return Err(DiskError::AlreadyExists);
    }
    let size = format!("{size_gib}G");
    let output = Command::new(tool)
        .arg("create")
        .arg("-f")
        .arg("qcow2")
        .arg(destination)
        .arg(size)
        .stdin(Stdio::null())
        .output()
        .map_err(DiskError::Io)?;

    if !output.status.success() {
        return Err(DiskError::ToolFailed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_size_is_rejected_before_launch() {
        let tool = Path::new("qemu-img");
        let file = Path::new("disk.qcow2");
        assert!(matches!(
            create_qcow2(tool, file, 0),
            Err(DiskError::InvalidSize)
        ));
        assert!(matches!(
            create_qcow2(tool, file, 2049),
            Err(DiskError::InvalidSize)
        ));
    }

    #[test]
    fn existing_disk_is_not_overwritten() {
        let path = std::env::temp_dir().join(format!(
            "velox-qcow2-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, b"existing data").unwrap();
        assert!(matches!(
            create_qcow2(Path::new("does-not-matter"), &path, 64),
            Err(DiskError::AlreadyExists)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"existing data");
        std::fs::remove_file(&path).unwrap();
    }
}
