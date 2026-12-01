//! CLI раннего прототипа Velox; не запускает гипервизор.

use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;
use velox_config::validate;
use velox_core::{VmLifecycle, VmRegistry};
use velox_domain::{GuestOs, VmConfig, VmId, VmState};
use velox_qemu::{
    Accelerator, QemuProcess, QmpClient, WindowsMedia, build_command, build_windows_command,
    create_qcow2, initialize_uefi_vars,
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
    println!("  demo                         Проверка реестра и жизненного цикла");
    println!("  plan                         Пример аргументов QEMU (не выполняются)");
    println!("  qmp-status 127.0.0.1:4444    Запрос состояния уже запущенного QEMU");
    println!("  qemu-smoke <путь к QEMU>      Запуск пустого QEMU и завершение через QMP");
    println!("  disk-create <qemu-img> <disk> <ГиБ>  Создание QCOW2");
    println!("  uefi-vars-init <template> <vars>   Копирование NVRAM без перезаписи");
    println!("  windows-plan <disk> <iso> <code> <vars>  План установки Windows");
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
    let accelerator = if cfg!(windows) {
        Accelerator::Whpx
    } else {
        Accelerator::Kvm
    };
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

/// Запрашивает состояние вручную запущенного QEMU по локальному QMP.
fn run_qmp_status(address: Option<String>) -> Result<(), String> {
    let address: SocketAddr = address
        .ok_or_else(|| "укажите адрес 127.0.0.1:4444".to_owned())?
        .parse()
        .map_err(|error| format!("неверный адрес: {error}"))?;
    let mut client =
        QmpClient::connect_tcp(address, Duration::from_secs(3)).map_err(|e| e.to_string())?;
    let status = client
        .execute("query-status", None)
        .map_err(|e| e.to_string())?;
    println!("{status}");
    Ok(())
}

/// Запускает временный QEMU без гостевой ОС и безопасно завершает его.
fn run_qemu_smoke(executable: Option<String>) -> Result<(), String> {
    let executable = executable.ok_or_else(|| {
        "укажите путь к qemu-system-x86_64 (или qemu-system-x86_64.exe)".to_owned()
    })?;
    let mut process = QemuProcess::start_headless(Path::new(&executable), Duration::from_secs(8))
        .map_err(|error| error.to_string())?;
    println!("QEMU запущен, QMP подключён");
    let status = process.query_status().map_err(|error| error.to_string())?;
    println!("Состояние: {status}");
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
    let media = WindowsMedia {
        disk: args.next().ok_or("не указан путь к диску QCOW2")?.into(),
        installer_iso: args.next().ok_or("не указан установочный ISO")?.into(),
        ovmf_code: args.next().ok_or("не указан OVMF_CODE")?.into(),
        ovmf_vars: args
            .next()
            .ok_or("не указан индивидуальный OVMF_VARS")?
            .into(),
    };
    let accelerator = if cfg!(windows) {
        Accelerator::Whpx
    } else {
        Accelerator::Kvm
    };
    let command = build_windows_command(&demo_config(), &media, accelerator)
        .map_err(|error| error.to_string())?;
    println!("Исполняемый файл: {:?}", command.executable);
    for argument in command.args {
        println!("  {argument:?}");
    }
    println!("Профиль SATA/UEFI не включает TPM 2.0 и Secure Boot.");
    println!("Команда не выполнялась; официальная установка Windows 11 пока не поддерживается.");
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
        Some("plan") => run_plan(),
        Some("qmp-status") => run_qmp_status(args.next()),
        Some("qemu-smoke") => run_qemu_smoke(args.next()),
        Some("disk-create") => run_disk_create(args),
        Some("uefi-vars-init") => run_uefi_vars_init(args),
        Some("windows-plan") => run_windows_plan(args),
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
