//! CLI Velox для Linux: диагностика, конфигурация и экспериментальный QEMU.

#[cfg(not(target_os = "linux"))]
compile_error!("Velox CLI поддерживает только Linux-хост");

mod layout_sync;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::process::{Command, Stdio};
use std::time::Duration;
use velox_config::validate;
use velox_core::{VmLifecycle, VmRegistry};
use velox_domain::{GuestOs, VmConfig, VmId, VmState};
use velox_qemu::{
    Accelerator, HostCheck, QemuProcess, QmpClient, TpmEmulator, WindowsMedia, WindowsSecurity,
    apply_windows_security, build_command, build_windows_command, create_qcow2,
    initialize_uefi_vars, probe_host,
};

/// Возвращает пример конфигурации для проверки ранних компонентов.
fn demo_config() -> VmConfig {
    VmConfig {
        id: VmId("windows-demo".into()),
        name: "Windows Demo".into(),
        guest: GuestOs::Windows,
        vcpus: 4,
        memory_mib: 8192,
    }
}

/// Выводит доступные команды и их ограничения.
fn print_help() {
    println!("Velox — прототип ядра без запуска ВМ");
    println!("  help                         Справка");
    println!("  host-check                   Проверка KVM, QEMU и OVMF на Linux");
    println!("  daemon-ping                  Проверка подключения к демону");
    println!("  vm-list                      Список сохранённых виртуальных машин");
    println!("  vm-create <id> <name> <vcpus> <memory-mib>  Создать конфигурацию Windows");
    println!("  vm-smoke-start <id>          Запустить тестовую KVM-сессию через демон");
    println!("  vm-smoke-status <id>         Проверить состояние KVM-сессии");
    println!("  vm-smoke-stop <id>           Завершить тестовую KVM-сессию");
    println!("  vm-media-set <id> <disk> <iso> <code> <vars>  Сохранить пути Windows");
    println!("  vm-video-set <id> <std|virtio>  Модель видео выключенной ВМ");
    println!("  vm-start <id>                Запустить Windows через демон (без экрана)");
    println!("  vm-status <id>               Получить состояние QEMU");
    println!("  vm-guest-status <id>         Состояние Velox Guest Agent");
    println!("  vm-layout-sync <id> <to-guest|to-host> <keyboard>  Явная синхронизация US/RU");
    println!("  vm-layout-set <id> <us|ru>    Прямой запрос Windows с проверкой HKL");
    println!("  vm-view <id>                 Открыть SPICE Viewer (временный внешний клиент)");
    println!("  vm-pause <id>                Приостановить выполнение Windows");
    println!(
        "  vm-resume <id>               Возобновить загрузку Windows после подключения Viewer"
    );
    println!("  vm-shutdown <id>             Запросить штатное выключение Windows");
    println!("  vm-force-stop <id>           Аварийно остановить QEMU (опасно)");
    println!("  demo                         Проверка реестра и жизненного цикла");
    println!("  plan                         Пример аргументов QEMU (не выполняются)");
    println!("  qmp-status <путь к .sock>    Статус QEMU через Unix socket");
    println!("  qemu-smoke <путь к QEMU>      Запуск пустого QEMU и завершение через QMP");
    println!("  kvm-smoke <путь к QEMU>       Проверка реальной инициализации KVM");
    println!("  disk-create <qemu-img> <disk> <ГиБ>  Создание QCOW2");
    println!("  uefi-vars-init <template> <vars>   Копирование NVRAM без перезаписи");
    println!("  windows-plan <disk> <iso> <code> <vars>  План установки Windows");
    println!("  windows-secure-plan <disk> <iso> <code> <vars> <tpm-socket>");
    println!(
        "  windows-boot <qemu> <disk> <iso> <code> <vars> [tpm-socket] [--tcg] [--memory-mib N]"
    );
}

/// Выводит результат одной системной проверки.
fn print_host_check(name: &str, check: &HostCheck) {
    match check {
        HostCheck::Available(details) => println!("[OK] {name}: {details}"),
        HostCheck::Unavailable(details) => println!("[--] {name}: {details}"),
    }
}

/// Проверяет готовность Linux-хоста без повышения привилегий.
fn run_host_check() -> Result<(), String> {
    let report = probe_host();
    print_host_check("KVM", &report.kvm);
    print_host_check("QEMU", &report.qemu);
    print_host_check("qemu-img", &report.qemu_img);
    print_host_check("OVMF", &report.firmware);
    if !report.kvm.is_available() || !report.qemu.is_available() {
        return Err("недостаточно возможностей для запуска QEMU/KVM".into());
    }
    Ok(())
}

