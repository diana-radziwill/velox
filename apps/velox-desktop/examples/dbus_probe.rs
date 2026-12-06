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
    resync: bool,
}

struct Listener(Arc<Mutex<State>>);

#[zbus::interface(name = "org.qemu.Display1.Listener", spawn = false)]
impl Listener {
    /// Принимает полный кадр и заменяет размер только после валидации.
    fn scanout(&mut self, width: u32, height: u32, stride: u32, format: u32, data: Vec<u8>) {
        let mut state = self.0.lock().unwrap();
        eprintln!(
            "Scanout: {width}x{height} stride={stride} format={format:#010x} bytes={}",
            data.len()
        );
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
        if state.resync {
            return;
        }
        let rect = [x, y, w, h];
        if x >= 0
            && y >= 0
            && w > 0
            && h > 0
            && state
                .frame
                .as_ref()
                .is_none_or(|frame| !frame.contains(rect))
        {
            // Старый QEMU может прислать Update для новой поверхности до
            // Scanout. Не пытаемся угадать её размер по прямоугольнику.
            let dimensions = state
                .frame
                .as_ref()
                .map(|frame| (frame.width, frame.height));
            eprintln!(
                "Resync: Update {rect:?}, framebuffer={dimensions:?}, stride={stride}, format={format:#010x}, bytes={}",
                data.len()
            );
            state.frame = None;
            state.resync = true;
            return;
        }
        let result = state
            .frame
            .as_mut()
            .ok_or("Update до Scanout")
            .and_then(|frame| frame.update(rect, stride, format, &data));
        match result {
            Ok(()) => {
                state.updates += 1;
                state.bytes += data.len() as u64;
            }
            Err(error) => {
                state.errors += 1;
                eprintln!(
                    "Update {rect:?}: {error}; stride={stride}, format={format:#010x}, bytes={}",
                    data.len()
                );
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
    Ok(Builder::async_io_unix_stream(local)
        .p2p()
        .serve_at(LISTENER, Listener(state))?
        .build()?)
}

/// Проверяет настоящий кадр; при несовпадении геометрии открывает новый listener.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let pattern = first.as_deref() == Some(std::ffi::OsStr::new("--pattern"));
    let output = if pattern { args.next() } else { first };
    if args.next().is_some() {
        return Err("usage: dbus_probe [--pattern] [output.ppm]".into());
    }
    let bus = Connection::session()?;
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut retries = 0;
    for attempt in 1..=5 {
        // Отдельное состояние на каждое подключение: старые callbacks не
        // могут испортить новый framebuffer даже при задержке disconnect.
        let state = Arc::new(Mutex::new(State::default()));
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
        let started = Instant::now();
        let mut stable_since = None;
        let mut last_scanouts = 0;
        loop {
            {
                let state = state.lock().unwrap();
                if state.errors != 0 {
                    return Err("QEMU прислал неподдерживаемый или некорректный кадр".into());
                }
                if state.resync {
                    break;
                }
                if state.frame.is_some() && state.scanouts > 0 {
                    if stable_since.is_none() || last_scanouts != state.scanouts {
                        stable_since = Some(Instant::now());
                        last_scanouts = state.scanouts;
                    }
                    let stable = stable_since.unwrap().elapsed();
                    let frame = state.frame.as_ref().unwrap();
                    let ready = if pattern {
                        frame.matches_test_pattern()
                    } else {
                        true
                    };
                    if ready
                        && (stable >= Duration::from_secs(2)
                            || (stable >= Duration::from_millis(750) && state.updates > 0))
                    {
                        println!("D-Bus Display: {}x{} BGRA8", frame.width, frame.height);
                        println!(
                            "Scanout={} Update={} Rx={} bytes errors={} resync={} checksum={:016x}",
                            state.scanouts,
                            state.updates,
                            state.bytes,
                            state.errors,
                            retries,
                            frame.checksum()
                        );
                        if pattern {
                            println!("VGA RGB pattern: PASS");
                        }
                        if let Some(path) = &output {
                            frame.write_ppm(std::path::Path::new(path))?;
                        }
                        return Ok(());
                    }
                } else {
                    stable_since = None;
                }
            }
            if started.elapsed() >= Duration::from_secs(5) {
                if pattern {
                    let state = state.lock().unwrap();
                    if let Some(frame) = &state.frame {
                        eprintln!(
                            "RGB pattern not ready: {}x{}, samples={:?}",
                            frame.width,
                            frame.height,
                            frame.pattern_samples()
                        );
                    }
                    // Уменьшение размера иногда не обнаруживается по границам
                    // Update. Повторный Scanout нужен и в этом случае.
                    break;
                }
                return Err("Не получен стабильный Scanout".into());
            }
            thread::sleep(Duration::from_millis(50));
        }
        drop(listener);
        retries += 1;
        eprintln!("Переподключение D-Bus для нового Scanout ({attempt}/5)");
        thread::sleep(Duration::from_millis(350));
    }
    Err("Не удалось получить согласованный кадр после пяти попыток".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_without_scanout_requests_resync_and_invalidates_old_frame() {
        let state = Arc::new(Mutex::new(State::default()));
        let mut listener = Listener(Arc::clone(&state));
        listener.scanout(1, 1, 4, 0x2002_0888, vec![0; 4]);
        listener.update(0, 0, 2, 1, 8, 0x2002_0888, vec![0; 8]);
        {
            let state = state.lock().unwrap();
            assert!(state.resync);
            assert!(state.frame.is_none());
            assert_eq!(state.errors, 0);
        }
        listener.update(0, 0, 1, 1, 4, 0x2002_0888, vec![0; 4]);
        assert_eq!(state.lock().unwrap().updates, 0);
    }

    #[test]
    fn malformed_payload_is_not_treated_as_resize() {
        let state = Arc::new(Mutex::new(State::default()));
        let mut listener = Listener(Arc::clone(&state));
        listener.scanout(1, 1, 4, 0x2002_0888, vec![0; 4]);
        listener.update(0, 0, 1, 1, 4, 0x2002_0888, vec![0; 3]);
        let state = state.lock().unwrap();
        assert_eq!(state.errors, 1);
        assert!(!state.resync);
    }
}
