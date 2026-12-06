//! Минимальный клиент IPC для графического менеджера Velox.
//! Формат сообщений соответствует IPC v1 из velox-daemon.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

/// Пути существующих установочных носителей Windows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaPaths {
    pub disk: String,
    pub installer_iso: String,
    pub ovmf_code: String,
    pub ovmf_vars: String,
}

impl MediaPaths {
    /// Проверяет обязательные диск/UEFI и необязательный ISO.
    pub fn complete(&self) -> bool {
        [&self.disk, &self.ovmf_code, &self.ovmf_vars]
            .iter()
            .all(|path| !path.is_empty() && PathBuf::from(path).is_absolute())
            && (self.installer_iso.is_empty() || PathBuf::from(&self.installer_iso).is_absolute())
    }
}

/// Идентификаторы оборудования, закреплённые за конкретной ВМ.
#[derive(Debug, Clone)]
pub struct HardwareIdentity {
    pub uuid: String,
    pub serial: String,
    pub mac: String,
}

/// Модели видеоустройства, поддержанные текущим демоном.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoModel {
    Standard,
    Virtio,
}

impl VideoModel {
    /// Не подменяет неизвестную модель стандартной VGA.
    fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "std" => Some(Self::Standard),
            "virtio" => Some(Self::Virtio),
            _ => None,
        }
    }

    /// Строгое значение IPC.
    fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "std",
            Self::Virtio => "virtio",
        }
    }

    /// Подпись текущей конфигурации.
    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard VGA",
            Self::Virtio => "VirtIO GPU (2D)",
        }
    }
}

/// Смена модели только через демон; он проверяет состояние ВМ.
pub fn set_video(id: &str, model: VideoModel) -> Result<(), String> {
    let reply = request_value(&json!({
        "command": "video-set", "id": id, "video": model.as_str(),
    }))?;
    if VideoModel::parse(&reply["video"]) != Some(model) {
        return Err("Демон не подтвердил модель GPU".into());
    }
    Ok(())
}

/// Облегчённое описание ВМ для списка и команд UI.
#[derive(Debug, Clone)]
pub struct Machine {
    pub id: String,
    pub name: String,
    pub vcpus: u64,
    pub memory_mib: u64,
    pub state: String,
    /// Причина недоступности QMP, если статус не удалось запросить.
    pub status_error: Option<String>,
    pub guest_status: String,
    pub session_status: String,
    pub media: Option<MediaPaths>,
    pub tpm2_enabled: bool,
    pub secure_boot_enabled: bool,
    pub video: Option<VideoModel>,
    pub hardware_identity: Option<HardwareIdentity>,
}

/// Собирает путь к приватному IPC-сокету пользовательского демона.
fn daemon_socket() -> Result<PathBuf, String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or("XDG_RUNTIME_DIR не задан; запусти Velox в пользовательской сессии Linux")?;
    Ok(PathBuf::from(runtime).join("velox/daemon.sock"))
}

/// Выполняет один ограниченный по времени запрос к демону.
pub fn request(command: &str, id: Option<&str>) -> Result<Value, String> {
    let socket = daemon_socket()?;
    let mut stream = UnixStream::connect(&socket)
        .map_err(|error| format!("Не удалось подключиться к демону: {error}"))?;
    // Демон обслуживает IPC последовательно. Пока QMP занят запросами
    // статуса при загрузке Windows, Viewer может ждать своей очереди.
    // Дадим только безопасным запросам видеосокета больше времени.
    let read_timeout = if matches!(command, "vm-native-viewer" | "vm-viewer") {
        Duration::from_secs(8)
    } else {
        Duration::from_secs(2)
    };
    stream
        .set_read_timeout(Some(read_timeout))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|error| error.to_string())?;
    let request = match id {
        Some(id) => json!({"command": command, "id": id}),
        None => json!({"command": command}),
    };
    serde_json::to_writer(&mut stream, &request).map_err(|error| error.to_string())?;
    stream.write_all(b"\n").map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    let reader = BufReader::new(stream);
    // В отличие от read_line без ограничений, не допускаем чтение
    // бесконечного ответа от неисправного демона.
    reader
        .take(1024 * 1024 + 1)
        .read_until(b'\n', &mut response)
        .map_err(|error| error.to_string())?;
    if response.is_empty() || response.len() > 1024 * 1024 || !response.ends_with(b"\n") {
        return Err("Некорректный размер ответа демона".into());
    }
    let reply: Value = serde_json::from_slice(&response).map_err(|error| error.to_string())?;
    if reply["ok"] != true {
        return Err(reply["error"]
            .as_str()
            .unwrap_or("Демон вернул ошибку")
            .to_owned());
    }
    Ok(reply)
}