/// Возвращает путь к пользовательскому сокету velox-daemon.
fn daemon_socket() -> Result<PathBuf, String> {
    let runtime =
        std::env::var_os("XDG_RUNTIME_DIR").ok_or("переменная XDG_RUNTIME_DIR не задана")?;
    Ok(PathBuf::from(runtime).join("velox/daemon.sock"))
}

/// Отправляет единственный JSON-запрос локальному демону.
///
/// # Ошибки
/// Возвращает сетевые, протокольные и прикладные ошибки.
fn daemon_request(request: serde_json::Value) -> Result<serde_json::Value, String> {
    let socket = daemon_socket()?;
    let mut stream = UnixStream::connect(&socket)
        .map_err(|error| format!("нет связи с velox-daemon ({}): {error}", socket.display()))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|error| error.to_string())?;
    serde_json::to_writer(&mut stream, &request).map_err(|error| error.to_string())?;
    stream.write_all(b"\n").map_err(|error| error.to_string())?;
    stream.flush().map_err(|error| error.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    let size = reader
        .read_line(&mut response)
        .map_err(|error| error.to_string())?;
    if size == 0 || size > 65_536 {
        return Err("некорректный ответ демона".into());
    }
    let reply: serde_json::Value =
        serde_json::from_str(&response).map_err(|error| error.to_string())?;
    if reply["ok"] != true {
        return Err(reply["error"]
            .as_str()
            .unwrap_or("ошибка демона")
            .to_owned());
    }
    Ok(reply)
}

/// Проверяет, работает ли пользовательский сервис.
fn run_daemon_ping() -> Result<(), String> {
    let reply = daemon_request(serde_json::json!({"command": "ping"}))?;
    println!("Velox daemon: OK (IPC версия {})", reply["version"]);
    Ok(())
}

/// Показывает сохранённые конфигурации без запуска ВМ.
fn run_vm_list() -> Result<(), String> {
    let reply = daemon_request(serde_json::json!({"command": "list"}))?;
    let machines = reply["machines"]
        .as_array()
        .ok_or("ответ не содержит machines")?;
    if machines.is_empty() {
        println!("Пока нет сохранённых ВМ");
    }
    for machine in machines {
        println!(
            "{} — {} ({} vCPU, {} МиБ)",
            machine["id"].as_str().unwrap_or("?"),
            machine["name"].as_str().unwrap_or("?"),
            machine["vcpus"],
            machine["memory_mib"]
        );
    }
    Ok(())
}

/// Создаёт новую конфигурацию Windows-гостя в хранилище демона.
fn run_vm_create(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let id = args.next().ok_or("укажите id виртуальной машины")?;
    let name = args.next().ok_or("укажите имя виртуальной машины")?;
    let vcpus: u16 = args
        .next()
        .ok_or("укажите число vCPU")?
        .parse()
        .map_err(|_| "неверное число vCPU")?;
    let memory_mib: u64 = args
        .next()
        .ok_or("укажите RAM в МиБ")?
        .parse()
        .map_err(|_| "неверный объём RAM")?;
    if args.next().is_some() {
        return Err("слишком много аргументов".into());
    }
    daemon_request(serde_json::json!({
        "command": "create",
        "machine": {
            "id": id, "name": name, "guest": "windows",
            "vcpus": vcpus, "memory_mib": memory_mib
        }
    }))?;
    println!("Конфигурация ВМ сохранена: {id}");
    Ok(())
}

/// Управляет тестовой сессией через пользовательский демон.
///
/// Команды не загружают гостевую ОС и не используют сохранённые диски.
fn run_vm_smoke(command: &str, mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let id = args.next().ok_or("укажите ID зарегистрированной ВМ")?;
    if args.next().is_some() {
        return Err("слишком много аргументов".into());
    }
    let reply = daemon_request(serde_json::json!({"command": command, "id": id}))?;
    println!("{} — {}", id, reply["status"].as_str().unwrap_or("unknown"));
    Ok(())
}

