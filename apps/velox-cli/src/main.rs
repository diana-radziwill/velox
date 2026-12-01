//! Демонстрационное CLI Velox. Реальную виртуальную машину пока не запускает.

use std::process::ExitCode;
use velox_core::VmLifecycle;
use velox_domain::VmState;

/// Выполняет тестовый сценарий жизненного цикла.
fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        None | Some("help" | "--help" | "-h") => {
            println!("Velox: cargo run -p velox-cli -- demo");
            ExitCode::SUCCESS
        }
        Some("demo") => {
            let mut vm = VmLifecycle::new();
            for state in [
                VmState::Starting,
                VmState::Running,
                VmState::Stopping,
                VmState::Stopped,
            ] {
                if let Err(error) = vm.transition(state) {
                    eprintln!("{error}");
                    return ExitCode::FAILURE;
                }
                println!("{:?}", vm.state());
            }
            println!("Готово. QEMU не запускался.");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("Неизвестная команда: {other}");
            ExitCode::FAILURE
        }
    }
}
