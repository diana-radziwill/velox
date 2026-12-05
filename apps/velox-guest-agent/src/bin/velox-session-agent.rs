//! Интерактивный агент, запускаемый под обычным пользователем Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    loop {
        let _ = velox_winipc::heartbeat();
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Velox Session Agent запускается внутри Windows");
    std::process::exit(1);
}
