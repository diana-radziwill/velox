//! Узкий backend Hyprland: одна явно выбранная клавиатура, точный индекс.
use super::Layout;
use serde_json::Value;
use std::process::{Command, Output};

pub(super) struct Keyboard {
    layouts: Vec<Option<Layout>>,
    index: usize,
}

impl Keyboard {
    fn parse(value: &Value) -> Result<Self, String> {
        let names: Vec<_> = value["layout"]
            .as_str()
            .ok_or("missing layout")?
            .split(',')
            .collect();
        let variants: Vec<_> = value["variant"]
            .as_str()
            .ok_or("missing variant")?
            .split(',')
            .collect();
        if names.is_empty() || names.len() > 32 || variants.len() > names.len() {
            return Err("invalid XKB list".into());
        }
        let layouts: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(i, name)| Layout::from_xkb(name, variants.get(i).copied().unwrap_or("")))
            .collect();
        let index = value["active_layout_index"]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or("missing index")?;
        if index >= layouts.len() {
            return Err("invalid XKB index".into());
        }
        Ok(Self { layouts, index })
    }

    pub(super) fn active(&self) -> Result<Layout, String> {
        self.layouts[self.index].ok_or("unsupported XKB layout".into())
    }

    /// Индекс вычисляется из порядка конкретного устройства.
    fn target_index(&self, target: Layout) -> Result<usize, String> {
        let mut matches = self
            .layouts
            .iter()
            .enumerate()
            .filter(|(_, layout)| **layout == Some(target));
        let (index, _) = matches.next().ok_or("XKB layout unavailable")?;
        if matches.next().is_some() {
            return Err("ambiguous XKB layout".into());
        }
        Ok(index)
    }
}

/// Не передаёт произвольные аргументы или имена устройств от Windows.
pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Ограничивает время вызова штатным GNU timeout на Linux; без shell.
fn command(args: &[&str]) -> Result<Output, String> {
    let result = Command::new("timeout")
        .args(["--kill-after=1s", "2s", "hyprctl"])
        .args(args)
        .output()
        .map_err(|error| error.to_string())?;
    if !result.status.success() {
        return Err("hyprctl failed".into());
    }
    Ok(result)
}

/// Читает состояние только заданной клавиатуры, не main и не первого устройства.
pub(super) fn read(name: &str) -> Result<Keyboard, String> {
    if !valid_name(name) {
        return Err("invalid keyboard name".into());
    }
    let output = command(&["-j", "devices"])?;
    let value: Value = serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    let mut devices = value["keyboards"]
        .as_array()
        .ok_or("missing keyboards")?
        .iter()
        .filter(|value| value["name"].as_str() == Some(name));
    let selected = devices.next().ok_or("keyboard not found")?;
    if devices.next().is_some() {
        return Err("ambiguous keyboard".into());
    }
    Keyboard::parse(selected)
}

/// Устанавливает и проверяет индекс; отменяет действие при смене захвата.
pub(super) fn apply(name: &str, target: Layout, active: impl Fn() -> bool) -> Result<(), String> {
    apply_inner(name, None, target, active)
}

/// Завершающая передача не отменяет самостоятельную смену языка хоста.
pub(super) fn apply_if_unchanged(
    name: &str,
    expected: Layout,
    target: Layout,
    active: impl Fn() -> bool,
) -> Result<(), String> {
    apply_inner(name, Some(expected), target, active)
}

/// Проверяет ожидаемую раскладку непосредственно перед командой Hyprland.
fn apply_inner(
    name: &str,
    expected: Option<Layout>,
    target: Layout,
    active: impl Fn() -> bool,
) -> Result<(), String> {
    let keyboard = read(name)?;
    let index = keyboard.target_index(target)?;
    if keyboard.index == index || !active() || !may_write(keyboard.active()?, expected) {
        return Ok(());
    }
    let output = command(&["switchxkblayout", name, &index.to_string()])?;
    if !String::from_utf8_lossy(&output.stdout)
        .trim()
        .eq_ignore_ascii_case("ok")
    {
        return Err("switchxkblayout rejected".into());
    }
    if read(name)?.active()? != target {
        return Err("XKB change not confirmed".into());
    }
    Ok(())
}

/// При handoff разрешает запись только поверх последнего известного состояния.
fn may_write(current: Layout, expected: Option<Layout>) -> bool {
    expected.is_none_or(|value| current == value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn handoff_does_not_override_new_host_selection() {
        assert!(may_write(Layout::Ru, Some(Layout::Ru)));
        assert!(!may_write(Layout::Us, Some(Layout::Ru)));
        assert!(may_write(Layout::Us, None));
    }

    #[test]
    fn keyboard_order_and_variant_are_respected() {
        let keyboard =
            Keyboard::parse(&json!({"layout":"ru,us","variant":"","active_layout_index":0}))
                .unwrap();
        assert_eq!(keyboard.active(), Ok(Layout::Ru));
        assert_eq!(keyboard.target_index(Layout::Us), Ok(1));
        let other =
            Keyboard::parse(&json!({"layout":"us,ru","variant":"dvorak,","active_layout_index":0}))
                .unwrap();
        assert!(other.active().is_err());
        assert!(other.target_index(Layout::Us).is_err());
    }
}
