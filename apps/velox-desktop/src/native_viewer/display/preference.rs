//! Локальные настройки Viewer для каждой ВМ, отдельно от оборудования.
use super::{Control, Mode, PRESETS};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

static DESIRED: Mutex<BTreeMap<String, Preference>> = Mutex::new(BTreeMap::new());
static WRITES: Mutex<()> = Mutex::new(());

/// Сохраняются только выбранный режим и preset, не fullscreen и не состояние ввода.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Preference {
    mode: Mode,
    preset: usize,
}

impl Preference {
    /// Валидирует данные, в том числе настройки от более новой версии.
    fn parse(raw: &str) -> Option<Self> {
        let (mode, preset) = raw.trim().split_once(' ')?;
        let mode = match mode {
            "fit" => Mode::Fit,
            "dynamic" => Mode::Dynamic,
            "pixel" => Mode::Pixel,
            "fixed" => Mode::Fixed,
            _ => return None,
        };
        let preset = preset.parse::<usize>().ok()?;
        (preset < PRESETS.len()).then_some(Self { mode, preset })
    }

    /// Компактное стабильное представление без зависимости от порядка enum.
    fn encode(self) -> String {
        let mode = match self.mode {
            Mode::Fit => "fit",
            Mode::Dynamic => "dynamic",
            Mode::Pixel => "pixel",
            Mode::Fixed => "fixed",
        };
        format!("{mode} {}\n", self.preset)
    }

    pub(in crate::native_viewer) fn control(self) -> Control {
        Control {
            mode: self.mode,
            preset: self.preset,
            ..Control::default()
        }
    }

    pub(in crate::native_viewer) fn from_control(control: &Control) -> Self {
        Self {
            mode: control.mode,
            preset: control.preset,
        }
    }
}

/// Имя файла кодирует ID без возможности выхода за каталог.
fn file_name(id: &str) -> String {
    let hex = id
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("{hex}.conf")
}

fn path(id: &str) -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("velox/viewer").join(file_name(id)))
}

/// Читается в фоновом потоке до открытия Viewer.
pub(crate) fn load(id: &str) -> Preference {
    if let Some(value) = DESIRED
        .lock()
        .ok()
        .and_then(|values| values.get(id).copied())
    {
        return value;
    }
    path(id)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| Preference::parse(&raw))
        .unwrap_or_default()
}

/// Обновляет только память; открытый заново Viewer сразу увидит последний выбор.
pub(in crate::native_viewer) fn remember(id: &str, value: Preference) {
    if let Ok(mut desired) = DESIRED.lock() {
        desired.insert(id.to_owned(), value);
    }
}

/// Сериализует фоновые записи и всегда сохраняет последнее значение, атомарно.
pub(in crate::native_viewer) fn persist(id: &str) -> Result<(), String> {
    let _guard = WRITES.lock().map_err(|error| error.to_string())?;
    let value = DESIRED
        .lock()
        .map_err(|error| error.to_string())?
        .get(id)
        .copied()
        .ok_or("viewer preference missing")?;
    let path = path(id).ok_or("viewer config directory unavailable")?;
    let parent = path.parent().ok_or("viewer config parent unavailable")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temp, value.encode()).map_err(|error| error.to_string())?;
    std::fs::rename(&temp, &path).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_and_reject_invalid_values() {
        for mode in [Mode::Fit, Mode::Dynamic, Mode::Pixel, Mode::Fixed] {
            let value = Preference { mode, preset: 2 };
            assert_eq!(Preference::parse(&value.encode()), Some(value));
        }
        assert_eq!(Preference::parse("fixed 999"), None);
        assert_eq!(Preference::parse("unknown 0"), None);
        assert_eq!(Preference::parse("fixed -1"), None);
        assert_eq!(file_name("../x"), "2e2e2f78.conf");
    }
}
