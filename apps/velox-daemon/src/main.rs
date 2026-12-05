//! Пользовательский демон Velox: IPC и постоянный реестр конфигураций.
//!
//! Демон хранит конфигурации и владеет тестовыми и Windows-процессами QEMU.

#[cfg(not(target_os = "linux"))]
compile_error!("velox-daemon поддерживает только Linux");

mod clipboard;
mod display;
mod guest_connection;
mod supervisor;
mod swtpm;

use supervisor::{Supervisor, WindowsLaunchOptions};

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use velox_config::validate;
use velox_domain::{GuestOs, VmConfig, VmId};
use velox_qemu::{WindowsIdentity, WindowsMedia, create_qcow2, initialize_uefi_vars};

const MAX_REQUEST: u64 = 65_536;

/// Возвращает пользовательский каталог для сокета управления.
fn runtime_dir() -> io::Result<PathBuf> {
    let path = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR не задан"))?;
    Ok(path.join("velox"))
}

/// Возвращает пользовательский каталог постоянных данных.
fn state_dir() -> io::Result<PathBuf> {
    if let Some(path) = std::env::var_os("XDG_STATE_HOME") {
        return Ok(PathBuf::from(path).join("velox"));
    }
    let home = std::env::var_os("HOME")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME не задан"))?;
    Ok(PathBuf::from(home).join(".local/state/velox"))
}

/// Создаёт приватный каталог или проверяет его права доступа.
fn private_dir(path: &Path) -> io::Result<()> {
    if !path.exists() {
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path)?;
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "небезопасный каталог Velox",
        ));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "каталог Velox должен иметь права 0700",
        ));
    }
    Ok(())
}

/// Преобразует значения JSON в проверенную конфигурацию гостя.
fn parse_vm(value: &Value) -> Result<VmConfig, String> {
    let id = value["id"].as_str().ok_or("поле id обязательно")?;
    let name = value["name"].as_str().ok_or("поле name обязательно")?;
    let guest = match value["guest"].as_str() {
        Some("windows") => GuestOs::Windows,
        Some("linux") => GuestOs::Linux,
        Some("other") => GuestOs::Other,
        _ => return Err("guest должен быть windows, linux или other".into()),
    };
    let vcpus = value["vcpus"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .ok_or("vcpus вне диапазона")?;
    let memory_mib = value["memory_mib"]
        .as_u64()
        .ok_or("memory_mib вне диапазона")?;
    let vm = VmConfig {
        id: VmId(id.to_owned()),
        name: name.to_owned(),
        guest,
        vcpus,
        memory_mib,
    };
    validate(&vm).map_err(|errors| format!("ошибки конфигурации: {errors:?}"))?;
    Ok(vm)
}

/// Преобразует доменную модель в стабильный формат хранения.
fn vm_json(vm: &VmConfig) -> Value {
    let guest = match vm.guest {
        GuestOs::Windows => "windows",
        GuestOs::Linux => "linux",
        GuestOs::Other => "other",
    };
    json!({
        "id": vm.id.0, "name": vm.name, "guest": guest,
        "vcpus": vm.vcpus, "memory_mib": vm.memory_mib
    })
}

/// Сохранённая конфигурация с необязательными носителями Windows.
#[derive(Clone)]
struct SavedVm {
    config: VmConfig,
    video: velox_qemu::WindowsVideo,
    media: Option<WindowsMedia>,
    /// Включённый пользователем TPM 2.0, по умолчанию выключен.
    tpm2_enabled: bool,
    /// Подготовлены ключи Microsoft и профиль Secure Boot/SMM.
    secure_boot_enabled: bool,
    /// Прошивка противоположного режима для безопасного переключения назад.
    alternate_firmware_media: Option<WindowsMedia>,
    /// Назначена ли постоянная аппаратная идентичность (старые ВМ = None).
    hardware_identity: Option<WindowsIdentity>,
}

/// Создаёт случайные UUIDv4, SMBIOS serial и локально управляемый MAC.
///
/// Источник /dev/urandom предоставляет системную криптографическую случайность,
/// не связанную с именем, временем или иными публичными данными.
/// # Ошибки
/// Возвращает ошибку, если ОС не может предоставить случайные байты.
fn new_hardware_identity() -> Result<WindowsIdentity, String> {
    let mut random = [0u8; 24];
    let mut source = fs::File::open("/dev/urandom")
        .map_err(|error| format!("нет источника случайности: {error}"))?;
    source
        .read_exact(&mut random)
        .map_err(|error| format!("не удалось получить аппаратные ID: {error}"))?;
    random[6] = (random[6] & 0x0f) | 0x40; // UUIDv4
    random[8] = (random[8] & 0x3f) | 0x80; // UUID variant RFC 4122
    let hex = random[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let uuid = format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    );
    let serial = format!(
        "VELOX-{}",
        random[16..24]
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<String>()
    );
    let mac = format!(
        "02:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        random[16], random[17], random[18], random[19], random[20]
    );
    let identity = WindowsIdentity { uuid, serial, mac };
    if !identity.valid() {
        return Err("сгенерированы некорректные аппаратные идентификаторы".into());
    }
    Ok(identity)
}

/// Восстанавливает ID из постоянного реестра, не заменяя их на новые.
fn parse_hardware_identity(value: &Value) -> Result<Option<WindowsIdentity>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let identity = WindowsIdentity {
        uuid: value["uuid"]
            .as_str()
            .ok_or("hardware_identity.uuid обязателен")?
            .to_owned(),
        serial: value["serial"]
            .as_str()
            .ok_or("hardware_identity.serial обязателен")?
            .to_owned(),
        mac: value["mac"]
            .as_str()
            .ok_or("hardware_identity.mac обязателен")?
            .to_owned(),
    };
    if !identity.valid() {
        return Err("некорректная аппаратная идентичность в реестре".into());
    }
    Ok(Some(identity))
}

/// Читает абсолютные пути к файлам ВМ из запроса.
fn parse_media(value: &Value) -> Result<WindowsMedia, String> {
    fn path(value: &Value, key: &str) -> Result<PathBuf, String> {
        let raw = value[key]
            .as_str()
            .ok_or_else(|| format!("отсутствует {key}"))?;
        let path = PathBuf::from(raw);
        if !path.is_absolute() || raw.contains('\0') || raw.contains('\n') {
            return Err(format!("{key} должен быть абсолютным путём"));
        }
        Ok(path)
    }
    Ok(WindowsMedia {
        disk: path(value, "disk")?,
        installer_iso: if value["installer_iso"].as_str() == Some("") {
            PathBuf::new()
        } else {
            path(value, "installer_iso")?
        },
        ovmf_code: path(value, "ovmf_code")?,
        ovmf_vars: path(value, "ovmf_vars")?,
    })
}

/// Проверяет выбранные файлы непосредственно перед назначением ВМ.
///
/// Это проверка наличия и типа, не попытка определить, загружается ли Windows.
/// # Ошибки
/// Возвращает название отсутствующего или недоступного файла.
fn validate_media_files(media: &WindowsMedia) -> Result<(), String> {
    for (name, path) in [
        ("QCOW2", &media.disk),
        ("ISO", &media.installer_iso),
        ("OVMF_CODE", &media.ovmf_code),
        ("OVMF_VARS", &media.ovmf_vars),
    ] {
        if name == "ISO" && path.as_os_str().is_empty() {
            continue;
        }
        if !fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
            return Err(format!(
                "{name}: файл не найден или недоступен: {}",
                path.display()
            ));
        }
    }
    if media.disk == media.ovmf_vars {
        return Err("Диск и UEFI NVRAM должны быть отдельными файлами".into());
    }
    Ok(())
}