/// Сохраняет абсолютные пути уже существующих носителей гостевой Windows.
fn run_vm_media_set(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let id = args.next().ok_or("укажите ID зарегистрированной ВМ")?;
    let disk = args.next().ok_or("укажите абсолютный путь к QCOW2")?;
    let iso = args.next().ok_or("укажите абсолютный путь к ISO")?;
    let code = args.next().ok_or("укажите абсолютный путь к OVMF_CODE")?;
    let vars = args
        .next()
        .ok_or("укажите абсолютный путь к индивидуальному OVMF_VARS")?;
    if args.next().is_some() {
        return Err("слишком много аргументов".into());
    }
    daemon_request(serde_json::json!({
        "command": "media-set",
        "id": id,
        "media": {
            "disk": disk,
            "installer_iso": iso,
            "ovmf_code": code,
            "ovmf_vars": vars
        }
    }))?;
    println!("Носители Windows сохранены для {id}");
    Ok(())
}

/// Меняет модель дисплея только через проверяемую команду демона.
fn run_vm_video_set(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let id = args.next().ok_or("укажите ID зарегистрированной ВМ")?;
    let video = args.next().ok_or("укажите std или virtio")?;
    if args.next().is_some() || !matches!(video.as_str(), "std" | "virtio") {
        return Err("используйте vm-video-set <id> <std|virtio>".into());
    }
    let reply = daemon_request(serde_json::json!({
        "command": "video-set", "id": id, "video": video,
    }))?;
    println!(
        "{} — video {}",
        id,
        reply["video"].as_str().unwrap_or("unknown")
    );
    Ok(())
}

/// Запрашивает состояние VGP, не обращаясь к гостю синхронно.
fn run_guest_status(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let id = args.next().ok_or("укажите ID зарегистрированной ВМ")?;
    if args.next().is_some() {
        return Err("слишком много аргументов".into());
    }
    let reply = daemon_request(serde_json::json!({"command": "vm-guest-status", "id": id}))?;
    println!("{}", reply["guest"]);
    Ok(())
}

/// Отправляет операцию жизненного цикла гостевой Windows демону.
fn run_vm_action(command: &str, mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let id = args.next().ok_or("укажите ID зарегистрированной ВМ")?;
    if args.next().is_some() {
        return Err("слишком много аргументов".into());
    }
    let reply = daemon_request(serde_json::json!({"command": command, "id": id}))?;
    println!("{} — {}", id, reply["status"].as_str().unwrap_or("unknown"));
    Ok(())
}

/// Открывает экран работающей ВМ через локальный SPICE Unix socket.
///
/// Это временный внешний клиент virt-viewer. В будущем на его место придёт
/// встроенный Viewer в GPUI без изменения IPC-контракта демона.
fn run_vm_view(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let id = args.next().ok_or("укажите ID запущенной ВМ")?;
    if args.next().is_some() {
        return Err("слишком много аргументов".into());
    }
    let reply = daemon_request(serde_json::json!({"command": "vm-viewer", "id": id}))?;
    let socket = reply["socket"]
        .as_str()
        .ok_or("демон не вернул путь SPICE")?;
    if !Path::new(socket).is_absolute() {
        return Err("небезопасный путь к сокету SPICE".into());
    }
    let uri = format!("spice+unix://{socket}");
    Command::new("remote-viewer")
        .arg(&uri)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|error| {
            format!("не удалось открыть remote-viewer: {error}. Установи пакет virt-viewer")
        })?;
    println!("Открываю Viewer для {id}. Если ВМ на паузе, выполни vm-resume после появления окна.");
    Ok(())
}

/// Демонстрирует реестр и допустимые переходы состояний.
fn run_demo() -> Result<(), String> {
    let config = demo_config();
    validate(&config).map_err(|errors| format!("{errors:?}"))?;
    let mut registry = VmRegistry::new();
    registry
        .register(config)
        .map_err(|error| format!("{error:?}"))?;
    println!("Машин в реестре: {}", registry.len());

    let mut vm = VmLifecycle::new();
    for state in [
        VmState::Starting,
        VmState::Running,
        VmState::Stopping,
        VmState::Stopped,
    ] {
        vm.transition(state).map_err(|error| error.to_string())?;
        println!("{:?}", vm.state());
    }
    println!("Готово. QEMU не запускался.");
    Ok(())
}

/// Демонстрирует построение массива аргументов QEMU.
fn run_plan() -> Result<(), String> {
    let accelerator = Accelerator::Kvm;
    let command =
        build_command(&demo_config(), accelerator).map_err(|errors| format!("{errors:?}"))?;
    println!("Исполняемый файл: {:?}", command.executable);
    println!("Аргументы:");
    for argument in command.args {
        println!("  {argument:?}");
    }
    println!("Это неполная команда: диски, UEFI, TPM и QMP ещё не подключены.");
    Ok(())
}

