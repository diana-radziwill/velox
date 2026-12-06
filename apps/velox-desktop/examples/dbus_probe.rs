//! A4.1: изолированный приёмник QEMU D-Bus Display (без GPUI и дисков).

#[path = "dbus_probe/frame.rs"]
mod frame;

use frame::Framebuffer;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, Proxy, connection::Builder};
use zbus::zvariant::Fd;

const CONSOLE: &str = "/org/qemu/Display1/Console_0";
const LISTENER: &str = "/org/qemu/Display1/Listener";

#[derive(Default)]
struct State {
    frame: Option<Framebuffer>,
    scanouts: u64,
    updates: u64,
    bytes: u64,
    errors: u64,
}

struct Listener(Arc<Mutex<State>>);

#[zbus::interface(name = "org.qemu.Display1.Listener", spawn = false)]
impl Listener {
    /// Принимает полный кадр и заменяет размер только после валидации.
    fn scanout(&mut self, width: u32, height: u32, stride: u32, format: u32, data: Vec<u8>) {
        let mut state = self.0.lock().unwrap();
        match Framebuffer::new(width, height, stride, format, &data) {
            Ok(frame) => {
                state.frame = Some(frame);
                state.scanouts += 1;
                state.bytes += data.len() as u64;
            }
            Err(error) => {
                state.errors += 1;
                eprintln!("Scanout: {error}");
            }
        }
    }

    /// Применяет только проверенный прямоугольник; отрицательные координаты запрещены.
    #[allow(clippy::too_many_arguments)]
    fn update(&mut self, x: i32, y: i32, w: i32, h: i32, stride: u32, format: u32, data: Vec<u8>) {
        let mut state = self.0.lock().unwrap();
        let result = state
            .frame
            .as_mut()
            .ok_or("Update до Scanout")
            .and_then(|frame| frame.update([x, y, w, h], stride, format, &data));
        match result {
            Ok(()) => {
                state.updates += 1;
                state.bytes += data.len() as u64;
            }
            Err(error) => {
                state.errors += 1;
                eprintln!("Update: {error}");
            }
        }
    }

    /// QEMU отключил видеоповерхность; прежние размеры больше не действуют.
    fn disable(&mut self) {
        self.0.lock().unwrap().frame = None;
    }

    /// Курсор на этапе проверки транспорта отдельно не отображается.
    fn mouse_set(&self, _x: i32, _y: i32, _on: i32) {}

    fn cursor_define(&self, _width: i32, _height: i32, _hot_x: i32, _hot_y: i32, _data: Vec<u8>) {}

    /// Не рекламируем SHM или DMA-BUF до реализации их lifetime.
    #[zbus(property)]
    fn interfaces(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Сначала QEMU получает FD, затем клиент проходит peer-to-peer handshake.
fn connect(
    bus: &Connection,
    state: Arc<Mutex<State>>,
) -> Result<Connection, Box<dyn std::error::Error>> {
    let console = Proxy::new(bus, "org.qemu", CONSOLE, "org.qemu.Display1.Console")?;
    let (remote, local) = UnixStream::pair()?;
    console.call::<_, _, ()>("RegisterListener", &(Fd::from(&remote),))?;
    drop(remote);
    Ok(Builder::unix_stream(local)
        .p2p()
        .serve_at(LISTENER, Listener(state))?
        .build()?)
}

/// Проверяет, что пришёл настоящий кадр, а не только D-Bus introspection.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bus = Connection::session()?;
    let state = Arc::new(Mutex::new(State::default()));
    let deadline = Instant::now() + Duration::from_secs(8);
    let listener = loop {
        match connect(&bus, Arc::clone(&state)) {
            Ok(connection) => break connection,
            Err(error) if Instant::now() < deadline => {
                eprintln!("Ожидание QEMU: {error}");
                thread::sleep(Duration::from_millis(250));
            }
            Err(error) => return Err(error),
        }
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        {
            let state = state.lock().unwrap();
            if state.errors != 0 {
                return Err("QEMU прислал неподдерживаемый или некорректный кадр".into());
            }
            if state.frame.is_some() && state.scanouts > 0 && state.updates > 0 {
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let state = state.lock().unwrap();
    let frame = state.frame.as_ref().ok_or("Не получен Scanout")?;
    if state.errors != 0 || state.scanouts == 0 {
        return Err("D-Bus display validation failed".into());
    }
    println!("D-Bus Display: {}x{} BGRA8", frame.width, frame.height);
    println!(
        "Scanout={} Update={} Rx={} bytes errors={} checksum={:016x}",
        state.scanouts,
        state.updates,
        state.bytes,
        state.errors,
        frame.checksum()
    );
    if let Some(path) = std::env::args_os().nth(1) {
        frame.write_ppm(std::path::Path::new(&path))?;
    }
    drop(state);
    drop(listener);
    Ok(())
}
