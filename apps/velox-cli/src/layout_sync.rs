//! Явная синхронизация одной выбранной XKB-клавиатуры и Windows.
//! Не запускает команды гостя на хосте и не меняет другие устройства.
use serde_json::{Value, json};
use std::{
    process::Command,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Us,
    Ru,
}

impl Layout {
    /// Только проверенные стандартные HKL; не сравниваем один LANGID.
    fn from_hkl(value: &str) -> Option<Self> {
        match u64::from_str_radix(value, 16).ok()? {
            0x0409_0409 => Some(Self::Us),
            0x0419_0419 => Some(Self::Ru),
            _ => None,
        }
    }

    fn from_xkb(layout: &str, variant: &str) -> Option<Self> {
        match (layout, variant) {
            ("us", "") => Some(Self::Us),
            ("ru", "") => Some(Self::Ru),
            _ => None,
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "us" => Some(Self::Us),
            "ru" => Some(Self::Ru),
            _ => None,
        }
    }

    fn hkl(self) -> &'static str {
        match self {
            Self::Us => "0000000004090409",
            Self::Ru => "0000000004190419",
        }
    }
}

/// Список и индекс отдельной клавиатуры, не глобальный input:kb_layout.
struct Keyboard {
    layouts: Vec<Option<Layout>>,
    active: usize,
}

impl Keyboard {
    fn parse(value: &Value) -> Result<Self, String> {
        let layouts: Vec<_> = value["layout"]
            .as_str()
            .ok_or("missing XKB layout")?
            .split(',')
            .collect();
        let variants: Vec<_> = value["variant"]
            .as_str()
            .ok_or("missing XKB variant")?
            .split(',')
            .collect();
        if variants.len() > layouts.len() {
            return Err("invalid XKB variants".into());
        }
        let layouts: Vec<_> = layouts
            .iter()
            .enumerate()
            .map(|(i, name)| Layout::from_xkb(name, variants.get(i).copied().unwrap_or("")))
            .collect();
        let active = value["active_layout_index"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("missing active XKB index")?;
        if active >= layouts.len() {
            return Err("invalid active XKB index".into());
        }
        Ok(Self { layouts, active })
    }

    /// Не угадывает индекс при нескольких одинаковых раскладках.
    fn index(&self, layout: Layout) -> Result<usize, String> {
        let mut matches = self
            .layouts
            .iter()
            .enumerate()
            .filter(|(_, value)| **value == Some(layout));
        let (index, _) = matches.next().ok_or("matching XKB layout unavailable")?;
        if matches.next().is_some() {
            return Err("ambiguous XKB layout".into());
        }
        Ok(index)
    }
}

/// Запрашивает локальный Hyprland, без shell и без команд из Windows.
fn keyboard(name: &str) -> Result<Keyboard, String> {
    if name.is_empty()
        || name.len() > 200
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("invalid keyboard name".into());
    }
    let output = Command::new("hyprctl")
        .args(["-j", "devices"])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("hyprctl devices failed".into());
    }
    let data: Value = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    let mut devices = data["keyboards"]
        .as_array()
        .ok_or("missing keyboards")?
        .iter()
        .filter(|v| v["name"].as_str() == Some(name));
    let device = devices.next().ok_or("keyboard not found")?;
    if devices.next().is_some() {
        return Err("ambiguous keyboard name".into());
    }
    Keyboard::parse(device)
}