/// Запрашивает состояние вручную запущенного QEMU через локальный сокет.
fn run_qmp_status(path: Option<String>) -> Result<(), String> {
    let path = path.ok_or_else(|| "укажите путь к QMP Unix socket".to_owned())?;
    let mut client = QmpClient::connect_unix(Path::new(&path), Duration::from_secs(3))
        .map_err(|error| error.to_string())?;
    let status = client
        .execute("query-status", None)
        .map_err(|error| error.to_string())?;
    println!("{status}");
    Ok(())
}

/// Выполняет минимальный тест QEMU без гостевой системы.
fn run_qemu_smoke(executable: Option<String>, kvm: bool) -> Result<(), String> {
    let executable = executable.ok_or_else(|| "укажите путь к qemu-system-x86_64".to_owned())?;
    let process_path = Path::new(&executable);
    let mut process = if kvm {
        QemuProcess::start_kvm_smoke(process_path, Duration::from_secs(8))
    } else {
        QemuProcess::start_headless(process_path, Duration::from_secs(8))
    }
    .map_err(|error| error.to_string())?;
    println!("QEMU запущен, QMP подключён");
    println!(
        "Состояние: {}",
        process.query_status().map_err(|error| error.to_string())?
    );
    process
        .shutdown(Duration::from_secs(3))
        .map_err(|error| error.to_string())?;
    println!("QEMU корректно завершён");
    Ok(())
}

/// Создаёт новый QCOW2 через установленную утилиту qemu-img.
fn run_disk_create(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let tool = args.next().ok_or("не указан путь к qemu-img")?;
    let disk = args.next().ok_or("не указан путь к новому QCOW2")?;
    let size: u32 = args
        .next()
        .ok_or("не указан размер диска в ГиБ")?
        .parse()
        .map_err(|error| format!("неверный размер: {error}"))?;
    create_qcow2(Path::new(&tool), Path::new(&disk), size).map_err(|error| error.to_string())?;
    println!("QCOW2-диск создан: {disk} ({size} ГиБ)");
    Ok(())
}

/// Инициализирует индивидуальный UEFI NVRAM из шаблона.
fn run_uefi_vars_init(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let source = args.next().ok_or("не указан шаблон OVMF_VARS")?;
    let destination = args.next().ok_or("не указан путь к новому VARS")?;
    initialize_uefi_vars(Path::new(&source), Path::new(&destination))
        .map_err(|error| error.to_string())?;
    println!("UEFI NVRAM создан: {destination}");
    Ok(())
}

/// Выводит безопасный предварительный план оборудования Windows.
///
/// Ничего не запускает, не меняет диски и не сохраняет конфигурации.
fn run_windows_plan(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let media = read_windows_media(&mut args)?;
    let command = prepare_windows_plan(
        &media,
        None,
        default_accelerator(),
        DEFAULT_WINDOWS_MEMORY_MIB,
    )?;
    println!("Исполняемый файл: {:?}", command.executable);
    for argument in command.args {
        println!("  {argument:?}");
    }
    println!("Профиль SATA/UEFI не включает TPM 2.0 и Secure Boot.");
    println!("Команда не выполнялась; официальная установка Windows 11 пока не поддерживается.");
    Ok(())
}

/// Возвращает основной ускоритель текущего хоста, не проверяя его наличие.
fn default_accelerator() -> Accelerator {
    Accelerator::Kvm
}

/// Стандартная память для экспериментального профиля Windows: 6 ГиБ.
const DEFAULT_WINDOWS_MEMORY_MIB: u64 = 6144;

/// Проверенные параметры экспериментального запуска Windows.
#[derive(Debug, PartialEq, Eq)]
struct BootOptions {
    tpm: Option<PathBuf>,
    accelerator: Accelerator,
    memory_mib: u64,
}