/// Проверяет размер новой UEFI NVRAM относительно исходного шаблона.
///
/// Arch OVMF_VARS.4m.fd обычно занимает 528 КиБ, а не 4 МиБ.
/// Число «4m» обозначает суммарный адресный объём OVMF CODE + VARS.
/// Поэтому абсолютный порог в 1 МиБ ошибочно отвергал корректный вывод.
fn check_nvram_size(template: &Path, generated: &Path) -> Result<(), String> {
    let source = fs::metadata(template)
        .map_err(|error| format!("Не удалось прочитать шаблон NVRAM: {error}"))?;
    let result = fs::symlink_metadata(generated)
        .map_err(|error| format!("Новая NVRAM не создана: {error}"))?;
    if !source.is_file() || !result.file_type().is_file() {
        return Err("Исходная или новая NVRAM не является обычным файлом".into());
    }
    let expected = source.len();
    let actual = result.len();
    if expected < 64 * 1024 || actual != expected {
        return Err(format!(
            "Размер NVRAM неверен: создано {actual} байт, шаблон {expected} байт"
        ));
    }
    Ok(())
}

/// Создаёт новую Secure Boot NVRAM с ключами Microsoft, не изменяя старую.
///
/// Использует Arch Linux OVMF (4 MiB) и virt-fw-vars. Настройки загрузки
/// исходной NVRAM не переносятся: создание требует подтверждения в UI.
fn prepare_secure_boot_nvram(
    registry: &Path,
    id: &str,
    media: &WindowsMedia,
) -> Result<(PathBuf, PathBuf), String> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("недопустимый ID для каталога Secure Boot".into());
    }
    let firmware_dir = media
        .ovmf_code
        .parent()
        .ok_or("у OVMF_CODE не найден каталог")?;
    let code = firmware_dir.join("OVMF_CODE.secboot.4m.fd");
    if !fs::metadata(&code).is_ok_and(|meta| meta.is_file()) {
        return Err(format!(
            "Не найдена Secure Boot прошивка: {}. Установи edk2-ovmf",
            code.display()
        ));
    }
    // Свежий шаблон: не копируем переменные и BootOrder уже установленной ОС.
    let template = firmware_dir.join("OVMF_VARS.4m.fd");
    if !fs::metadata(&template).is_ok_and(|meta| meta.is_file()) {
        return Err(format!(
            "Не найден исходный шаблон VARS: {}",
            template.display()
        ));
    }
    let parent = registry.parent().ok_or("нет каталога состояния Velox")?;
    let root = parent.join("vms");
    private_dir(&root).map_err(|error| error.to_string())?;
    let vm_dir = root.join(id);
    private_dir(&vm_dir).map_err(|error| error.to_string())?;
    let destination = vm_dir.join("OVMF_VARS.secboot.fd");
    // Уникальное имя используется для предотвращения любой перезаписи.
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(format!(
            "Secure Boot NVRAM уже существует: {}. Не перезаписываем.",
            destination.display()
        ));
    }
    // Собственный временный путь также защищён от перезаписи.
    let temp = vm_dir.join(format!("OVMF_VARS.secboot-{}.tmp", std::process::id()));
    if fs::symlink_metadata(&temp).is_ok() {
        return Err("временная NVRAM уже существует, создание отменено".into());
    }
    let output = std::process::Command::new("virt-fw-vars")
        .arg("--input")
        .arg(&template)
        .arg("--output")
        .arg(&temp)
        .arg("--enroll-microsoft")
        .arg("--secure-boot")
        .output()
        .map_err(|error| format!("Нужна утилита virt-fw-vars из пакета virt-firmware: {error}"))?;
    if !output.status.success() {
        let _ = fs::remove_file(&temp);
        return Err(format!(
            "Не удалось зарегистрировать ключи Microsoft: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    if let Err(error) = check_nvram_size(&template, &temp) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    // virt-fw-vars действительно должен уметь перечитать созданную NVRAM.
    // Это проверка формата; реальное включение Secure Boot проверяется гостем.
    let verified = std::process::Command::new("virt-fw-vars")
        .arg("--input")
        .arg(&temp)
        .arg("--print")
        .output()
        .map_err(|error| format!("Не удалось проверить UEFI NVRAM: {error}"));
    match verified {
        Ok(result) if result.status.success() => {}
        Ok(result) => {
            let _ = fs::remove_file(&temp);
            return Err(format!(
                "Созданная NVRAM не распознаётся virt-fw-vars: {}",
                String::from_utf8_lossy(&result.stderr).trim()
            ));
        }
        Err(error) => {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
    }
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))
        .map_err(|error| error.to_string())?;
    // hard_link не заменяет существующий destination, даже при гонке.
    let linked = fs::hard_link(&temp, &destination)
        .map_err(|error| format!("Не удалось сохранить NVRAM без перезаписи: {error}"));
    let _ = fs::remove_file(&temp);
    linked?;
    Ok((code, destination))
}

/// Сериализует пути носителей для сохранения вместе с ВМ.
fn media_json(media: &WindowsMedia) -> Value {
    json!({
        "disk": media.disk.to_string_lossy(),
        "installer_iso": media.installer_iso.to_string_lossy(),
        "ovmf_code": media.ovmf_code.to_string_lossy(),
        "ovmf_vars": media.ovmf_vars.to_string_lossy()
    })
}

/// Возвращает запись в формате, совместимом с прежним machines.json.
fn saved_json(saved: &SavedVm) -> Value {
    let mut result = vm_json(&saved.config);
    if let Some(media) = &saved.media {
        result["media"] = media_json(media);
    }
    result["video"] = json!(saved.video.as_str());
    result["tpm2_enabled"] = json!(saved.tpm2_enabled);
    result["secure_boot_enabled"] = json!(saved.secure_boot_enabled);
    if let Some(identity) = &saved.hardware_identity {
        result["hardware_identity"] = json!({
            "uuid": identity.uuid, "serial": identity.serial, "mac": identity.mac
        });
    }
    if let Some(alternate) = &saved.alternate_firmware_media {
        result["alternate_firmware_media"] = media_json(alternate);
    }
    result
}

/// Реестр ВМ с атомарным сохранением конфигураций.
struct Store {
    path: PathBuf,
    machines: BTreeMap<String, SavedVm>,
    supervisor: Supervisor,
}

impl Store {
    /// Загружает реестр, проверяя каждую сохранённую запись.
    fn open(path: PathBuf) -> Result<Self, String> {
        let mut store = Self {
            path,
            machines: BTreeMap::new(),
            supervisor: Supervisor::default(),
        };
        if store.path.exists() {
            let bytes = fs::read(&store.path).map_err(|e| e.to_string())?;
            let document: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            let records = document
                .as_array()
                .ok_or("формат хранилища должен быть массивом")?;
            for entry in records {
                let vm = parse_vm(entry)?;
                let media = if entry.get("media").is_some() {
                    Some(parse_media(&entry["media"])?)
                } else {
                    None
                };
                let video = match entry.get("video") {
                    None => velox_qemu::WindowsVideo::Std,
                    Some(value) => value
                        .as_str()
                        .and_then(velox_qemu::WindowsVideo::parse)
                        .ok_or("неверная модель видео в хранилище")?,
                };
                let tpm2_enabled = entry["tpm2_enabled"].as_bool().unwrap_or(false);
                let secure_boot_enabled = entry["secure_boot_enabled"].as_bool().unwrap_or(false);
                let hardware_identity = parse_hardware_identity(&entry["hardware_identity"])?;
                let alternate_firmware_media = entry
                    .get("alternate_firmware_media")
                    .map(parse_media)
                    .transpose()?;
                if store
                    .machines
                    .insert(
                        vm.id.0.clone(),
                        SavedVm {
                            config: vm,
                            video,
                            media,
                            tpm2_enabled,
                            secure_boot_enabled,
                            alternate_firmware_media,
                            hardware_identity,
                        },
                    )
                    .is_some()
                {
                    return Err("найден повторный ID в хранилище".into());
                }
            }
        }
        Ok(store)
    }

    /// Сохраняет полный снимок без перезаписи исходного файла до rename.
    fn persist(&self) -> io::Result<()> {
        let values: Vec<Value> = self.machines.values().map(saved_json).collect();
        let data = serde_json::to_vec_pretty(&values).map_err(io::Error::other)?;
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| {
            file.write_all(&data)?;
            file.sync_all()?;
            fs::rename(&tmp, &self.path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// Применяет одну команду к реестру с сохранением перед подтверждением.
    fn handle(&mut self, request: &Value) -> Value {
        match request["command"].as_str() {
            Some("ping") => json!({"ok": true, "version": 1}),
            Some("list") => {
                let values: Vec<Value> = self.machines.values().map(saved_json).collect();
                json!({"ok": true, "machines": values})
            }
            Some("create") => match parse_vm(&request["machine"]) {
                Ok(vm) => {
                    let id = vm.id.0.clone();
                    if self.machines.contains_key(&id) {
                        return json!({"ok": false, "error": "VM с таким ID уже существует"});
                    }
                    let identity = match new_hardware_identity() {
                        Ok(identity) => identity,
                        Err(error) => return json!({"ok": false, "error": error}),
                    };
                    self.machines.insert(
                        id.clone(),
                        SavedVm {
                            config: vm,
                            video: velox_qemu::WindowsVideo::Std,
                            media: None,
                            tpm2_enabled: false,
                            secure_boot_enabled: false,
                            alternate_firmware_media: None,
                            hardware_identity: Some(identity),
                        },
                    );
                    if let Err(error) = self.persist() {
                        self.machines.remove(&id);
                        return json!({"ok": false, "error": error.to_string()});
                    }
                    json!({"ok": true, "id": id})
                }
                Err(error) => json!({"ok": false, "error": error}),
            },
            Some("hardware-audit") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(vm) = self.machines.get(id) else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                match &vm.hardware_identity {
                    Some(identity) => json!({
                        "ok": true, "mode": "persistent",
                        "uuid": identity.uuid, "serial": identity.serial, "mac": identity.mac,
                        "note": "Назначены в Velox; фактическое оборудование запущенной ВМ может отличаться до её перезапуска"
                    }),
                    None => json!({
                        "ok": true, "mode": "legacy-defaults",
                        "note": "Для старой ВМ Velox не задавал -uuid, SMBIOS serial и MAC. QEMU выбирал значения по умолчанию. Они не доказывают Autopilot-регистрацию."
                    }),
                }
            }
            Some("hardware-enroll") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(vm) = self.machines.get(id) else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                if vm.hardware_identity.is_some() {
                    return json!({"ok": false, "error": "аппаратные ID уже назначены; смена запрещена"});
                }
                if self.supervisor.status(id).as_deref() != Ok("stopped") {
                    return json!({"ok": false, "error": "сначала штатно выключи ВМ"});
                }
                let identity = match new_hardware_identity() {
                    Ok(value) => value,
                    Err(error) => return json!({"ok": false, "error": error}),
                };
                if let Some(saved) = self.machines.get_mut(id) {
                    saved.hardware_identity = Some(identity.clone());
                }
                if let Err(error) = self.persist() {
                    if let Some(saved) = self.machines.get_mut(id) {
                        saved.hardware_identity = None;
                    }
                    return json!({"ok": false, "error": error.to_string()});
                }
                json!({"ok": true, "hardware_identity": {
                    "uuid": identity.uuid, "serial": identity.serial, "mac": identity.mac
                }})
            }
            Some("video-set") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(video) = request["video"]
                    .as_str()
                    .and_then(velox_qemu::WindowsVideo::parse)
                else {
                    return json!({"ok": false, "error": "video должен быть std или virtio"});
                };
                let Some(saved) = self.machines.get(id) else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                if saved.config.guest != GuestOs::Windows {
                    return json!({"ok": false, "error": "поддерживается только Windows"});
                }
                if self.supervisor.status(id).as_deref() != Ok("stopped") {
                    return json!({"ok": false, "error": "сначала штатно выключи ВМ"});
                }
                let previous = saved.video;
                if let Some(saved) = self.machines.get_mut(id) {
                    saved.video = video;
                }
                if let Err(error) = self.persist() {
                    if let Some(saved) = self.machines.get_mut(id) {
                        saved.video = previous;
                    }
                    return json!({"ok": false, "error": error.to_string()});
                }
                json!({"ok": true, "id": id, "video": video.as_str()})
            }
            Some("update") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(saved) = self.machines.get(id) else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                if self.supervisor.status(id).as_deref() != Ok("stopped") {
                    return json!({"ok": false, "error": "нельзя изменять работающую ВМ"});
                }
                // ID и тип гостя не меняются: это предотвращает смену идентичности
                // существующей ВМ и сохраняет привязанные носители.
                let mut next = saved.config.clone();
                let Some(vcpus) = request["vcpus"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                else {
                    return json!({"ok": false, "error": "неверное количество vCPU"});
                };
                let Some(memory_mib) = request["memory_mib"].as_u64() else {
                    return json!({"ok": false, "error": "неверный размер RAM"});
                };
                next.vcpus = vcpus;
                next.memory_mib = memory_mib;
                if next.guest == GuestOs::Windows
                    && (next.vcpus > 32 || !(4096..=65536).contains(&next.memory_mib))
                {
                    return json!({"ok": false, "error": "Windows: 1–32 vCPU и 4096–65536 МиБ RAM"});
                }
                if let Err(errors) = validate(&next) {
                    return json!({"ok": false, "error": format!("ошибки конфигурации: {errors:?}")});
                }
                let previous = self
                    .machines
                    .get_mut(id)
                    .map(|vm| std::mem::replace(&mut vm.config, next));
                if let Err(error) = self.persist() {
                    if let (Some(vm), Some(old)) = (self.machines.get_mut(id), previous) {
                        vm.config = old;
                    }
                    return json!({"ok": false, "error": error.to_string()});
                }
                json!({"ok": true, "id": id})
            }
            Some("delete") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                if !self.machines.contains_key(id) {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                }
                // Проверяем действительное состояние через QMP, а не только
                // наличие записи в supervisor: завершённый процесс допустимо удалить.
                match self.supervisor.status(id) {
                    Ok(status) if status == "stopped" => {}
                    Ok(_) => {
                        return json!({
                            "ok": false, "error": "сначала полностью выключи ВМ"
                        });
                    }
                    Err(error) => return json!({"ok": false, "error": error}),
                }
                let Some(previous) = self.machines.remove(id) else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                if let Err(error) = self.persist() {
                    self.machines.insert(id.to_owned(), previous);
                    return json!({"ok": false, "error": error.to_string()});
                }
                // Удаляется только запись в machines.json. ISO, QCOW2 и OVMF
                // остаются на диске пользователя во избежание потери данных.
                json!({"ok": true, "id": id, "files_preserved": true})
            }
            Some("security-set") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(enabled) = request["tpm2_enabled"].as_bool() else {
                    return json!({"ok": false, "error": "требуется tpm2_enabled: true или false"});
                };
                let Some(vm) = self.machines.get(id) else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                if vm.config.guest != GuestOs::Windows {
                    return json!({"ok": false, "error": "TPM доступен только для Windows"});
                }
                if self.supervisor.status(id).as_deref() != Ok("stopped") {
                    return json!({"ok": false, "error": "изменять TPM можно только у выключенной ВМ"});
                }
                let previous = vm.tpm2_enabled;
                if let Some(vm) = self.machines.get_mut(id) {
                    vm.tpm2_enabled = enabled;
                }
                if let Err(error) = self.persist() {
                    if let Some(vm) = self.machines.get_mut(id) {
                        vm.tpm2_enabled = previous;
                    }
                    return json!({"ok": false, "error": error.to_string()});
                }
                json!({"ok": true, "tpm2_enabled": enabled})
            }
            Some("secure-boot-disable") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                if !self.machines.contains_key(id) {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                }
                if self.supervisor.status(id).as_deref() != Ok("stopped") {
                    return json!({"ok": false, "error": "выключи ВМ перед настройкой Secure Boot"});
                }
                if !self.machines[id].secure_boot_enabled {
                    return json!({"ok": true, "secure_boot_enabled": false});
                }
                let previous = self.machines[id].clone();
                let Some(original) = previous.alternate_firmware_media.clone() else {
                    return json!({
                        "ok": false,
                        "error": "нет сохранённой исходной UEFI-прошивки, переключение отменено"
                    });
                };
                if let Err(error) = validate_media_files(&original) {
                    return json!({"ok": false, "error": error});
                }
                if let Some(vm) = self.machines.get_mut(id) {
                    vm.alternate_firmware_media = vm.media.replace(original);
                    vm.secure_boot_enabled = false;
                }
                if let Err(error) = self.persist() {
                    self.machines.insert(id.to_owned(), previous);
                    return json!({"ok": false, "error": error.to_string()});
                }
                // Исходная прошивка восстановлена. NVRAM с ключами не удалена.
                json!({"ok": true, "secure_boot_enabled": false})
            }
            Some("secure-boot-prepare") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(vm) = self.machines.get(id) else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                if vm.config.guest != GuestOs::Windows {
                    return json!({"ok": false, "error": "Secure Boot доступен только Windows"});
                }
                if vm.secure_boot_enabled {
                    return json!({"ok": false, "error": "Secure Boot уже настроен"});
                }
                if self.supervisor.status(id).as_deref() != Ok("stopped") {
                    return json!({"ok": false, "error": "выключи ВМ перед настройкой Secure Boot"});
                }
                let Some(current_media) = self.machines[id].media.clone() else {
                    return json!({"ok": false, "error": "сначала подключи носители Windows"});
                };
                if let Err(error) = validate_media_files(&current_media) {
                    return json!({"ok": false, "error": error});
                }
                // При повторном включении используем сохранённую безопасную
                // прошивку и её NVRAM, не теряя прежнее состояние UEFI.
                if let Some(prepared) = self.machines[id].alternate_firmware_media.clone() {
                    if let Err(error) = validate_media_files(&prepared) {
                        return json!({"ok": false, "error": error});
                    }
                    if !prepared.ovmf_code.to_string_lossy().contains("secboot") {
                        return json!({"ok": false, "error": "резервная OVMF_CODE не поддерживает Secure Boot"});
                    }
                    let previous = self.machines[id].clone();
                    if let Some(vm) = self.machines.get_mut(id) {
                        vm.alternate_firmware_media = vm.media.replace(prepared);
                        vm.secure_boot_enabled = true;
                    }
                    if let Err(error) = self.persist() {
                        self.machines.insert(id.to_owned(), previous);
                        return json!({"ok": false, "error": error.to_string()});
                    }
                    return json!({"ok": true, "secure_boot_enabled": true, "reused": true});
                }
                let (new_code, new_vars) =
                    match prepare_secure_boot_nvram(&self.path, id, &current_media) {
                        Ok(paths) => paths,
                        Err(error) => return json!({"ok": false, "error": error}),
                    };
                // Файлы созданы, но ещё не используются до атомарной записи реестра.
                let previous = self.machines[id].clone();
                if let Some(vm) = self.machines.get_mut(id) {
                    if let Some(media) = vm.media.as_mut() {
                        media.ovmf_code = new_code.clone();
                        media.ovmf_vars = new_vars.clone();
                    }
                    vm.secure_boot_enabled = true;
                    vm.alternate_firmware_media = Some(current_media);
                }
                if let Err(error) = self.persist() {
                    self.machines.insert(id.to_owned(), previous);
                    // Удаляем только созданный нами и ещё не используемый varstore.
                    let _ = fs::remove_file(&new_vars);
                    return json!({"ok": false, "error": error.to_string()});
                }
                json!({
                    "ok": true,
                    "secure_boot_enabled": true,
                    "ovmf_code": new_code.to_string_lossy(),
                    "ovmf_vars": new_vars.to_string_lossy(),
                    "previous_vars_preserved": true
                })
            }
            Some("windows-preflight") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(vm) = self.machines.get(id) else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                let mut errors = Vec::<String>::new();
                let mut warnings = Vec::<String>::new();
                if vm.config.vcpus < 2 || vm.config.memory_mib < 4096 {
                    errors.push("Windows 11: требуется не менее 2 vCPU и 4 ГиБ RAM".into());
                }
                if let Some(media) = &vm.media {
                    if let Err(error) = validate_media_files(media) {
                        errors.push(error);
                    }
                    if vm.secure_boot_enabled {
                        if !media.ovmf_code.to_string_lossy().contains("secboot") {
                            errors.push("Secure Boot включён, но OVMF_CODE не secboot".into());
                        }
                        warnings.push("Secure Boot настроен с ключами Microsoft; проверка внутри Windows ещё требуется".into());
                    } else {
                        warnings.push(
                            "Secure Boot выключен; доверенные ключи для Windows не подготовлены"
                                .into(),
                        );
                    }
                } else {
                    errors.push("Не подключены QCOW2, OVMF_CODE и OVMF_VARS".into());
                }
                if !Path::new("/dev/kvm").exists() {
                    errors.push("Хост не предоставляет /dev/kvm".into());
                }
                if !vm.tpm2_enabled {
                    warnings.push("TPM 2.0 отключён для этой ВМ".into());
                } else if std::process::Command::new("swtpm")
                    .arg("--version")
                    .output()
                    .is_err()
                {
                    errors.push("TPM включён, но swtpm не найден в PATH".into());
                }
                json!({
                    "ok": true,
                    "ready_for_test": errors.is_empty(),
                    "errors": errors,
                    "warnings": warnings,
                    "tpm2_enabled": vm.tpm2_enabled,
                    "secure_boot_verified": false,
                    "secure_boot_enabled": vm.secure_boot_enabled
                })
            }
            Some("media-provision") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(saved) = self.machines.get(id) else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                if saved.config.guest != GuestOs::Windows {
                    return json!({"ok": false, "error": "подготовка носителей доступна только Windows"});
                }
                if self.supervisor.status(id).as_deref() != Ok("stopped") {
                    return json!({"ok": false, "error": "сначала полностью выключи ВМ"});
                }
                let Some(size_gib) = request["size_gib"]
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok())
                else {
                    return json!({"ok": false, "error": "неверный размер диска"});
                };
                if !(64..=2048).contains(&size_gib) {
                    return json!({"ok": false, "error": "размер Windows-диска: 64–2048 ГиБ"});
                }
                let Some(template) = request["vars_template"].as_str() else {
                    return json!({"ok": false, "error": "не выбран шаблон OVMF_VARS"});
                };
                let template = Path::new(template);
                if !template.is_absolute()
                    || !fs::metadata(template).is_ok_and(|meta| meta.is_file())
                {
                    return json!({"ok": false, "error": "шаблон OVMF_VARS не существует"});
                }
                // Реестр допускает более свободные ID, но в файловых путях
                // нельзя использовать "..", "/", Unicode-разделители и т.п.
                if id.is_empty()
                    || id.len() > 64
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                {
                    return json!({"ok": false, "error": "ID непригоден для имени каталога ВМ"});
                }
                // Создаём носители исключительно под приватным state-dir Velox.
                let Some(parent) = self.path.parent() else {
                    return json!({"ok": false, "error": "нет каталога состояния Velox"});
                };
                let root = parent.join("vms");
                if let Err(error) = private_dir(&root) {
                    return json!({"ok": false, "error": error.to_string()});
                }
                let destination = root.join(id);
                if let Err(error) = private_dir(&destination) {
                    return json!({"ok": false, "error": error.to_string()});
                }
                let disk = destination.join("system.qcow2");
                let vars = destination.join("OVMF_VARS.fd");
                if fs::symlink_metadata(&disk).is_ok() || fs::symlink_metadata(&vars).is_ok() {
                    return json!({
                        "ok": false,
                        "error": "носители этой ВМ уже существуют; перезапись запрещена"
                    });
                }
                // Никогда не копируем шаблон VARS поверх уже существующего файла
                // и не удаляем пользовательские файлы при сбое QEMU.
                if let Err(error) = initialize_uefi_vars(template, &vars) {
                    return json!({"ok": false, "error": format!("ошибка UEFI VARS: {error}")});
                }
                if let Err(error) = create_qcow2(Path::new("qemu-img"), &disk, size_gib) {
                    let _ = fs::remove_file(&vars);
                    return json!({"ok": false, "error": format!("ошибка QCOW2: {error}")});
                }
                // Привязка носителей — отдельное подтверждаемое действие:
                // существующая конфигурация и чужие ISO/диски не изменяются.
                json!({
                    "ok": true, "disk": disk.to_string_lossy(),
                    "ovmf_vars": vars.to_string_lossy(),
                    "size_gib": size_gib
                })
            }
            Some("media-iso-set") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(raw) = request["iso"].as_str() else {
                    return json!({"ok": false, "error": "требуется путь ISO или пустая строка"});
                };
                let iso = PathBuf::from(raw);
                if !raw.is_empty()
                    && (!iso.is_absolute()
                        || raw.contains(['\0', '\n', '\r'])
                        || !fs::metadata(&iso).is_ok_and(|meta| meta.is_file()))
                {
                    return json!({"ok": false, "error": "ISO должен быть существующим абсолютным путём"});
                }
                let Some(previous) = self.machines.get(id).cloned() else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                if previous.config.guest != GuestOs::Windows || previous.media.is_none() {
                    return json!({"ok": false, "error": "сначала настрой диск и UEFI Windows"});
                }
                if self.supervisor.status(id).as_deref() != Ok("stopped") {
                    return json!({"ok": false, "error": "выключи ВМ перед сменой ISO"});
                }
                if let Some(vm) = self.machines.get_mut(id) {
                    if let Some(media) = &mut vm.media {
                        media.installer_iso = iso.clone();
                    }
                    // При последующем переключении Secure Boot не возвращаем старый ISO.
                    if let Some(alternate) = &mut vm.alternate_firmware_media {
                        alternate.installer_iso = iso;
                    }
                }
                if let Err(error) = self.persist() {
                    self.machines.insert(id.to_owned(), previous);
                    return json!({"ok": false, "error": error.to_string()});
                }
                json!({"ok": true, "id": id})
            }
            Some("media-set") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let media = match parse_media(&request["media"]) {
                    Ok(media) => media,
                    Err(error) => return json!({"ok": false, "error": error}),
                };
                if !self.machines.contains_key(id) {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                }
                if self.supervisor.status(id).as_deref() != Ok("stopped") {
                    return json!({"ok": false, "error": "нельзя менять носители работающей ВМ"});
                }
                if self.machines[id].config.guest != GuestOs::Windows {
                    return json!({"ok": false, "error": "этот профиль поддерживает только Windows"});
                }
                if let Err(error) = validate_media_files(&media) {
                    return json!({"ok": false, "error": error});
                }
                if self.machines[id].secure_boot_enabled {
                    return json!({
                        "ok": false,
                        "error": "перед сменой носителей Secure Boot сначала отключи в настройках"
                    });
                }
                // Предотвращаем совместное использование одного записываемого
                // диска или NVRAM разными ВМ внутри реестра.
                for (other_id, saved) in &self.machines {
                    if other_id == id {
                        continue;
                    }
                    if let Some(other) = &saved.media
                        && (other.disk == media.disk || other.ovmf_vars == media.ovmf_vars)
                    {
                        return json!({"ok": false, "error": "диск или UEFI VARS уже назначен другой ВМ"});
                    }
                }
                let previous = self.machines[id].clone();
                if let Some(vm) = self.machines.get_mut(id) {
                    let changed = vm.media.as_ref().is_none_or(|old| {
                        old.disk != media.disk
                            || old.installer_iso != media.installer_iso
                            || old.ovmf_code != media.ovmf_code
                            || old.ovmf_vars != media.ovmf_vars
                    });
                    vm.media = Some(media);
                    if changed {
                        // Альтернативная UEFI-пара уже относится к прежней
                        // конфигурации и не должна подменять новый диск/ISO.
                        vm.alternate_firmware_media = None;
                    }
                }
                if let Err(error) = self.persist() {
                    self.machines.insert(id.to_owned(), previous);
                    return json!({"ok": false, "error": error.to_string()});
                }
                json!({"ok": true, "id": id})
            }
            Some("vm-side-mouse") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                if !self.machines.contains_key(id) {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                }
                let forward = match request["button"].as_str() {
                    Some("back") => false,
                    Some("forward") => true,
                    _ => return json!({"ok": false, "error": "неизвестная боковая кнопка"}),
                };
                let Some(down) = request["down"].as_bool() else {
                    return json!({"ok": false, "error": "не указано состояние кнопки"});
                };
                match self.supervisor.side_mouse_button(id, forward, down) {
                    Ok(()) => json!({"ok": true}),
                    Err(error) => json!({"ok": false, "error": error}),
                }
            }
            Some("vm-clipboard") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(owner) = request["owner"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                else {
                    return json!({"ok": false, "error": "invalid clipboard owner"});
                };
                let Some(enabled) = request["enabled"].as_bool() else {
                    return json!({"ok": false, "error": "invalid clipboard enable flag"});
                };
                let text = if request["text"].is_null() {
                    None
                } else if let Some(text) = request["text"]
                    .as_str()
                    .filter(|s| velox_protocol::clipboard::valid(s))
                {
                    Some(text.to_owned())
                } else {
                    return json!({"ok": false, "error": "invalid clipboard text"});
                };
                match self.supervisor.clipboard(id, owner, enabled, text) {
                    Ok(text) => json!({"ok": true, "text": text}),
                    Err(error) => json!({"ok": false, "error": error}),
                }
            }
            Some("vm-display-request" | "vm-display-status") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                if request["command"] == "vm-display-status" {
                    let Some(serial) = request["serial"]
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                    else {
                        return json!({"ok": false, "error": "invalid display serial"});
                    };
                    return match self.supervisor.display_status(id, serial) {
                        Ok(value) => json!({"ok": true, "display": value}),
                        Err(error) => json!({"ok": false, "error": error}),
                    };
                }
                let width = request["width"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok());
                let height = request["height"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok());
                let (Some(width), Some(height), Some(nearest)) =
                    (width, height, request["nearest"].as_bool())
                else {
                    return json!({"ok": false, "error": "invalid display request"});
                };
                match self.supervisor.request_display(id, width, height, nearest) {
                    Ok(serial) => json!({"ok": true, "serial": serial}),
                    Err(error) => json!({"ok": false, "error": error}),
                }
            }
            Some("vm-layout-set") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(target) = request["hkl"]
                    .as_str()
                    .and_then(|v| u64::from_str_radix(v, 16).ok())
                    .filter(|v| *v != 0)
                else {
                    return json!({"ok": false, "error": "invalid HKL"});
                };
                match self.supervisor.request_layout(id, target) {
                    Ok(()) => json!({"ok": true, "status": "queued"}),
                    Err(error) => json!({"ok": false, "error": error}),
                }
            }
            Some("vm-guest-status") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                if !self.machines.contains_key(id) {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                }
                json!({"ok": true, "id": id, "guest": self.supervisor.guest_status(id)})
            }
            Some("vm-native-viewer") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                if !self.machines.contains_key(id) {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                }
                match self.supervisor.native_viewer_socket(id) {
                    Ok(socket) => json!({
                        "ok": true,
                        "id": id,
                        "protocol": "rfb+unix",
                        "socket": socket
                    }),
                    Err(error) => json!({"ok": false, "error": error}),
                }
            }
            Some("vm-viewer") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                if !self.machines.contains_key(id) {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                }
                match self.supervisor.viewer_socket(id) {
                    Ok(socket) => json!({
                        "ok": true,
                        "id": id,
                        "protocol": "spice+unix",
                        "socket": socket
                    }),
                    Err(error) => json!({"ok": false, "error": error}),
                }
            }
            Some(
                "vm-start" | "vm-status" | "vm-pause" | "vm-resume" | "vm-shutdown"
                | "vm-force-stop",
            ) => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID"});
                };
                let Some(saved) = self.machines.get(id) else {
                    return json!({"ok": false, "error": "ВМ не найдена"});
                };
                let result = match request["command"].as_str() {
                    Some("vm-start") => {
                        if saved.config.guest != GuestOs::Windows {
                            Err("в этом этапе поддерживается только Windows".into())
                        } else if let Some(media) = &saved.media {
                            let state = self
                                .path
                                .parent()
                                .ok_or_else(|| "нет каталога состояния Velox".to_owned())
                                .map(|path| path.to_path_buf());
                            state
                                .and_then(|state| {
                                    self.supervisor.start_windows(
                                        &saved.config,
                                        media,
                                        WindowsLaunchOptions {
                                            tpm2_enabled: saved.tpm2_enabled,
                                            secure_boot_enabled: saved.secure_boot_enabled,
                                            identity: saved.hardware_identity.as_ref(),
                                            video: saved.video,
                                        },
                                        &state,
                                    )
                                })
                                .map(|()| "prelaunch".into())
                        } else {
                            Err("сначала настрой носители через vm-media-set".into())
                        }
                    }
                    Some("vm-status") => self.supervisor.status(id),
                    Some("vm-pause") => self.supervisor.set_windows_paused(id, true),
                    Some("vm-resume") => self.supervisor.set_windows_paused(id, false),
                    Some("vm-shutdown") => self
                        .supervisor
                        .request_windows_shutdown(id)
                        .map(|()| "shutdown-requested".into()),
                    Some("vm-force-stop") => self
                        .supervisor
                        .force_stop_windows(id)
                        .map(|()| "stopped".into()),
                    _ => unreachable!(),
                };
                match result {
                    Ok(status) => json!({"ok": true, "id": id, "status": status}),
                    Err(error) => json!({"ok": false, "error": error}),
                }
            }
            Some("smoke-start" | "smoke-status" | "smoke-stop") => {
                let Some(id) = request["id"].as_str() else {
                    return json!({"ok": false, "error": "не указан ID виртуальной машины"});
                };
                if !self.machines.contains_key(id) {
                    return json!({"ok": false, "error": "виртуальная машина не зарегистрирована"});
                }
                let result = match request["command"].as_str() {
                    Some("smoke-start") => {
                        self.supervisor.start_smoke(id).map(|()| "prelaunch".into())
                    }
                    Some("smoke-status") => self.supervisor.status(id),
                    Some("smoke-stop") => self.supervisor.stop_smoke(id).map(|()| "stopped".into()),
                    _ => unreachable!(),
                };
                match result {
                    Ok(status) => json!({"ok": true, "id": id, "status": status}),
                    Err(error) => json!({"ok": false, "error": error}),
                }
            }
            _ => json!({"ok": false, "error": "неизвестная команда"}),
        }
    }
}