/// Одна операция по явному запросу пользователя, без автоматического эха.
pub(super) fn run(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let id = args.next().ok_or("missing VM id")?;
    let direction = args.next().ok_or("missing to-guest or to-host")?;
    let name = args.next().ok_or("missing keyboard name")?;
    if args.next().is_some() || !matches!(direction.as_str(), "to-guest" | "to-host") {
        return Err("usage: vm-layout-sync <id> <to-guest|to-host> <keyboard>".into());
    }
    let host = keyboard(&name)?;
    let reply = super::daemon_request(json!({"command": "vm-guest-status", "id": id}))?;
    let guest = &reply["guest"]["layout"];
    let active = guest["active_hkl"]
        .as_str()
        .ok_or("Windows layout snapshot unavailable")?;
    if direction == "to-guest" {
        let target = host.layouts[host.active].ok_or("unsupported active XKB layout")?;
        set_guest(&id, target, guest)?;
    } else {
        let target = Layout::from_hkl(active).ok_or("unsupported active Windows HKL")?;
        let index = host.index(target)?;
        if host.active != index {
            let output = Command::new("hyprctl")
                .args(["switchxkblayout", &name, &index.to_string()])
                .output()
                .map_err(|e| e.to_string())?;
            if !output.status.success()
                || !String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .eq_ignore_ascii_case("ok")
            {
                return Err("hyprctl switchxkblayout failed".into());
            }
        }
        let confirmed = keyboard(&name)?;
        if confirmed.layouts[confirmed.active] != Some(target) {
            return Err("Hyprland did not confirm requested layout".into());
        }
        println!("Hyprland {name}: {target:?} confirmed");
    }
    Ok(())
}

/// Прямой запрос для изоляции Windows от XKB.
pub(super) fn direct(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let id = args.next().ok_or("missing VM id")?;
    let target = args
        .next()
        .as_deref()
        .and_then(Layout::parse)
        .ok_or("expected us or ru")?;
    if args.next().is_some() {
        return Err("usage: vm-layout-set <id> <us|ru>".into());
    }
    let reply = super::daemon_request(json!({"command": "vm-guest-status", "id": id}))?;
    set_guest(&id, target, &reply["guest"]["layout"])
}

/// Подтверждает HKL по свежему наблюдению, а не по факту постановки в очередь.
fn set_guest(id: &str, target: Layout, guest: &Value) -> Result<(), String> {
    let active = guest["active_hkl"]
        .as_str()
        .ok_or("Windows layout snapshot unavailable")?;
    if Layout::from_hkl(active) == Some(target) {
        println!("Windows already matches {target:?}");
        return Ok(());
    }
    let loaded = guest["loaded_hkl"]
        .as_array()
        .ok_or("Windows layouts unavailable")?;
    if !loaded
        .iter()
        .any(|v| v.as_str().and_then(Layout::from_hkl) == Some(target))
    {
        return Err("matching Windows layout not loaded".into());
    }
    let result =
        super::daemon_request(json!({"command": "vm-layout-set", "id": id, "hkl": target.hkl()}))?;
    if result["status"] != "queued" {
        return Err("layout request not queued".into());
    }
    println!("Windows layout {target:?}: queued; checking actual HKL");
    let started = Instant::now();
    let mut last = Value::Null;
    while started.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(500));
        let reply = super::daemon_request(json!({"command": "vm-guest-status", "id": id}))?;
        let guest = &reply["guest"];
        last = json!({"layout": guest["layout"], "delivery": guest["layout_delivery"]});
        if guest["layout"]["active_hkl"]
            .as_str()
            .and_then(Layout::from_hkl)
            == Some(target)
        {
            println!("Windows layout {target:?}: confirmed");
            return Ok(());
        }
    }
    Err(format!(
        "Windows layout {target:?} not confirmed; last observation: {last}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_mapping_respects_order_variants_and_devices() {
        let keyboard = Keyboard::parse(&json!({
            "layout": "ru,us", "variant": "", "active_layout_index": 0
        }))
        .unwrap();
        assert_eq!(keyboard.layouts[keyboard.active], Some(Layout::Ru));
        assert_eq!(keyboard.index(Layout::Us), Ok(1));
        let variants = Keyboard::parse(&json!({
            "layout": "us,ru", "variant": "dvorak,", "active_layout_index": 0
        }))
        .unwrap();
        assert_eq!(variants.layouts[0], None);
        assert!(variants.index(Layout::Us).is_err());
        assert_eq!(variants.index(Layout::Ru), Ok(1));
        assert_eq!(Layout::from_hkl("0000000004090409"), Some(Layout::Us));
        assert_eq!(Layout::from_hkl("00000000F0020409"), None);
        assert_eq!(Layout::parse("ru"), Some(Layout::Ru));
        assert_eq!(Layout::parse("dvorak"), None);
    }
}
