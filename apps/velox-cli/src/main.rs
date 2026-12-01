//! CLI раннего прототипа Velox; не запускает гипервизор.

use std::process::ExitCode;
use velox_config::validate;
use velox_core::{VmLifecycle, VmRegistry};
use velox_domain::{GuestOs, VmConfig, VmId, VmState};
use velox_qemu::{Accelerator, build_command};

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
    println!("  help      Справка");
    println!("  demo      Проверка реестра и жизненного цикла");
    println!("  plan      Пример аргументов запуска QEMU (не выполняются)");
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

/// Демонстрирует формирование массива аргументов QEMU.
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

/// Запускает один из доступных демонстрационных сценариев.
fn main() -> ExitCode {
    let result = match std::env::args().nth(1).as_deref() {
        None | Some("help" | "--help" | "-h") => {
            print_help();
            Ok(())
        }
        Some("demo") => run_demo(),
        Some("plan") => run_plan(),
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