/// Обрабатывает единственный ограниченный по размеру запрос на соединение.
fn serve_client(stream: UnixStream, store: &mut Store) -> io::Result<()> {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream);
    let mut bytes = Vec::new();
    let size = reader
        .by_ref()
        .take(MAX_REQUEST + 1)
        .read_until(b'\n', &mut bytes)?;
    let response = if size == 0 || size as u64 > MAX_REQUEST || bytes.last() != Some(&b'\n') {
        json!({"ok": false, "error": "некорректный размер запроса"})
    } else {
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(request) => store.handle(&request),
            Err(error) => json!({"ok": false, "error": error.to_string()}),
        }
    };
    serde_json::to_writer(reader.get_mut(), &response).map_err(io::Error::other)?;
    reader.get_mut().write_all(b"\n")?;
    reader.get_mut().flush()
}

/// Удаляет сокет, принадлежащий завершившемуся демону.
struct SocketGuard(PathBuf);
impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Запускает локальный сервис управления конфигурациями.
fn run() -> Result<(), String> {
    let runtime = runtime_dir().map_err(|e| e.to_string())?;
    let state = state_dir().map_err(|e| e.to_string())?;
    private_dir(&runtime).map_err(|e| e.to_string())?;
    private_dir(&state).map_err(|e| e.to_string())?;
    let mut store = Store::open(state.join("machines.json"))?;
    let socket = runtime.join("daemon.sock");
    // Не удаляем чужой или устаревший сокет без проверки владельца.
    let listener = UnixListener::bind(&socket).map_err(|e| e.to_string())?;
    let _guard = SocketGuard(socket.clone());
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    println!("Velox daemon: {}", socket.display());
    for accepted in listener.incoming() {
        match accepted {
            Ok(stream) => {
                if let Err(error) = serve_client(stream, &mut store) {
                    eprintln!("IPC: {error}");
                }
            }
            Err(error) => eprintln!("accept: {error}"),
        }
    }
    Ok(())
}