/// Разбирает флаги ускорения и RAM с проверкой диапазона.
///
/// # Ошибки
/// Возвращает ошибку при повторных, неизвестных или недопустимых параметрах.
fn parse_boot_options(args: impl Iterator<Item = String>) -> Result<BootOptions, String> {
    let mut tpm = None;
    let mut tcg = false;
    let mut memory_mib = DEFAULT_WINDOWS_MEMORY_MIB;
    let mut memory_given = false;
    let mut args = args;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--tcg" => {
                if tcg {
                    return Err("флаг --tcg указан повторно".into());
                }
                tcg = true;
            }
            "--memory-mib" => {
                if memory_given {
                    return Err("параметр --memory-mib указан повторно".into());
                }
                let value = args
                    .next()
                    .ok_or("после --memory-mib требуется число в МиБ")?;
                memory_mib = value
                    .parse::<u64>()
                    .map_err(|_| "неверный объём RAM: ожидается число в МиБ")?;
                if !(4096..=65536).contains(&memory_mib) {
                    return Err("для тестовой Windows 11 доступно от 4096 до 65536 МиБ".into());
                }
                memory_given = true;
            }
            other if other.starts_with("--") => {
                return Err(format!("неизвестный параметр: {other}"));
            }
            _ if tpm.is_some() => return Err("указано более одного пути TPM".into()),
            _ => tpm = Some(PathBuf::from(argument)),
        }
    }
    Ok(BootOptions {
        tpm,
        accelerator: if tcg {
            Accelerator::Tcg
        } else {
            default_accelerator()
        },
        memory_mib,
    })
}

/// Подготавливает носители Windows из четырёх следующих аргументов.
fn read_windows_media(args: &mut impl Iterator<Item = String>) -> Result<WindowsMedia, String> {
    Ok(WindowsMedia {
        disk: args.next().ok_or("не указан путь к диску QCOW2")?.into(),
        installer_iso: args.next().ok_or("не указан установочный ISO")?.into(),
        ovmf_code: args.next().ok_or("не указан OVMF_CODE")?.into(),
        ovmf_vars: args
            .next()
            .ok_or("не указан индивидуальный OVMF_VARS")?
            .into(),
    })
}

