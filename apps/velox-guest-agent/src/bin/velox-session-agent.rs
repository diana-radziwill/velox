//! Интерактивный агент, запускаемый под обычным пользователем Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    let status_path = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .map(|dir| dir.join("VeloxSessionAgent-status.txt"));
    loop {
        let message = match velox_winipc::heartbeat() {
            Ok(()) => "Heartbeat written to pipe (not an ACK)".to_owned(),
            Err(error) => error.to_string(),
        };
        if let Some(path) = &status_path {
            let _ = std::fs::write(path, format!("PID: {}\n{message}\n", std::process::id()));
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Velox Session Agent запускается внутри Windows");
    std::process::exit(1);
}
