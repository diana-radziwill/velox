//! Служба SCM. Блокирующий VirtIO I/O выполняется в дочернем процессе.

use std::{
    ffi::OsString,
    io,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult, ServiceStatusHandle},
    service_dispatcher,
};

const NAME: &str = "VeloxGuestAgent";

define_windows_service!(ffi_service_main, service_main);

/// Регистрирует службу в Windows Service Control Manager.
pub fn dispatch() -> windows_service::Result<()> {
    service_dispatcher::start(NAME, ffi_service_main)
}

/// Точка входа SCM; не запускается в интерактивном режиме.
fn service_main(_arguments: Vec<OsString>) {
    if let Err(error) = run_service() {
        eprintln!("Velox Guest Service: {error}");
    }
}

/// Сообщает SCM фактическое состояние службы.
fn status(
    handle: &ServiceStatusHandle,
    state: ServiceState,
    exit_code: u32,
) -> windows_service::Result<()> {
    let pending = state == ServiceState::StopPending;
    handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: if state == ServiceState::Running {
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
        } else {
            ServiceControlAccept::empty()
        },
        exit_code: ServiceExitCode::Win32(exit_code),
        checkpoint: u32::from(pending),
        wait_hint: if pending {
            Duration::from_secs(5)
        } else {
            Duration::ZERO
        },
        process_id: None,
    })
}

/// Обрабатывает остановку независимо от блокирующего чтения VirtIO.
fn run_service() -> windows_service::Result<()> {
    let (stop_tx, stop_rx) = mpsc::sync_channel(1);
    let handle = service_control_handler::register(NAME, move |event| match event {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_tx.try_send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;

    status(&handle, ServiceState::Running, 0)?;
    let result = supervise(&handle, &stop_rx);
    if let Err(error) = &result {
        eprintln!("Velox Guest worker: {error}");
    }
    status(
        &handle,
        ServiceState::Stopped,
        if result.is_ok() { 0 } else { 1067 },
    )
}

/// Запускает только собственный бинарник, без shell и аргументов от хоста.
fn supervise(handle: &ServiceStatusHandle, stop: &mpsc::Receiver<()>) -> io::Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--worker")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    loop {
        match stop.recv_timeout(Duration::from_secs(1)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = status(handle, ServiceState::StopPending, 0);
                if let Err(error) = child.kill()
                    && child.try_wait()?.is_none()
                {
                    return Err(error);
                }
                child.wait()?;
                return Ok(());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if child.try_wait()?.is_some() {
                    return Err(io::Error::other("VGP worker exited unexpectedly"));
                }
            }
        }
    }
}