/// Выводит результат запуска демона в код завершения.
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("velox-daemon: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_path() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("velox-store-{}-{stamp}", std::process::id()))
    }

    #[test]
    fn secure_boot_disable_restores_original_firmware_and_reenable_reuses_vars() {
        let path = test_path();
        let folder = test_path();
        fs::create_dir(&folder).unwrap();
        let files = [
            "disk.qcow2",
            "win.iso",
            "OVMF_CODE.4m.fd",
            "OVMF_VARS.4m.fd",
            "OVMF_CODE.secboot.4m.fd",
            "OVMF_VARS.secboot.fd",
        ];
        for file in files {
            fs::write(folder.join(file), b"test").unwrap();
        }
        let original = WindowsMedia {
            disk: folder.join("disk.qcow2"),
            installer_iso: folder.join("win.iso"),
            ovmf_code: folder.join("OVMF_CODE.4m.fd"),
            ovmf_vars: folder.join("OVMF_VARS.4m.fd"),
        };
        let prepared = WindowsMedia {
            ovmf_code: folder.join("OVMF_CODE.secboot.4m.fd"),
            ovmf_vars: folder.join("OVMF_VARS.secboot.fd"),
            ..original.clone()
        };
        let mut store = Store::open(path.clone()).unwrap();
        store.handle(&json!({"command": "create", "machine": {
            "id": "test", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 8192
        }}));
        {
            let vm = store.machines.get_mut("test").unwrap();
            vm.media = Some(prepared.clone());
            vm.alternate_firmware_media = Some(original.clone());
            vm.secure_boot_enabled = true;
        }
        store.persist().unwrap();
        let disabled = store.handle(&json!({"command": "secure-boot-disable", "id": "test"}));
        assert_eq!(disabled["ok"], true);
        let reopened = Store::open(path.clone()).unwrap();
        assert!(!reopened.machines["test"].secure_boot_enabled);
        assert_eq!(
            reopened.machines["test"].media.as_ref().unwrap().ovmf_vars,
            original.ovmf_vars
        );
        let enabled = store.handle(&json!({"command": "secure-boot-prepare", "id": "test"}));
        assert_eq!(enabled["ok"], true);
        assert_eq!(enabled["reused"], true);
        let reopened = Store::open(path.clone()).unwrap();
        assert!(reopened.machines["test"].secure_boot_enabled);
        assert_eq!(
            reopened.machines["test"].media.as_ref().unwrap().ovmf_vars,
            prepared.ovmf_vars
        );
        fs::remove_dir_all(folder).unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn accepts_arch_ovmf_vars_528_kib_and_rejects_truncation() {
        let root = test_path();
        fs::create_dir(&root).unwrap();
        let template = root.join("OVMF_VARS.4m.fd");
        let generated = root.join("OVMF_VARS.secboot.fd");
        // 4 MiB firmware uses a 528 KiB variable-store file on Arch.
        fs::write(&template, vec![0xFF; 540_672]).unwrap();
        fs::write(&generated, vec![0xFF; 540_672]).unwrap();
        assert!(check_nvram_size(&template, &generated).is_ok());
        fs::write(&generated, vec![0xFF; 128 * 1024]).unwrap();
        let failure = check_nvram_size(&template, &generated).unwrap_err();
        assert!(failure.contains("540672"));
        assert!(failure.contains("131072"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_empty_nvram_template() {
        let root = test_path();
        fs::create_dir(&root).unwrap();
        let template = root.join("template.fd");
        let output = root.join("generated.fd");
        fs::write(&template, []).unwrap();
        fs::write(&output, []).unwrap();
        assert!(check_nvram_size(&template, &output).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn secure_boot_prepare_requires_connected_media() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "test", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 8192
        });
        store.handle(&json!({"command": "create", "machine": machine}));
        let result = store.handle(&json!({"command": "secure-boot-prepare", "id": "test"}));
        assert_eq!(result["ok"], false);
        assert!(!store.machines["test"].secure_boot_enabled);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn secure_boot_setting_is_backward_compatible() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "test", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 8192
        });
        store.handle(&json!({"command": "create", "machine": machine}));
        assert!(!Store::open(path.clone()).unwrap().machines["test"].secure_boot_enabled);
        let result = store.handle(&json!({"command": "secure-boot-disable", "id": "test"}));
        assert_eq!(result["ok"], true);
        assert!(!Store::open(path.clone()).unwrap().machines["test"].secure_boot_enabled);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn new_machine_has_stable_hardware_ids_after_reopen() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "test", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 8192
        });
        assert_eq!(
            store.handle(&json!({"command": "create", "machine": machine}))["ok"],
            true
        );
        let identity = store.machines["test"].hardware_identity.clone().unwrap();
        assert!(identity.valid());
        let reopened = Store::open(path.clone()).unwrap();
        assert_eq!(
            reopened.machines["test"].hardware_identity.as_ref(),
            Some(&identity)
        );
        let audit = reopened.machines["test"]
            .hardware_identity
            .as_ref()
            .unwrap();
        assert!(audit.mac.starts_with("02:"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_identity_is_opt_in_only_and_never_changes_while_running() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "test", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 8192
        });
        store.handle(&json!({"command": "create", "machine": machine}));
        store.machines.get_mut("test").unwrap().hardware_identity = None;
        store.persist().unwrap();
        assert_eq!(
            store.handle(&json!({"command": "hardware-audit", "id": "test"}))["mode"],
            "legacy-defaults"
        );
        let applied = store.handle(&json!({"command": "hardware-enroll", "id": "test"}));
        assert_eq!(applied["ok"], true);
        assert!(
            Store::open(path.clone()).unwrap().machines["test"]
                .hardware_identity
                .is_some()
        );
        assert_eq!(
            store.handle(&json!({"command": "hardware-enroll", "id": "test"}))["ok"],
            false
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn tpm_opt_in_persists_and_defaults_to_disabled() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "test", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 8192
        });
        assert_eq!(
            store.handle(&json!({"command": "create", "machine": machine}))["ok"],
            true
        );
        assert!(!store.machines["test"].tpm2_enabled);
        let set = store.handle(&json!({
            "command": "security-set", "id": "test", "tpm2_enabled": true
        }));
        assert_eq!(set["ok"], true);
        assert!(Store::open(path.clone()).unwrap().machines["test"].tpm2_enabled);
        let unset = store.handle(&json!({
            "command": "security-set", "id": "test", "tpm2_enabled": false
        }));
        assert_eq!(unset["ok"], true);
        assert!(!Store::open(path.clone()).unwrap().machines["test"].tpm2_enabled);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn preflight_reports_missing_media_without_modifying_configuration() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "test", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 8192
        });
        store.handle(&json!({"command": "create", "machine": machine}));
        let result = store.handle(&json!({"command": "windows-preflight", "id": "test"}));
        assert_eq!(result["ok"], true);
        assert_eq!(result["ready_for_test"], false);
        assert_eq!(result["secure_boot_verified"], false);
        assert!(store.machines["test"].media.is_none());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn provisioning_rejects_directory_traversal_in_id() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "../unsafe", "name": "Unsafe", "guest": "windows",
            "vcpus": 4, "memory_mib": 8192
        });
        store.handle(&json!({"command": "create", "machine": machine}));
        let template = test_path();
        fs::write(&template, b"firmware").unwrap();
        let result = store.handle(&json!({
            "command": "media-provision", "id": "../unsafe",
            "size_gib": 80, "vars_template": template
        }));
        assert_eq!(result["ok"], false);
        fs::remove_file(template).unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn provision_refuses_missing_template_and_too_small_disk() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "test", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 8192
        });
        store.handle(&json!({"command": "create", "machine": machine}));
        let missing = store.handle(&json!({
            "command": "media-provision", "id": "test",
            "size_gib": 80, "vars_template": "/tmp/velox-no-such-template.fd"
        }));
        assert_eq!(missing["ok"], false);
        let invalid = store.handle(&json!({
            "command": "media-provision", "id": "test",
            "size_gib": 8, "vars_template": "/tmp/velox-no-such-template.fd"
        }));
        assert_eq!(invalid["ok"], false);
        assert!(store.machines["test"].media.is_none());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn updates_stopped_machine_and_persists_resources() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "editable", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 6144
        });
        assert_eq!(
            store.handle(&json!({"command": "create", "machine": machine}))["ok"],
            true
        );
        let reply = store.handle(&json!({
            "command": "update", "id": "editable", "vcpus": 8, "memory_mib": 12288
        }));
        assert_eq!(reply["ok"], true);
        let saved = Store::open(path.clone()).unwrap();
        assert_eq!(saved.machines["editable"].config.vcpus, 8);
        assert_eq!(saved.machines["editable"].config.memory_mib, 12288);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_invalid_resource_update_without_changing_original() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "editable", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 6144
        });
        store.handle(&json!({"command": "create", "machine": machine}));
        for (cpu, ram) in [(0, 8192), (33, 8192), (4, 1024), (4, 65537)] {
            let response = store.handle(&json!({
                "command": "update", "id": "editable", "vcpus": cpu, "memory_mib": ram
            }));
            assert_eq!(response["ok"], false);
        }
        assert_eq!(store.machines["editable"].config.vcpus, 4);
        assert_eq!(store.machines["editable"].config.memory_mib, 6144);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn deletes_stopped_configuration_without_deleting_media() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "deletable", "name": "Windows",
            "guest": "windows", "vcpus": 4, "memory_mib": 6144
        });
        assert_eq!(
            store.handle(&json!({"command": "create", "machine": machine}))["ok"],
            true
        );
        let response = store.handle(&json!({"command": "delete", "id": "deletable"}));
        assert_eq!(response["ok"], true);
        assert_eq!(response["files_preserved"], true);
        assert!(Store::open(path.clone()).unwrap().machines.is_empty());
        assert_eq!(
            store.handle(&json!({"command": "delete", "id": "deletable"}))["ok"],
            false
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn refuses_delete_without_known_id() {
        let path = test_path();
        let mut store = Store::open(path).unwrap();
        assert_eq!(store.handle(&json!({"command": "delete"}))["ok"], false);
        assert_eq!(
            store.handle(&json!({"command": "delete", "id": "missing"}))["ok"],
            false
        );
    }

    #[test]
    fn creates_persists_and_reopens() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let answer = store.handle(&json!({
            "command": "create",
            "machine": {
                "id": "test", "name": "Windows",
                "guest": "windows", "vcpus": 4, "memory_mib": 6144
            }
        }));
        assert_eq!(answer["ok"], true);
        let duplicate = store.handle(&json!({
            "command": "create",
            "machine": {
                "id": "test", "name": "Windows",
                "guest": "windows", "vcpus": 4, "memory_mib": 6144
            }
        }));
        assert_eq!(duplicate["ok"], false);
        let reopened = Store::open(path.clone()).unwrap();
        assert_eq!(reopened.machines.len(), 1);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_smoke_commands_for_unknown_id() {
        let path = test_path();
        let mut store = Store::open(path).unwrap();
        for command in ["smoke-start", "smoke-status", "smoke-stop"] {
            let response = store.handle(&json!({"command": command, "id": "missing"}));
            assert_eq!(response["ok"], false);
        }
    }

    #[test]
    fn video_model_defaults_and_persists_with_rollback() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let created = store.handle(&json!({
            "command": "create",
            "machine": {
                "id": "test", "name": "Windows", "guest": "windows",
                "vcpus": 4, "memory_mib": 6144
            }
        }));
        assert_eq!(created["ok"], true);
        assert_eq!(saved_json(&store.machines["test"])["video"], "std");
        assert_eq!(
            store.handle(&json!({"command": "video-set", "id": "test", "video": "invalid"}))["ok"],
            false
        );
        assert_eq!(
            store.handle(&json!({"command": "video-set", "id": "test", "video": "virtio"}))["ok"],
            true
        );
        let mut store = Store::open(path.clone()).unwrap();
        assert_eq!(saved_json(&store.machines["test"])["video"], "virtio");
        assert_eq!(
            store.handle(&json!({"command": "video-set", "id": "test", "video": "std"}))["ok"],
            true
        );
        assert_eq!(
            saved_json(&Store::open(path.clone()).unwrap().machines["test"])["video"],
            "std"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn new_registered_vm_reports_stopped() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let result = store.handle(&json!({
            "command": "create",
            "machine": {
                "id": "vm1", "name": "Windows",
                "guest": "windows", "vcpus": 4, "memory_mib": 6144
            }
        }));
        assert_eq!(result["ok"], true);
        let response = store.handle(&json!({"command": "smoke-status", "id": "vm1"}));
        assert_eq!(response["ok"], true);
        assert_eq!(response["status"], "stopped");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn media_is_backward_compatible_and_persistent() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let folder = test_path();
        fs::create_dir(&folder).unwrap();
        let disk = folder.join("disk.qcow2");
        let iso = folder.join("install.iso");
        let code = folder.join("code.fd");
        let vars = folder.join("vars.fd");
        for file in [&disk, &iso, &code, &vars] {
            fs::write(file, b"example").unwrap();
        }
        let machine = json!({
            "id": "test", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 6144
        });
        assert_eq!(
            store.handle(&json!({"command": "create", "machine": machine}))["ok"],
            true
        );
        let media = json!({
            "disk": disk, "installer_iso": iso, "ovmf_code": code, "ovmf_vars": vars
        });
        let response = store.handle(&json!({
            "command": "media-set", "id": "test", "media": media
        }));
        assert_eq!(response["ok"], true);
        let reopened = Store::open(path.clone()).unwrap();
        assert_eq!(reopened.machines["test"].media.as_ref().unwrap().disk, disk);
        fs::remove_file(path).unwrap();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn iso_change_and_eject_preserve_secure_boot_firmware() {
        let path = test_path();
        let folder = test_path();
        fs::create_dir(&folder).unwrap();
        let original = WindowsMedia {
            disk: folder.join("disk.qcow2"),
            installer_iso: folder.join("windows.iso"),
            ovmf_code: folder.join("code.fd"),
            ovmf_vars: folder.join("vars.fd"),
        };
        let prepared = WindowsMedia {
            ovmf_code: folder.join("secboot.fd"),
            ovmf_vars: folder.join("secure-vars.fd"),
            ..original.clone()
        };
        let tools = folder.join("tools.iso");
        fs::write(&tools, b"iso").unwrap();
        let mut store = Store::open(path.clone()).unwrap();
        store.handle(&json!({
            "command": "create",
            "machine": {
                "id": "test", "name": "Windows", "guest": "windows",
                "vcpus": 4, "memory_mib": 8192
            }
        }));
        let vm = store.machines.get_mut("test").unwrap();
        vm.media = Some(prepared.clone());
        vm.alternate_firmware_media = Some(original.clone());
        vm.secure_boot_enabled = true;
        vm.tpm2_enabled = true;
        store.persist().unwrap();
        assert_eq!(
            store.handle(&json!({"command": "media-iso-set", "id": "test", "iso": tools}))["ok"],
            true
        );
        let reopened = Store::open(path.clone()).unwrap();
        let vm = &reopened.machines["test"];
        assert!(vm.secure_boot_enabled && vm.tpm2_enabled);
        let media = vm.media.as_ref().unwrap();
        assert_eq!(media.disk, original.disk);
        assert_eq!(media.ovmf_code, prepared.ovmf_code);
        assert_eq!(media.ovmf_vars, prepared.ovmf_vars);
        assert_eq!(media.installer_iso, tools);
        let alternate = vm.alternate_firmware_media.as_ref().unwrap();
        assert_eq!(alternate.ovmf_vars, original.ovmf_vars);
        assert_eq!(alternate.installer_iso, tools);
        assert_eq!(
            store.handle(&json!({"command": "media-iso-set", "id": "test", "iso": "relative.iso"}))
                ["ok"],
            false
        );
        assert_eq!(
            store.handle(&json!({"command": "media-iso-set", "id": "test", "iso": ""}))["ok"],
            true
        );
        let reopened = Store::open(path.clone()).unwrap();
        let vm = &reopened.machines["test"];
        assert!(vm.secure_boot_enabled && vm.tpm2_enabled);
        assert!(
            vm.media
                .as_ref()
                .unwrap()
                .installer_iso
                .as_os_str()
                .is_empty()
        );
        assert!(
            vm.alternate_firmware_media
                .as_ref()
                .unwrap()
                .installer_iso
                .as_os_str()
                .is_empty()
        );
        fs::remove_file(path).unwrap();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn missing_media_does_not_replace_existing_media() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        let machine = json!({
            "id": "test", "name": "Windows", "guest": "windows",
            "vcpus": 4, "memory_mib": 6144
        });
        store.handle(&json!({"command": "create", "machine": machine}));
        let answer = store.handle(&json!({
            "command": "media-set", "id": "test",
            "media": {
                "disk": "/tmp/velox-does-not-exist-disk",
                "installer_iso": "/tmp/velox-does-not-exist-iso",
                "ovmf_code": "/tmp/velox-does-not-exist-code",
                "ovmf_vars": "/tmp/velox-does-not-exist-vars"
            }
        }));
        assert_eq!(answer["ok"], false);
        assert!(store.machines["test"].media.is_none());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_relative_media_paths() {
        assert!(
            parse_media(&json!({
                "disk": "./test.qcow2",
                "installer_iso": "/tmp/test.iso",
                "ovmf_code": "/tmp/code.fd",
                "ovmf_vars": "/tmp/vars.fd"
            }))
            .is_err()
        );
    }

    #[test]
    fn vm_pause_and_resume_require_started_session() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        store.handle(&json!({
            "command": "create",
            "machine": {
                "id": "test", "name": "Windows",
                "guest": "windows", "vcpus": 4, "memory_mib": 6144
            }
        }));
        for command in ["vm-pause", "vm-resume"] {
            let response = store.handle(&json!({"command": command, "id": "test"}));
            assert_eq!(response["ok"], false);
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn windows_start_requires_media() {
        let path = test_path();
        let mut store = Store::open(path.clone()).unwrap();
        store.handle(&json!({
            "command": "create",
            "machine": {
                "id": "test", "name": "Windows",
                "guest": "windows", "vcpus": 4, "memory_mib": 6144
            }
        }));
        assert_eq!(
            store.handle(&json!({"command": "vm-start", "id": "test"}))["ok"],
            false
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_invalid_vm() {
        assert!(
            parse_vm(&json!({"id": "bad id", "name": "X",
            "guest": "windows", "vcpus": 0, "memory_mib": 0}))
            .is_err()
        );
    }

    #[test]
    fn rejects_corrupted_store_without_overwriting() {
        let path = test_path();
        fs::write(&path, b"not-json").unwrap();
        assert!(Store::open(path.clone()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"not-json");
        fs::remove_file(path).unwrap();
    }
}
