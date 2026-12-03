//! Системный диалог выбора существующего файла без дополнительных Rust-зависимостей.
//! На Omarchy/Arch требуется пакет zenity.

use std::path::Path;
use std::process::Command;

/// Поле привязки носителя виртуальной машины.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MediaField {
    Disk,
    Iso,
    OvmfCode,
    OvmfVars,
}

impl MediaField {
    /// Подпись кнопки выбора файла.
    pub fn label(self) -> &'static str {
        match self {
            Self::Disk => "QCOW2 — выбрать диск",
            Self::Iso => "ISO — выбрать установщик",
            Self::OvmfCode => "OVMF_CODE — выбрать прошивку",
            Self::OvmfVars => "OVMF_VARS — выбрать NVRAM",
        }
    }

    /// Ограничивает выбор существующими файлами на хосте.
    fn title(self) -> &'static str {
        match self {
            Self::Disk => "Выбери существующий диск QCOW2",
            Self::Iso => "Выбери установочный ISO Windows",
            Self::OvmfCode => "Выбери OVMF_CODE.fd",
            Self::OvmfVars => "Выбери индивидуальный OVMF_VARS.fd",
        }
    }
}

/// Открывает внешний системный файловый диалог.
///
/// Возвращает Ok(None) при отмене пользователем. Вызывать только в фоновом
/// потоке: процесс диалога ожидает взаимодействия пользователя.
///
/// # Ошибки
/// Возвращает ошибку, если zenity отсутствует, произошёл сбой или путь
/// не ведёт к существующему обычному файлу.
pub fn pick(field: MediaField) -> Result<Option<String>, String> {
    let output = Command::new("zenity")
        .arg("--file-selection")
        .arg("--title")
        .arg(field.title())
        .output()
        .map_err(|error| {
            format!("Не удалось открыть диалог выбора файлов: {error}. Установи zenity")
        })?;
    if !output.status.success() {
        // zenity возвращает 1 при обычной отмене диалога.
        if output.status.code() == Some(1) {
            return Ok(None);
        }
        return Err(format!(
            "Диалог выбора файла завершился с кодом {:?}",
            output.status.code()
        ));
    }
    let raw = String::from_utf8(output.stdout)
        .map_err(|_| "Путь к файлу содержит некорректный UTF-8".to_owned())?;
    let path = raw.trim_end_matches(['\r', '\n']);
    if !Path::new(path).is_absolute() || !Path::new(path).is_file() {
        return Err("Не выбран существующий абсолютный путь к обычному файлу".into());
    }
    Ok(Some(path.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_fields_have_titles() {
        for field in [
            MediaField::Disk,
            MediaField::Iso,
            MediaField::OvmfCode,
            MediaField::OvmfVars,
        ] {
            assert!(!field.label().is_empty());
            assert!(!field.title().is_empty());
        }
    }
}