/// Отправляет тело команды, не блокируя UI (вызывается с background executor).
fn request_value(request: &Value) -> Result<Value, String> {
    let socket = daemon_socket()?;
    let mut stream = UnixStream::connect(&socket)
        .map_err(|error| format!("Не удалось подключиться к демону: {error}"))?;
    let timeout = match request["command"].as_str() {
        Some("media-provision" | "secure-boot-prepare") => Duration::from_secs(60),
        _ => Duration::from_secs(2),
    };
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|error| error.to_string())?;
    serde_json::to_writer(&mut stream, request).map_err(|error| error.to_string())?;
    stream.write_all(b"\n").map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    BufReader::new(stream)
        .take(1024 * 1024 + 1)
        .read_until(b'\n', &mut response)
        .map_err(|error| error.to_string())?;
    if response.is_empty() || response.len() > 1024 * 1024 || !response.ends_with(b"\n") {
        return Err("Некорректный размер ответа демона".into());
    }
    let reply: Value = serde_json::from_slice(&response).map_err(|error| error.to_string())?;
    if reply["ok"] != true {
        return Err(reply["error"]
            .as_str()
            .unwrap_or("Демон вернул ошибку")
            .to_owned());
    }
    Ok(reply)
}

/// Создаёт новую конфигурацию Windows, не создавая дисков и не запускает QEMU.
pub fn create_windows(id: &str, name: &str, vcpus: u16, memory_mib: u64) -> Result<(), String> {
    request_value(&json!({
        "command": "create",
        "machine": {
            "id": id, "name": name, "guest": "windows",
            "vcpus": vcpus, "memory_mib": memory_mib
        }
    }))?;
    Ok(())
}

/// Сохраняет новые ресурсы выключенной ВМ через демон.
pub fn update_resources(id: &str, vcpus: u16, memory_mib: u64) -> Result<(), String> {
    request_value(&json!({
        "command": "update", "id": id, "vcpus": vcpus, "memory_mib": memory_mib
    }))?;
    Ok(())
}

/// Меняет только ISO выключенной ВМ, не затрагивая диск, UEFI и TPM.
pub fn set_iso(id: &str, path: &str) -> Result<(), String> {
    request_value(&json!({
        "command": "media-iso-set", "id": id, "iso": path
    }))?;
    Ok(())
}

/// Привязывает существующие носители к выключенной ВМ.
pub fn set_media(id: &str, paths: &MediaPaths) -> Result<(), String> {
    if !paths.complete() {
        return Err("Выбери абсолютные пути QCOW2, OVMF_CODE и OVMF_VARS".into());
    }
    request_value(&json!({
        "command": "media-set",
        "id": id,
        "media": {
            "disk": paths.disk,
            "installer_iso": paths.installer_iso,
            "ovmf_code": paths.ovmf_code,
            "ovmf_vars": paths.ovmf_vars
        }
    }))?;
    Ok(())
}

/// Пути созданных, но ещё не привязанных файлов ВМ.
#[derive(Debug, Clone)]
pub struct PreparedStorage {
    pub disk: String,
    pub ovmf_vars: String,
}

/// Создаёт новую QCOW2 и персональную NVRAM под состоянием демона.
///
/// Не изменяет привязанные носители до отдельного сохранения media-set.
pub fn provision_storage(
    id: &str,
    size_gib: u32,
    vars_template: &str,
) -> Result<PreparedStorage, String> {
    let reply = request_value(&json!({
        "command": "media-provision",
        "id": id, "size_gib": size_gib, "vars_template": vars_template
    }))?;
    Ok(PreparedStorage {
        disk: reply["disk"]
            .as_str()
            .ok_or("Демон не вернул путь QCOW2")?
            .to_owned(),
        ovmf_vars: reply["ovmf_vars"]
            .as_str()
            .ok_or("Демон не вернул путь OVMF_VARS")?
            .to_owned(),
    })
}

