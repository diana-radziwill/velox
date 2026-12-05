//! Владелец VirtIO-порта; изолирован от обработчика SCM.

use std::{fs, fs::OpenOptions, path::PathBuf, thread, time::Duration};

const DEVICE: &str = r"\\.\Global\org.velox.guest_agent.0";

/// Снимок последнего состояния вместо бесконечно растущего лога.
fn status_path() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot")?;
    Some(
        PathBuf::from(root)
            .join(r"ServiceProfiles\LocalService\AppData\Local")
            .join("VeloxGuestAgent-status.txt"),
    )
}

/// Диагностика не содержит данных VGP, только состояние и ошибки ОС.
fn report(worker: bool, message: &str) {
    println!("{message}");
    if worker && let Some(path) = status_path() {
        let _ = fs::write(
            path,
            format!("Worker PID: {}\n{message}\n", std::process::id()),
        );
    }
}

/// Поддерживает VGP-соединение и повторяет открытие порта после сбоя.
pub fn run(worker: bool) -> ! {
    report(worker, "Opening VirtIO port");
    loop {
        match OpenOptions::new().read(true).write(true).open(DEVICE) {
            Ok(mut port) => {
                report(worker, "VirtIO port opened; waiting for host handshake");
                if let Err(error) = crate::session::serve(&mut port, || {
                    report(worker, "VGP handshake completed");
                }) {
                    report(worker, &format!("VGP connection closed: {error}"));
                }
            }
            Err(error) => report(worker, &format!("VirtIO port unavailable: {error}")),
        }
        thread::sleep(Duration::from_secs(2));
    }
}
