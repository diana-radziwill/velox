//! Владелец VirtIO-порта; изолирован от обработчика SCM.

use std::{fs, fs::OpenOptions, path::PathBuf, thread, time::Duration};

const DEVICE: &str = r"\\.\Global\org.velox.guest_agent.0";

/// Снимок последнего состояния вместо бесконечно растущего лога.
fn status_path() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    Some(executable.parent()?.join("worker-status.txt"))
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
    let monitor = worker.then(velox_winipc::Monitor::start);
    report(worker, "Opening VirtIO port");
    loop {
        match OpenOptions::new().read(true).write(true).open(DEVICE) {
            Ok(mut port) => {
                report(worker, "VirtIO port opened; waiting for host handshake");
                if let Err(error) = crate::session::serve(
                    &mut port,
                    || {
                        report(worker, "VGP handshake completed");
                    },
                    || {
                        use velox_protocol::SessionStatus;
                        match monitor.as_ref().and_then(velox_winipc::Monitor::snapshot) {
                            None => SessionStatus::Unavailable,
                            Some(None) => SessionStatus::Waiting,
                            Some(Some(id)) => SessionStatus::Connected(id),
                        }
                    },
                    |request| {
                        monitor
                            .as_ref()
                            .and_then(|monitor| monitor.clipboard(request))
                    },
                    |request| {
                        monitor
                            .as_ref()
                            .and_then(|monitor| monitor.display(request))
                    },
                    || monitor.as_ref().and_then(velox_winipc::Monitor::layout),
                    |target| {
                        monitor
                            .as_ref()
                            .is_some_and(|monitor| monitor.request_layout(target))
                    },
                ) {
                    report(worker, &format!("VGP connection closed: {error}"));
                }
            }
            Err(error) => {
                let message = if error.raw_os_error() == Some(5) {
                    "VirtIO port unavailable: ACCESS_DENIED (os error 5)".to_owned()
                } else {
                    format!("VirtIO port unavailable: {error}")
                };
                report(worker, &message);
            }
        }
        thread::sleep(Duration::from_secs(2));
    }
}