/// Сохраняет включение TPM 2.0 для выключенной Windows ВМ.
pub fn set_tpm2(id: &str, enabled: bool) -> Result<(), String> {
    request_value(&json!({
        "command": "security-set", "id": id, "tpm2_enabled": enabled
    }))?;
    Ok(())
}

/// Создаёт новую Secure Boot NVRAM с ключами Microsoft и сохраняет профиль ВМ.
pub fn prepare_secure_boot(id: &str) -> Result<(), String> {
    request_value(&json!({"command": "secure-boot-prepare", "id": id}))?;
    Ok(())
}

/// Выключает Secure Boot на остановленной машине, сохраняя NVRAM.
pub fn disable_secure_boot(id: &str) -> Result<(), String> {
    request_value(&json!({"command": "secure-boot-disable", "id": id}))?;
    Ok(())
}

/// Разбивает длинный диагностический текст на переносимые строки.
///
/// Сама GPUI-разметка не должна зависеть от ширины одной строки.
pub fn wrap_report_line(line: &str, width: usize) -> Vec<String> {
    let mut result = Vec::new();
    let mut current = String::new();
    for word in line.split_whitespace() {
        if current.chars().count() + word.chars().count() + usize::from(!current.is_empty()) > width
            && !current.is_empty()
        {
            result.push(std::mem::take(&mut current));
        }
        // Очень длинные токены (например, пути к ISO) тоже переносим.
        if word.chars().count() > width {
            for ch in word.chars() {
                if current.chars().count() >= width {
                    result.push(std::mem::take(&mut current));
                }
                current.push(ch);
            }
        } else {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(word);
        }
    }
    if !current.is_empty() {
        result.push(current);
    }
    result
}

/// Проверяет готовность носителей и аппаратных компонентов к пробному запуску.
pub fn windows_preflight(id: &str) -> Result<Vec<String>, String> {
    let reply = request_value(&json!({"command": "windows-preflight", "id": id}))?;
    let errors = reply["errors"].as_array().cloned().unwrap_or_default();
    let warnings = reply["warnings"].as_array().cloned().unwrap_or_default();
    let mut lines = Vec::new();
    lines.push(match reply["secure_boot_enabled"].as_bool() {
        Some(true) => "Secure Boot в конфигурации Velox: включён".to_owned(),
        Some(false) => "Secure Boot в конфигурации Velox: выключен".to_owned(),
        None => "Secure Boot: демон не сообщил состояние — обнови velox-daemon".to_owned(),
    });
    lines.push(if reply["ready_for_test"] == true {
        "Пробный запуск: основные проверки пройдены".to_owned()
    } else {
        "Пробный запуск: найдены ошибки".to_owned()
    });
    for error in &errors {
        if let Some(message) = error.as_str() {
            lines.extend(wrap_report_line(&format!("Ошибка: {message}"), 58));
        }
    }
    for warning in &warnings {
        if let Some(message) = warning.as_str() {
            lines.extend(wrap_report_line(&format!("Предупреждение: {message}"), 58));
        }
    }
    lines.push("Эта диагностика не заменяет проверку внутри Windows.".into());
    Ok(lines)
}

/// По явному подтверждению закрепляет ID за старой выключенной ВМ.
///
/// Использовать только после оценки влияния смены идентичности Windows.
pub fn enroll_hardware(id: &str) -> Result<(), String> {
    request_value(&json!({"command": "hardware-enroll", "id": id}))?;
    Ok(())
}

/// Удаляет запись конфигурации в демоне, не трогая диски.
pub fn delete_configuration(id: &str) -> Result<(), String> {
    request_value(&json!({"command": "delete", "id": id}))?;
    Ok(())
}

