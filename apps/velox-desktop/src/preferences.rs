//! Глобальные настройки Desktop, отдельно от конфигурации виртуальных машин.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum VideoMode {
    Full,
    Tiles,
    #[default]
    Canvas,
    Mutable,
    Surface,
}

impl VideoMode {
    pub(crate) const ALL: [Self; 5] = [
        Self::Full,
        Self::Tiles,
        Self::Canvas,
        Self::Mutable,
        Self::Surface,
    ];

    /// Стабильный идентификатор режима в конфигурации и UI.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Tiles => "tiles",
            Self::Canvas => "canvas",
            Self::Mutable => "mutable",
            Self::Surface => "surface",
        }
    }

    /// Проверяет доступность API в текущем бинарном файле.
    pub(crate) fn supported(self) -> bool {
        !matches!(self, Self::Mutable | Self::Surface) || cfg!(velox_mutable_atlas)
    }

    /// Не удаляет сохранённый выбор при запуске обычной сборки GPUI.
    pub(crate) fn effective(self) -> Self {
        if self.supported() { self } else { Self::Canvas }
    }

    pub(crate) fn tiled(self) -> bool {
        self != Self::Full
    }

    pub(crate) fn canvas(self) -> bool {
        matches!(self, Self::Canvas | Self::Mutable | Self::Surface)
    }

    pub(crate) fn mutable(self) -> bool {
        matches!(self, Self::Mutable | Self::Surface)
    }
}

/// Настройки применяются как неизменяемый снимок при открытии Viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Preferences {
    pub(crate) video: VideoMode,
    pub(crate) keyboard: Option<String>,
}

impl Preferences {
    /// При отсутствии файла импортирует старые переменные один раз.
    fn legacy() -> Self {
        let enabled = |name| std::env::var(name).as_deref() == Ok("1");
        let video = if std::env::var_os("VELOX_VIDEO_TILES").is_none() {
            if cfg!(velox_mutable_atlas) {
                VideoMode::Surface
            } else {
                VideoMode::Canvas
            }
        } else if !enabled("VELOX_VIDEO_TILES") {
            VideoMode::Full
        } else if !enabled("VELOX_VIDEO_CANVAS") {
            VideoMode::Tiles
        } else if !enabled("VELOX_VIDEO_MUTABLE") {
            VideoMode::Canvas
        } else if enabled("VELOX_VIDEO_SURFACE") {
            VideoMode::Surface
        } else {
            VideoMode::Mutable
        };
        Self {
            video,
            keyboard: std::env::var("VELOX_LAYOUT_KEYBOARD")
                .ok()
                .filter(|name| valid_keyboard(name)),
        }
    }

    /// Проверяет версию, перечисление и имя устройства.
    fn decode(raw: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(raw).map_err(|error| error.to_string())?;
        if value["version"].as_u64() != Some(1) {
            return Err("Неизвестная версия настроек Desktop".into());
        }
        let video = VideoMode::ALL
            .into_iter()
            .find(|mode| value["video"].as_str() == Some(mode.name()))
            .ok_or("Неизвестный видеорежим")?;
        let keyboard = if value["keyboard"].is_null() {
            None
        } else {
            Some(
                value["keyboard"]
                    .as_str()
                    .filter(|name| valid_keyboard(name))
                    .ok_or("Недопустимое имя клавиатуры")?
                    .to_owned(),
            )
        };
        Ok(Self { video, keyboard })
    }

    fn encode(&self) -> String {
        json!({"version": 1, "video": self.video.name(), "keyboard": self.keyboard}).to_string()
    }

    /// Чтение при старте до создания GPUI; ошибка не перезаписывает файл.
    pub(crate) fn load() -> (Self, Option<String>) {
        let result = path().and_then(|path| match std::fs::read_to_string(path) {
            Ok(raw) => Self::decode(&raw).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        });
        match result {
            Ok(Some(value)) => (value, None),
            Ok(None) => (Self::legacy(), None),
            Err(error) => (Self::legacy(), Some(error)),
        }
    }

    /// Атомарно сохраняет настройки в фоновом потоке.
    pub(crate) fn save(&self) -> Result<(), String> {
        self.save_to(&path()?)
    }

    fn save_to(&self, path: &Path) -> Result<(), String> {
        let parent = path.parent().ok_or("Нет каталога настроек")?;
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temp, self.encode()).map_err(|error| error.to_string())?;
        std::fs::rename(temp, path).map_err(|error| error.to_string())
    }
}

/// Каталог XDG; не зависит от рабочего каталога или выбранной ВМ.
fn path() -> Result<PathBuf, String> {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or("Нет XDG_CONFIG_HOME или HOME")?;
    Ok(root.join("velox/desktop.json"))
}

/// Только допустимые имена устройств Hyprland, без аргументов команд.
pub(crate) fn valid_keyboard(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Извлекает уникальные имена без автоматического выбора виртуального устройства.
fn keyboard_names(value: &Value) -> Result<Vec<String>, String> {
    let devices = value["keyboards"]
        .as_array()
        .ok_or("Нет списка клавиатур")?;
    let mut names: Vec<_> = devices
        .iter()
        .filter_map(|device| device["name"].as_str())
        .filter(|name| valid_keyboard(name))
        .map(str::to_owned)
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// Запрашивает реальные устройства вне UI-потока с ограничением времени.
pub(crate) fn keyboards() -> Result<Vec<String>, String> {
    let output = Command::new("timeout")
        .args(["--kill-after=1s", "2s", "hyprctl", "-j", "devices"])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("Не удалось получить клавиатуры Hyprland".into());
    }
    let value = serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    keyboard_names(&value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_validate() {
        for video in VideoMode::ALL {
            let value = Preferences {
                video,
                keyboard: Some("sonix-draconic".into()),
            };
            assert_eq!(Preferences::decode(&value.encode()), Ok(value));
        }
        assert!(Preferences::decode(r#"{"version":1,"video":"bad"}"#).is_err());
        assert!(
            Preferences::decode(r#"{"version":1,"video":"full","keyboard":"-- bad"}"#).is_err()
        );
        assert_eq!(
            VideoMode::Surface.effective(),
            if cfg!(velox_mutable_atlas) {
                VideoMode::Surface
            } else {
                VideoMode::Canvas
            }
        );
    }

    #[test]
    fn devices_are_sorted_valid_and_unique() {
        let value =
            json!({"keyboards":[{"name":"z"},{"name":"a"},{"name":"a"},{"name":"bad name"}]});
        assert_eq!(keyboard_names(&value).unwrap(), ["a", "z"]);
    }

    #[test]
    fn atomic_save_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("velox-preferences-test-{}", std::process::id()));
        let path = dir.join("desktop.json");
        let value = Preferences {
            video: VideoMode::Surface,
            keyboard: None,
        };
        value.save_to(&path).unwrap();
        assert_eq!(
            Preferences::decode(&std::fs::read_to_string(&path).unwrap()),
            Ok(value)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
