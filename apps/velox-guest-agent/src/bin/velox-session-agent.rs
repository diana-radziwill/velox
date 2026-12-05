//! Интерактивный агент, запускаемый под обычным пользователем Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    let status_path = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .map(|dir| dir.join("VeloxSessionAgent-status.txt"));
    let mut tracker = velox_protocol::clipboard::Tracker::default();
    let mut clipboard = velox_winipc::Clipboard::new().ok();
    loop {
        if clipboard.is_none() {
            clipboard = velox_winipc::Clipboard::new().ok();
        }
        if let Some(clipboard) = clipboard.as_ref() {
            clipboard.pump();
        }
        let message = match velox_winipc::clipboard_heartbeat(
            |request| {
                let Some(incoming) = request else {
                    tracker.reset();
                    return None;
                };
                let Some(clipboard) = clipboard.as_ref() else {
                    return None;
                };
                if let Some(text) = incoming {
                    if clipboard.write(&text).is_ok() {
                        tracker.applied(text);
                    }
                    return None;
                }
                clipboard.read().ok().and_then(|text| tracker.observe(text))
            },
            velox_winipc::apply_display,
        ) {
            Ok(()) => "Heartbeat exchange completed".to_owned(),
            Err(error) => {
                tracker.reset();
                match velox_winipc::heartbeat() {
                    Ok(()) => format!("Clipboard channel failed; basic heartbeat sent: {error}"),
                    Err(heartbeat_error) => {
                        format!("Clipboard channel failed: {error}; heartbeat: {heartbeat_error}")
                    }
                }
            }
        };
        if let Some(path) = &status_path {
            let _ = std::fs::write(path, format!("PID: {}\n{message}\n", std::process::id()));
        }
        for _ in 0..14 {
            if let Some(clipboard) = clipboard.as_ref() {
                clipboard.pump();
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Velox Session Agent запускается внутри Windows");
    std::process::exit(1);
}