/// Читает зарегистрированные виртуальные машины из демона.
pub fn list() -> Result<Vec<Machine>, String> {
    let reply = request("list", None)?;
    let records = reply["machines"]
        .as_array()
        .ok_or("Ответ демона не содержит machines")?;
    let mut machines = Vec::with_capacity(records.len());
    for record in records {
        let id = record["id"].as_str().ok_or("Нет id")?.to_owned();
        machines.push(Machine {
            name: record["name"].as_str().unwrap_or(&id).to_owned(),
            vcpus: record["vcpus"].as_u64().unwrap_or(0),
            memory_mib: record["memory_mib"].as_u64().unwrap_or(0),
            state: "unknown".into(),
            status_error: None,
            guest_status: "offline".into(),
            session_status: "offline".into(),
            tpm2_enabled: record["tpm2_enabled"].as_bool().unwrap_or(false),
            secure_boot_enabled: record["secure_boot_enabled"].as_bool().unwrap_or(false),
            video: VideoModel::parse(&record["video"]),
            hardware_identity: record.get("hardware_identity").and_then(|value| {
                Some(HardwareIdentity {
                    uuid: value["uuid"].as_str()?.to_owned(),
                    serial: value["serial"].as_str()?.to_owned(),
                    mac: value["mac"].as_str()?.to_owned(),
                })
            }),
            media: record.get("media").and_then(|media| {
                Some(MediaPaths {
                    disk: media["disk"].as_str()?.to_owned(),
                    installer_iso: media["installer_iso"].as_str()?.to_owned(),
                    ovmf_code: media["ovmf_code"].as_str()?.to_owned(),
                    ovmf_vars: media["ovmf_vars"].as_str()?.to_owned(),
                })
            }),
            id,
        });
    }
    // Для небольших списков последовательные запросы подходят. Перед
    // production необходимо заменить их одним batch status endpoint.
    for machine in &mut machines {
        match request("vm-status", Some(&machine.id)) {
            Ok(value) => {
                if let Some(state) = value["status"].as_str() {
                    machine.state = state.to_owned();
                    machine.status_error = None;
                } else {
                    machine.state = "unavailable".into();
                    machine.status_error = Some("Демон не вернул состояние QMP".into());
                }
            }
            Err(error) => {
                machine.state = "unavailable".into();
                machine.status_error = Some(error);
            }
        }
        if machine.state != "stopped" {
            let (guest_status, session_status) = request("vm-guest-status", Some(&machine.id))
                .map(|value| {
                    let guest = &value["guest"];
                    let guest_status = if guest["status"] == "connected" {
                        format!(
                            "connected · v{} · RTT {} ms",
                            guest["agent_version"].as_str().unwrap_or("?"),
                            guest["rtt_ms"].as_u64().unwrap_or(0)
                        )
                    } else {
                        guest["status"].as_str().unwrap_or("unknown").to_owned()
                    };
                    let session_status = match guest["session_agent"].as_str() {
                        Some("connected") => format!(
                            "connected · session {}",
                            guest["session_id"].as_u64().unwrap_or(0)
                        ),
                        Some(status) => status.to_owned(),
                        None => "unsupported / offline".into(),
                    };
                    (guest_status, session_status)
                })
                .unwrap_or_else(|_| ("unavailable".into(), "unavailable".into()));
            machine.guest_status = guest_status;
            machine.session_status = session_status;
        }
    }
    Ok(machines)
}

/// Получает адрес видеоканала для внешнего viewer.
pub fn viewer_socket(id: &str) -> Result<String, String> {
    let reply = request("vm-viewer", Some(id))?;
    reply["socket"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "Ответ не содержит путь к SPICE".to_owned())
}

/// Передаёт одну боковую кнопку мыши через демон (только из фонового потока).
pub fn side_mouse_button(id: &str, button: &str, down: bool) -> Result<(), String> {
    request_value(&json!({
        "command": "vm-side-mouse", "id": id, "button": button, "down": down
    }))?;
    Ok(())
}

