//! Владелец VirtIO-порта; изолирован от обработчика SCM.

use std::{fs::OpenOptions, thread, time::Duration};

const DEVICE: &str = r"\\.\Global\org.velox.guest_agent.0";

/// Поддерживает VGP-соединение и повторяет открытие порта после сбоя.
pub fn run() -> ! {
    println!("Velox Guest Agent {}", env!("CARGO_PKG_VERSION"));
    loop {
        match OpenOptions::new().read(true).write(true).open(DEVICE) {
            Ok(mut port) => {
                println!("VirtIO port opened; waiting for host");
                if let Err(error) = crate::session::serve(&mut port) {
                    eprintln!("VGP connection closed: {error}");
                }
            }
            Err(error) => eprintln!("VirtIO port unavailable: {error}"),
        }
        thread::sleep(Duration::from_secs(2));
    }
}