/// Создаёт план оборудования и, по запросу, добавляет TPM и Secure Boot.
fn prepare_windows_plan(
    media: &WindowsMedia,
    tpm_socket: Option<PathBuf>,
    accelerator: Accelerator,
    memory_mib: u64,
) -> Result<velox_qemu::QemuCommand, String> {
    let mut config = demo_config();
    config.memory_mib = memory_mib;
    let mut command =
        build_windows_command(&config, media, accelerator).map_err(|error| error.to_string())?;
    if let Some(socket) = tpm_socket {
        apply_windows_security(
            &mut command,
            &WindowsSecurity {
                secure_boot: true,
                tpm: Some(TpmEmulator { socket }),
            },
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(command)
}

/// Формирует защищённый план Windows 11 без запуска QEMU.
fn run_windows_secure_plan(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let media = read_windows_media(&mut args)?;
    let socket = args.next().ok_or("не указан путь к сокету swtpm")?;
    let command = prepare_windows_plan(
        &media,
        Some(socket.into()),
        default_accelerator(),
        DEFAULT_WINDOWS_MEMORY_MIB,
    )?;
    println!("Исполняемый файл: {:?}", command.executable);
    for argument in command.args {
        println!("  {argument:?}");
    }
    println!("Требуется запущенный swtpm и OVMF с ключами Secure Boot.");
    println!("План не запускает QEMU и не подтверждает соответствие Windows 11.");
    Ok(())
}

/// Экспериментально запускает загрузочный профиль Windows с графическим окном.
///
/// Во время установки следует выключать гостя штатно. Потеря связи с CLI
/// приводит к остановке дочернего процесса.
fn run_windows_boot(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let executable = args.next().ok_or("не указан путь к qemu-system-x86_64")?;
    let media = read_windows_media(&mut args)?;
    let options = parse_boot_options(args)?;
    println!("Ускоритель QEMU: {}", options.accelerator.as_str());
    println!("Выделено RAM: {} МиБ", options.memory_mib);
    if options.tpm.is_none() {
        println!("Внимание: TPM и Secure Boot отключены. Windows 11 может отказать в установке.");
    } else {
        println!("Проверка запуска swtpm и регистрации ключей OVMF ещё не автоматизирована.");
    }
    let command =
        prepare_windows_plan(&media, options.tpm, options.accelerator, options.memory_mib)?;
    let mut process =
        QemuProcess::start_command(Path::new(&executable), &command, Duration::from_secs(15))
            .map_err(|error| error.to_string())?;
    println!(
        "QEMU запущен; состояние: {}",
        process.query_status().map_err(|e| e.to_string())?
    );
    println!("Нажми Enter для запроса штатного выключения гостевой системы.");
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    process
        .request_guest_shutdown()
        .map_err(|e| e.to_string())?;
    process
        .wait_for_exit(Duration::from_secs(60))
        .map_err(|e| e.to_string())?;
    println!("Виртуальная машина завершена.");
    Ok(())
}

/// Запускает команду CLI.
fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let result = match args.next().as_deref() {
        None | Some("help" | "--help" | "-h") => {
            print_help();
            Ok(())
        }
        Some("demo") => run_demo(),
        Some("host-check") => run_host_check(),
        Some("daemon-ping") => run_daemon_ping(),
        Some("vm-list") => run_vm_list(),
        Some("vm-create") => run_vm_create(args),
        Some("vm-smoke-start") => run_vm_smoke("smoke-start", args),
        Some("vm-smoke-status") => run_vm_smoke("smoke-status", args),
        Some("vm-smoke-stop") => run_vm_smoke("smoke-stop", args),
        Some("vm-media-set") => run_vm_media_set(args),
        Some("vm-video-set") => run_vm_video_set(args),
        Some("vm-start") => run_vm_action("vm-start", args),
        Some("vm-status") => run_vm_action("vm-status", args),
        Some("vm-guest-status") => run_guest_status(args),
        Some("vm-layout-sync") => layout_sync::run(args),
        Some("vm-layout-set") => layout_sync::direct(args),
        Some("vm-view") => run_vm_view(args),
        Some("vm-pause") => run_vm_action("vm-pause", args),
        Some("vm-resume") => run_vm_action("vm-resume", args),
        Some("vm-shutdown") => run_vm_action("vm-shutdown", args),
        Some("vm-force-stop") => run_vm_action("vm-force-stop", args),
        Some("plan") => run_plan(),
        Some("qmp-status") => run_qmp_status(args.next()),
        Some("qemu-smoke") => run_qemu_smoke(args.next(), false),
        Some("kvm-smoke") => run_qemu_smoke(args.next(), true),
        Some("disk-create") => run_disk_create(args),
        Some("uefi-vars-init") => run_uefi_vars_init(args),
        Some("windows-plan") => run_windows_plan(args),
        Some("windows-secure-plan") => run_windows_secure_plan(args),
        Some("windows-boot") => run_windows_boot(args),
        Some(other) => Err(format!("Неизвестная команда: {other}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod boot_options_tests {
    use super::*;

    #[test]
    fn defaults_to_six_gib() {
        let options = parse_boot_options(std::iter::empty()).unwrap();
        assert_eq!(options.memory_mib, 6144);
        assert_eq!(options.accelerator, default_accelerator());
    }

    #[test]
    fn tcg_without_tpm() {
        let options = parse_boot_options(["--tcg".to_owned()].into_iter()).unwrap();
        assert!(options.tpm.is_none());
        assert_eq!(options.accelerator, Accelerator::Tcg);
    }

    #[test]
    fn rejects_unknown_flag() {
        assert!(parse_boot_options(["--unknown".to_owned()].into_iter()).is_err());
    }

    #[test]
    fn retains_tpm_path_with_custom_memory() {
        let options = parse_boot_options(
            [
                "/tmp/tpm.sock".to_owned(),
                "--tcg".to_owned(),
                "--memory-mib".to_owned(),
                "4096".to_owned(),
            ]
            .into_iter(),
        )
        .unwrap();
        assert_eq!(options.tpm, Some(PathBuf::from("/tmp/tpm.sock")));
        assert_eq!(options.accelerator, Accelerator::Tcg);
        assert_eq!(options.memory_mib, 4096);
    }

    #[test]
    fn rejects_invalid_memory_values() {
        for value in ["0", "1024", "4095", "65537", "invalid", "-1"] {
            assert!(
                parse_boot_options(["--memory-mib".to_owned(), value.to_owned()].into_iter())
                    .is_err()
            );
        }
        assert!(parse_boot_options(["--memory-mib".to_owned()].into_iter()).is_err());
    }

    #[test]
    fn rejects_duplicate_memory_flag() {
        assert!(
            parse_boot_options(
                [
                    "--memory-mib".to_owned(),
                    "6144".to_owned(),
                    "--memory-mib".to_owned(),
                    "4096".to_owned(),
                ]
                .into_iter()
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_duplicate_tcg_flag() {
        assert!(parse_boot_options(["--tcg".to_owned(), "--tcg".to_owned()].into_iter()).is_err());
    }
}