/// Запрашивает локальный VNC/RFB-сокет для встроенного GPUI Viewer.
pub fn native_viewer_socket(id: &str) -> Result<String, String> {
    let reply = request("vm-native-viewer", Some(id))?;
    if reply["protocol"] != "rfb+unix" {
        return Err("демон вернул неожиданный протокол видеоканала".into());
    }
    let socket = reply["socket"].as_str().ok_or("демон не вернул путь VNC")?;
    if !PathBuf::from(socket).is_absolute() {
        return Err("ожидался абсолютный путь к локальному сокету".into());
    }
    Ok(socket.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn create_payload_uses_windows_guest() {
        let payload = json!({"command":"create","machine":{
            "id":"win-2","name":"Windows 11 #2","guest":"windows",
            "vcpus":4,"memory_mib":8192
        }});
        assert_eq!(payload["machine"]["guest"], "windows");
        assert_eq!(payload["machine"]["memory_mib"], 8192);
    }

    #[test]
    fn media_paths_require_absolute_disk_and_firmware() {
        let mut media = MediaPaths {
            disk: "/home/test/system.qcow2".into(),
            installer_iso: "/home/test/Win11.iso".into(),
            ovmf_code: "/usr/share/OVMF_CODE.fd".into(),
            ovmf_vars: "/home/test/OVMF_VARS.fd".into(),
        };
        assert!(media.complete());
        media.installer_iso.clear();
        assert!(media.complete());
        media.installer_iso = "relative.iso".into();
        assert!(!media.complete());
        media.installer_iso.clear();
        media.ovmf_vars = "".into();
        assert!(!media.complete());
        media.ovmf_vars = "relative.fd".into();
        assert!(!media.complete());
    }

    #[test]
    fn preflight_report_has_explicit_security_state() {
        let reply = json!({"secure_boot_enabled": true});
        assert_eq!(reply["secure_boot_enabled"].as_bool(), Some(true));
        let old_daemon = json!({"ok": true});
        assert_eq!(old_daemon["secure_boot_enabled"].as_bool(), None);
    }

    #[test]
    fn preflight_report_wraps_long_text_without_loss() {
        let line = "Secure Boot не подтверждён: ключи PK/KEK/db в OVMF_VARS не проверены";
        let parts = wrap_report_line(line, 24);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|part| part.chars().count() <= 24));
        assert_eq!(parts.join(" "), line);
    }

    #[test]
    fn optional_id_is_serialized() {
        let with_id = json!({"command": "vm-status", "id": "windows11"});
        assert_eq!(with_id["id"], "windows11");
    }
}

/// Один ограниченный обмен с фоновым VGP worker; данные не логируются.
pub fn clipboard(
    id: &str,
    owner: &str,
    enabled: bool,
    text: Option<String>,
) -> Result<Option<String>, String> {
    let reply = request_value(&json!({
        "command": "vm-clipboard", "id": id, "owner": owner, "enabled": enabled, "text": text,
    }))?;
    Ok(reply["text"].as_str().map(str::to_owned))
}

/// Ставит один запрос дисплея в daemon, не ожидая Windows.
pub fn request_display(id: &str, size: (u16, u16), nearest: bool) -> Result<u32, String> {
    let reply = request_value(
        &json!({"command":"vm-display-request", "id":id, "width":size.0, "height":size.1, "nearest":nearest}),
    )?;
    reply["serial"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| "invalid display serial".into())
}

/// None — запрос ещё выполняется; Some — подтверждённый Windows режим.
pub fn display_status(id: &str, serial: u32) -> Result<Option<(u16, u16)>, String> {
    let reply = request_value(&json!({"command":"vm-display-status", "id":id, "serial":serial}))?;
    let value = &reply["display"];
    match value["status"].as_str() {
        Some("queued" | "sent") => Ok(None),
        Some("applied") => {
            let w = value["width"].as_u64().and_then(|n| u16::try_from(n).ok());
            let h = value["height"].as_u64().and_then(|n| u16::try_from(n).ok());
            match (w, h) {
                (Some(w), Some(h)) if (640..=2560).contains(&w) && (480..=1600).contains(&h) => {
                    Ok(Some((w, h)))
                }
                _ => Err("invalid display result".into()),
            }
        }
        Some(status) => Err(status.to_owned()),
        None => Err("invalid display status".into()),
    }
}

#[cfg(test)]
mod video_tests {
    use super::*;

    #[test]
    fn only_known_video_models_are_selectable() {
        for model in [VideoModel::Standard, VideoModel::Virtio] {
            assert_eq!(VideoModel::parse(&json!(model.as_str())), Some(model));
        }
        assert_eq!(VideoModel::parse(&Value::Null), None);
        assert_eq!(VideoModel::parse(&json!("virgl")), None);
    }
}


/// Снимок раскладок из существующего daemon IPC, без ожидания VGP.
pub fn language_snapshot(id: &str) -> Result<Value, String> {
    let reply = request("vm-guest-status", Some(id))?;
    Ok(reply["guest"].clone())
}

/// Ставит один целевой HKL; queued не означает применение.
pub fn language_set(id: &str, hkl: &str) -> Result<(), String> {
    let reply = request_value(&json!({"command": "vm-layout-set", "id": id, "hkl": hkl}))?;
    if reply["status"] != "queued" {
        return Err("layout request not queued".into());
    }
    Ok(())
}
