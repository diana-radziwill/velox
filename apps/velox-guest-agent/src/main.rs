//! Диагностический Windows Agent. Пока консольный, без системной службы.

#[cfg(any(windows, test))]
mod session;

#[cfg(windows)]
fn main() {
    use std::{fs::OpenOptions, thread, time::Duration};

    const DEVICE: &str = r"\\.\Global\org.velox.guest_agent.0";
    println!("Velox Guest Agent {}", env!("CARGO_PKG_VERSION"));
    loop {
        match OpenOptions::new().read(true).write(true).open(DEVICE) {
            Ok(mut port) => {
                println!("VirtIO port opened; waiting for host");
                if let Err(error) = session::serve(&mut port) {
                    eprintln!("VGP connection closed: {error}");
                }
            }
            Err(error) => eprintln!("VirtIO port unavailable: {error}"),
        }
        thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Velox Guest Agent запускается внутри Windows");
    std::process::exit(1);
}
